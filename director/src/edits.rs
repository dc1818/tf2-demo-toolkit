//! Camera edits always use a new HLAE snapshot, never the user's saved XML.
//! An ACK only proves delivery. Require a matching print AND a fresh XML save.
use anyhow::{ensure, Context, Result};
use std::{
    collections::BTreeSet,
    fs,
    io::Write,
    path::{Path, PathBuf},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

type Markers = Vec<(i32, i64)>;
#[derive(Clone)]
pub(crate) enum Edit {
    Drag {
        id: i32,
        target: i64,
    },
    Fov {
        ids: Vec<i32>,
        value: f64,
        relative: bool,
    },
    Clear,
    Undo,
}

struct History {
    before: String,
    markers: Markers,
    after: String,
    result: Markers,
}
struct Pending {
    folder: PathBuf,
    started: Instant,
    keys: Markers,
    edit: Edit,
    saved: Option<String>,
    checking: Option<History>,
}
#[derive(Default)]
pub(crate) struct Editor {
    pending: Option<Pending>,
    undo: Option<History>,
}

fn filename(path: &Path) -> Result<String> {
    let s = path.to_str().context("Invalid backup path")?;
    ensure!(
        path.is_absolute()
            && s.len() < 259
            && !s.chars().any(|c| c.is_control() || matches!(c, '"' | ';')),
        "Unsafe or long camera backup path"
    );
    Ok(s.replace('\\', "/"))
}

fn read(path: &Path) -> Result<String> {
    let meta = fs::symlink_metadata(path)?;
    ensure!(
        meta.is_file() && meta.len() <= 16 * 1024 * 1024,
        "Invalid camera backup"
    );
    Ok(fs::read_to_string(path)?)
}

// Parse only known HLAE save format. Preserve every other XML byte, including
// interpolation, offset, hold, selection and the original orientation encoding.
fn changed(source: &str, keys: &[(i32, i64)], edit: &Edit) -> Result<(String, Markers)> {
    let doc = roxmltree::Document::parse(source)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("campath"), "Invalid camera XML");
    let points = root
        .children()
        .find(|n| n.has_tag_name("points"))
        .context("Missing points")?;
    let rows: Vec<_> = points.children().filter(|n| n.is_element()).collect();
    ensure!(
        rows.len() == keys.len() && !rows.is_empty(),
        "Key count changed, refresh first"
    );
    let mut edits = Vec::new();
    let mut expected = keys.to_vec();
    let mut seen = BTreeSet::new();
    let mut previous = f64::NEG_INFINITY;
    for (i, node) in rows.iter().enumerate() {
        let (id, tick) = keys[i];
        ensure!(
            node.has_tag_name("p") && id == i as i32,
            "Unexpected key order"
        );
        let number = |name: &str| -> Result<f64> {
            let n = node
                .attribute(name)
                .context("Incomplete camera point")?
                .parse::<f64>()?;
            ensure!(n.is_finite(), "Invalid camera value");
            Ok(n)
        };
        let time = number("t")?;
        ensure!(time > previous, "Duplicate or unsorted camera times");
        previous = time;
        for name in ["x", "y", "z"] {
            number(name)?;
        }
        if node.has_attribute("qw") {
            for name in ["qw", "qx", "qy", "qz"] {
                number(name)?;
            }
        } else {
            for name in ["rx", "ry", "rz"] {
                number(name)?;
            }
        }
        let fov = number("fov")?;
        match edit {
            Edit::Drag { id: key, target } if *key == id => {
                ensure!(
                    (0..=i32::MAX as i64).contains(target) && *target != tick,
                    "Invalid destination"
                );
                ensure!(!keys.iter().any(|k| k.1 == *target), "Occupied tick");
                // Preserve the source key's sub-tick phase. TF2 runs at 15 ms.
                let t = time + (*target as f64 - tick as f64) * 0.015;
                ensure!(
                    t.is_finite()
                        && rows.iter().enumerate().all(|(j, p)| i == j
                            || p.attribute("t")
                                .and_then(|s| s.parse::<f64>().ok())
                                .is_some_and(|old| (old - t).abs() > 0.000001)),
                    "Time collision"
                );
                edits.push((
                    node.attribute_node("t").unwrap().range_value(),
                    format!("{t:.6}"),
                ));
                expected[i].1 = *target;
                seen.insert(id);
            }
            Edit::Fov {
                ids,
                value,
                relative,
            } if ids.contains(&id) => {
                let v = if *relative { fov + *value } else { *value };
                ensure!((1.0..=179.0).contains(&v), "Every FOV must be 1 to 179");
                edits.push((
                    node.attribute_node("fov").unwrap().range_value(),
                    format!("{v:.6}"),
                ));
                seen.insert(id);
            }
            Edit::Clear => edits.push((node.range(), String::new())),
            _ => (),
        }
    }
    match edit {
        Edit::Drag { .. } => {
            ensure!(!seen.is_empty(), "Key missing");
            expected.sort_by_key(|k| k.1);
            for (i, k) in expected.iter_mut().enumerate() {
                k.0 = i as i32;
            }
        }
        Edit::Fov { ids, .. } => ensure!(
            !ids.is_empty() && ids.len() == seen.len(),
            "Invalid selection"
        ),
        Edit::Clear => expected.clear(),
        Edit::Undo => anyhow::bail!("Undo needs a previous snapshot"),
    }
    let mut result = source.to_string();
    for (range, value) in edits.into_iter().rev() {
        result.replace_range(range, &value);
    }
    Ok((result, expected))
}

// HLAE reorders XML points by time on load. Read back the saved path and
// compare ordered camera values, not XML whitespace or attribute ordering.
fn fingerprint(xml: &str) -> Result<Vec<Vec<String>>> {
    let doc = roxmltree::Document::parse(xml)?;
    let root = doc.root_element();
    ensure!(root.has_tag_name("campath"), "Unexpected verification file");
    let points = root
        .children()
        .find(|n| n.has_tag_name("points"))
        .context("Missing points")?;
    let attrs = |node: roxmltree::Node<'_, '_>| {
        let mut fields = Vec::new();
        for a in node.attributes() {
            if node.has_attribute("qw") && matches!(a.name(), "rx" | "ry" | "rz") {
                continue;
            }
            fields.push(format!("{}={}", a.name(), a.value()));
        }
        fields.sort();
        fields
    };
    let mut values = Vec::new();
    for node in points.children().filter(|n| n.is_element()) {
        ensure!(node.has_tag_name("p"), "Unexpected verification point");
        let t = node
            .attribute("t")
            .context("Missing time")?
            .parse::<f64>()?;
        values.push((t, attrs(node)));
    }
    values.sort_by(|a, b| a.0.total_cmp(&b.0));
    Ok(std::iter::once(attrs(root))
        .chain(values.into_iter().map(|v| v.1))
        .collect())
}

impl Editor {
    pub(crate) fn busy(&self) -> bool {
        self.pending.is_some()
    }
    pub(crate) fn can_undo(&self) -> bool {
        self.undo.is_some() && !self.busy()
    }

    pub(crate) fn begin(&mut self, path: &Path, keys: &[(i32, i64)], edit: Edit) -> Result<String> {
        ensure!(!self.busy(), "Camera edit already in progress");
        if matches!(edit, Edit::Undo) {
            ensure!(
                self.undo.as_ref().is_some_and(|u| u.result == keys),
                "Path changed, cannot undo"
            );
        } else {
            ensure!(!keys.is_empty(), "No keys to edit");
        }
        let nonce = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let folder = path
            .parent()
            .context("Missing camera folder")?
            .join("Director Edits")
            .join(nonce.to_string());
        let save = filename(&folder.join("before.xml"))?;
        fs::create_dir_all(folder.parent().unwrap())?;
        fs::create_dir(&folder)?;
        self.pending = Some(Pending {
            folder,
            keys: keys.to_vec(),
            started: Instant::now(),
            edit,
            saved: None,
            checking: None,
        });
        Ok(format!(
            "mirv_campath save \"{save}\"; tf2frag_manual_sync_keyframes"
        ))
    }

    pub(crate) fn snapshot(&mut self, keys: &[(i32, i64)]) -> Result<bool> {
        let Some(mut op) = self.pending.take() else {
            return Ok(false);
        };
        let file = op.folder.join(if op.checking.is_some() {
            "after.xml"
        } else {
            "before.xml"
        });
        if !file.try_exists()? {
            self.pending = Some(op);
            return Ok(false);
        }
        let saved = read(&file)?;
        if let Some(history) = op.checking {
            ensure!(
                history.result == keys && fingerprint(&history.after)? == fingerprint(&saved)?,
                "Edit not verified. Recover before.xml in {}",
                op.folder.display()
            );
            self.undo = if matches!(op.edit, Edit::Undo) {
                None
            } else {
                Some(history)
            };
            return Ok(true);
        }
        ensure!(op.keys == keys, "Camera path changed, retry");
        op.saved = Some(saved);
        self.pending = Some(op);
        Ok(false)
    }

    pub(crate) fn poll(&mut self) -> Result<Option<(String, String)>> {
        let Some(mut op) = self.pending.take() else {
            return Ok(None);
        };
        ensure!(
            op.started.elapsed() < Duration::from_secs(45),
            "Camera response timed out. Check {}",
            op.folder.display()
        );
        let Some(before) = op.saved.take() else {
            self.pending = Some(op);
            return Ok(None);
        };
        let (after, result) = if matches!(op.edit, Edit::Undo) {
            let old = self.undo.as_ref().context("No camera backup")?;
            ensure!(
                fingerprint(&old.after)? == fingerprint(&before)?,
                "Path changed, undo refused"
            );
            (old.before.clone(), old.markers.clone())
        } else {
            changed(&before, &op.keys, &op.edit)?
        };
        let target = op.folder.join("edit.xml");
        let mut file = fs::File::create_new(&target)?;
        file.write_all(after.as_bytes())?;
        file.sync_all()?;
        drop(file);
        ensure!(read(&target)? == after, "Could not verify edited path");
        let load = filename(&target)?;
        let verify = filename(&op.folder.join("after.xml"))?;
        let allow = if result.is_empty() {
            format!("echo {}; ", crate::DIRECTOR_KEYFRAME_ALLOW_EMPTY_MARKER)
        } else {
            String::new()
        };
        let cmd=format!("mirv_campath load \"{load}\"; mirv_campath save \"{verify}\"; {allow}tf2frag_manual_sync_keyframes");
        ensure!(cmd.len() < 900, "Camera command too long");
        op.checking = Some(History {
            before,
            markers: op.keys.clone(),
            after,
            result,
        });
        op.started = Instant::now();
        self.pending = Some(op);
        Ok(Some((cmd, "VERIFY CAMERA EDIT".into())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const XML: &str = r#"<campath hold="1"><points>
<p t="1.000000" x="1" y="2" z="3" fov="90.000000" qw="1" qx="0" qy="0" qz="0"/>
<p t="1.300000" x="4" y="5" z="6" fov="75.000000" rx="0" ry="0" rz="0"/>
</points></campath>"#;
    const KEYS: &[(i32, i64)] = &[(0, 100), (1, 120)];

    #[test]
    fn drag_and_selection_are_exact_and_reject_collisions() {
        let (after, keys) = changed(XML, KEYS, &Edit::Drag { id: 0, target: 105 }).unwrap();
        assert_eq!(keys, [(0, 105), (1, 120)]);
        assert_eq!(after, XML.replace("1.000000", "1.075000"));
        assert!(changed(XML, KEYS, &Edit::Drag { id: 0, target: 120 }).is_err());
        let fov = |ids, value| Edit::Fov {
            ids,
            value,
            relative: true,
        };
        assert_eq!(
            changed(XML, KEYS, &fov(vec![1], 5.)).unwrap().0,
            XML.replace("75.000000", "80.000000")
        );
        assert!(changed(XML, KEYS, &fov(vec![0, 1], 95.)).is_err());
        assert!(changed(XML, KEYS, &fov(vec![7], 5.)).is_err());
    }

    #[test]
    fn clear_needs_an_observed_backup_and_verified_undo() -> Result<()> {
        let mut e = Editor::default();
        let root = std::env::temp_dir().join(format!(
            "camera-test-{}-{}",
            std::process::id(),
            SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos()
        ));
        let path = root.join("original.xml");
        e.begin(&path, KEYS, Edit::Clear)?;
        assert!(e.poll()?.is_none());
        let folder = e.pending.as_ref().unwrap().folder.clone();
        fs::write(folder.join("before.xml"), XML)?;
        assert!(!e.snapshot(KEYS)?);
        assert!(e.poll()?.unwrap().0.contains("mirv_campath load"));
        let empty = read(&folder.join("edit.xml"))?;
        assert_eq!(fingerprint(&empty)?.len(), 1);
        fs::write(folder.join("after.xml"), &empty)?;
        assert!(e.snapshot(&[])? && e.can_undo());
        assert!(e.begin(&path, KEYS, Edit::Undo).is_err());
        e.begin(&path, &[], Edit::Undo)?;
        let undo = e.pending.as_ref().unwrap().folder.clone();
        fs::write(undo.join("before.xml"), empty)?;
        e.snapshot(&[])?;
        e.poll()?;
        assert_eq!(read(&undo.join("edit.xml"))?, XML);
        fs::write(undo.join("after.xml"), XML)?;
        assert!(e.snapshot(KEYS)? && !e.can_undo());
        assert_eq!(read(&folder.join("before.xml"))?, XML);
        assert!(!path.exists());
        fs::remove_dir_all(root)?;
        Ok(())
    }

    #[test]
    fn check_local_camera_samples_when_supplied() -> Result<()> {
        let Some(files) = std::env::var_os("TF2_TEST_CAMERAS") else {
            return Ok(());
        };
        for path in std::env::split_paths(&files) {
            let xml = read(&path)?;
            let doc = roxmltree::Document::parse(&xml)?;
            let keys: Markers = doc
                .descendants()
                .filter(|n| n.has_tag_name("p"))
                .enumerate()
                .map(|(i, _)| (i as i32, i as i64 * 10))
                .collect();
            let (new, _) = changed(
                &xml,
                &keys,
                &Edit::Fov {
                    ids: vec![0],
                    relative: false,
                    value: 89.,
                },
            )?;
            assert_eq!(fingerprint(&xml)?.len(), fingerprint(&new)?.len());
            assert_eq!(read(&path)?, xml);
        }
        Ok(())
    }
}
