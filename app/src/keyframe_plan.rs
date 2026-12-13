//! Offline previews for mapped camera snapshots. Never send commands to HLAE.
use anyhow::{ensure, Context, Result};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, ffi::OsString, fs, io::Write, path::PathBuf};

#[derive(Clone, Debug, Deserialize, Serialize, PartialEq)]
#[serde(deny_unknown_fields)]
struct Key {
    id: u32,
    tick: i64,
    position: [f64; 3],
    angles: [f64; 3],
    fov: f64,
}

#[derive(Deserialize)]
#[serde(tag = "action", rename_all = "snake_case", deny_unknown_fields)]
enum Edit {
    Drag {
        id: u32,
        target: i64,
        bounds: [i64; 2],
        cancelled: bool,
    },
    Transform {
        ids: Vec<u32>,
        relative: bool,
        position: Option<[f64; 3]>,
        angles: Option<[f64; 3]>,
        fov: Option<f64>,
    },
    Clear {
        confirm_ids: Vec<u32>,
    },
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    keys: Vec<Key>,
    edit: Edit,
}

fn validate(keys: &[Key]) -> Result<()> {
    let mut ids = BTreeSet::new();
    for key in keys {
        ensure!(ids.insert(key.id), "duplicate key ID");
        ensure!(
            (0..=i32::MAX as i64).contains(&key.tick),
            "invalid mapped tick"
        );
        ensure!(
            key.position
                .iter()
                .chain(&key.angles)
                .all(|n| n.is_finite()),
            "invalid transform"
        );
        ensure!((1.0..=179.0).contains(&key.fov), "invalid FOV");
    }
    Ok(())
}

fn preview(input: &Request) -> Result<Vec<Key>> {
    validate(&input.keys)?;
    let mut next = input.keys.clone();
    match &input.edit {
        Edit::Drag {
            cancelled: true, ..
        } => (),
        Edit::Drag {
            id,
            target,
            bounds: [lo, hi],
            ..
        } => {
            ensure!(
                *lo >= 0 && lo <= target && target <= hi,
                "outside visible tick range"
            );
            ensure!(
                !next.iter().any(|k| k.id != *id && k.tick == *target),
                "occupied tick; no overwrite"
            );
            let key = next
                .iter_mut()
                .find(|k| k.id == *id)
                .context("missing key")?;
            key.tick = *target;
            next.sort_by_key(|k| k.tick);
        }
        Edit::Transform {
            ids,
            relative,
            position,
            angles,
            fov,
        } => {
            ensure!(
                position.is_some() || angles.is_some() || fov.is_some(),
                "no edits"
            );
            let mut selected = ids.iter().copied().collect::<BTreeSet<_>>();
            ensure!(
                !ids.is_empty() && selected.len() == ids.len(),
                "empty or duplicate selection"
            );
            let set = |old: f64, value: f64| if *relative { old + value } else { value };
            for k in &mut next {
                if !selected.remove(&k.id) {
                    continue;
                }
                for i in 0..3 {
                    if let Some(v) = position {
                        k.position[i] = set(k.position[i], v[i]);
                    }
                    if let Some(v) = angles {
                        k.angles[i] = set(k.angles[i], v[i]);
                    }
                }
                if let Some(v) = fov {
                    k.fov = set(k.fov, *v);
                }
            }
            ensure!(selected.is_empty(), "missing selected key");
        }
        Edit::Clear { confirm_ids } => {
            ensure!(
                next.iter().map(|k| k.id).eq(confirm_ids.iter().copied()),
                "confirm all current key IDs in order"
            );
            next.clear();
        }
    }
    validate(&next)?;
    Ok(next)
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let source = PathBuf::from(args.next().context("missing request JSON")?);
    let target = PathBuf::from(args.next().context("missing new report path")?);
    ensure!(
        args.next().is_none(),
        "expected request and new report path"
    );
    let input: Request = serde_json::from_slice(&fs::read(source)?)?;
    let next = preview(&input)?;
    let data = serde_json::to_vec_pretty(&serde_json::json!({
        "preview_only": true, "before": input.keys, "after": next
    }))?;
    fs::File::create_new(target)?.write_all(&data)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    fn request(edit: Edit) -> Request {
        Request {
            keys: (1..=3)
                .map(|id| Key {
                    id,
                    tick: 10 * id as i64,
                    position: [1.; 3],
                    angles: [2.; 3],
                    fov: 70. + id as f64,
                })
                .collect(),
            edit,
        }
    }

    #[test]
    fn drag_is_non_destructive_and_rejects_collisions() {
        let drag = |target, cancelled| {
            request(Edit::Drag {
                id: 1,
                target,
                bounds: [5, 40],
                cancelled,
            })
        };
        for t in [4, 20, 41] {
            assert!(preview(&drag(t, false)).is_err());
        }
        let r = drag(20, true);
        assert_eq!(preview(&r).unwrap(), r.keys);
        let r = drag(21, false);
        let keys = preview(&r).unwrap();
        assert_eq!(keys[0], r.keys[1]);
        assert_eq!(keys[1].tick, 21);
        assert_eq!(r.keys[0].tick, 10);
    }

    #[test]
    fn relative_and_absolute_transforms_are_atomic() {
        let edit = |ids, relative, fov| {
            request(Edit::Transform {
                ids,
                relative,
                fov: Some(fov),
                position: None,
                angles: Some([1.; 3]),
            })
        };
        let r = edit(vec![1, 3], true, 5.);
        let keys = preview(&r).unwrap();
        assert_eq!(keys[1], r.keys[1]);
        assert_eq!(keys[0].fov, 76.);
        assert_eq!(keys[2].angles, [3.; 3]);
        assert_eq!(keys[0].position, r.keys[0].position);
        assert!(preview(&edit(vec![1, 3], true, 107.)).is_err());
        assert!(preview(&edit(vec![1, 4], false, 90.)).is_err());
        assert!(preview(&edit(vec![1, 2, 3], false, 90.))
            .unwrap()
            .iter()
            .all(|k| k.fov == 90.));
    }

    #[test]
    fn clear_requires_matching_ids_and_retains_original() {
        let mut r = request(Edit::Clear {
            confirm_ids: vec![1, 2],
        });
        assert!(preview(&r).is_err());
        r.edit = Edit::Clear {
            confirm_ids: vec![1, 2, 3],
        };
        assert!(preview(&r).unwrap().is_empty());
        assert_eq!(r.keys.len(), 3);
        assert!(preview(&Request {
            keys: vec![],
            edit: Edit::Clear {
                confirm_ids: vec![]
            }
        })
        .unwrap()
        .is_empty());
    }
}
