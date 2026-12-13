//! Shared batch option and naming policy, plus a read-only CLI preview.
use crate::{load_candidates, models::Candidate, recording};
use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use std::{
    collections::HashSet,
    ffi::OsString,
    fs::File,
    io::Write,
    path::{Path, PathBuf},
};

const USAGE: &str = "--plan-batch <frag_candidates.ndjson> <existing output folder> <new.json> [mp4|mov|avi|jpg|tga] [custom options]";

/// Batch settings stay independent of the user's manual launch settings.
/// Restrict startup commands to a small typed set which cannot control playback.
pub(crate) fn options(raw: &str) -> Result<Vec<String>> {
    ensure!(
        !raw.chars().any(char::is_control),
        "control character in batch options"
    );
    recording::validate_manual_launch_options(raw)?;
    let mut names = HashSet::new();
    let mut result = Vec::new();
    let mut args = raw.split_ascii_whitespace();
    while let Some(arg) = args.next() {
        let name = arg.to_ascii_lowercase();
        ensure!(names.insert(name.clone()), "duplicate option {name}");
        result.push(name.clone());
        let range = match name.as_str() {
            "-high" | "-nojoy" => continue,
            "-threads" => 1..=256,
            "+mat_queue_mode" => -1..=2,
            "-language" => {
                let lang = args.next().context("missing language")?;
                let value = lang
                    .strip_prefix('"')
                    .and_then(|s| s.strip_suffix('"'))
                    .unwrap_or(lang);
                ensure!(
                    !value.is_empty()
                        && value.bytes().all(|b| b.is_ascii_alphabetic() || b == b'_'),
                    "invalid language"
                );
                result.push(value.into());
                continue;
            }
            _ => bail!("unsupported batch option {name}"),
        };
        let n = args
            .next()
            .context("missing numeric option value")?
            .parse::<i32>()?;
        ensure!(range.contains(&n), "invalid value for {name}");
        result.push(n.to_string());
    }
    Ok(result)
}

pub(crate) fn victims(c: &Candidate) -> Option<usize> {
    if c.kill_count() != c.kills.len() {
        return None;
    }
    c.kills
        .iter()
        .map(|k| {
            k["victim_user_id"]
                .as_i64()
                .filter(|id| (1..65535).contains(id))
        })
        .collect::<Option<HashSet<_>>>()
        .map(|ids| ids.len())
}

pub(crate) fn bucket(count: Option<usize>) -> &'static str {
    match count {
        None => "Unknown",
        Some(0) => "0 victims",
        Some(1) => "1 victim",
        Some(2) => "2 victims",
        Some(_) => "3+ victims",
    }
}

pub(crate) fn short_name(category: &str, tick: i64, key: &str) -> String {
    let slug: String = category
        .chars()
        .take(20)
        .map(|ch| if ch == ' ' { '_' } else { ch })
        .collect();
    format!("{slug}_t{tick}__k{}", &key[..24])
}

pub(crate) fn is_bucket(name: &str) -> bool {
    [None, Some(0), Some(1), Some(2), Some(3)]
        .into_iter()
        .any(|n| bucket(n) == name)
}

fn plan(root: &Path, c: &Candidate, fmt: &str, reserved: &mut HashSet<PathBuf>) -> Result<Value> {
    let count = victims(c);
    let category = recording::candidate_output_category(c);
    let mut row = json!({"candidate_id": c.candidate_id, "primary_category": category,
        "victims": count, "bucket": bucket(count), "source_demo": c.source_demo,
        "cue_ticks": c.point_of_kill_ticks, "attacker": c.attacker_user_id});
    if !Path::new(&c.source_demo).is_file() {
        row["status"] = json!("missing demo");
        return Ok(row);
    }
    let key = recording::recording_key(c)?;
    let tick = c
        .point_of_kill_ticks
        .first()
        .copied()
        .unwrap_or(c.clip_start_tick);
    let sequence = matches!(fmt, "jpg" | "tga");
    let folder = Path::new(if sequence {
        "Image Sequences"
    } else {
        "Videos"
    })
    .join(bucket(count));
    let extension = if sequence {
        String::new()
    } else {
        format!(".{fmt}")
    };
    let base = short_name(&category, tick, &key);
    for i in 1..=100_000 {
        let suffix = if i == 1 {
            String::new()
        } else {
            format!("_{i}")
        };
        let rel = folder.join(format!("{base}{suffix}{extension}"));
        let path = root.join(&rel);
        if path.symlink_metadata().is_ok() || path.try_exists()? {
            continue;
        }
        if !reserved.insert(PathBuf::from(rel.to_string_lossy().to_ascii_lowercase())) {
            continue;
        }
        row["status"] = json!("proposed");
        row["recording_key"] = json!(key);
        row["relative_output"] = json!(rel);
        row["kind"] = json!(if sequence {
            "sequence_directory"
        } else {
            "video"
        });
        return Ok(row);
    }
    bail!("too many collisions for {}", c.candidate_id)
}

pub fn run(mut args: impl Iterator<Item = OsString>) -> Result<()> {
    let input = PathBuf::from(args.next().context(USAGE)?);
    let root = PathBuf::from(args.next().context(USAGE)?);
    let report = PathBuf::from(args.next().context(USAGE)?);
    let fmt = args
        .next()
        .unwrap_or_else(|| "mp4".into())
        .into_string()
        .map_err(|_| anyhow::anyhow!(USAGE))?;
    let raw = args
        .next()
        .unwrap_or_default()
        .into_string()
        .map_err(|_| anyhow::anyhow!(USAGE))?;
    ensure!(
        args.next().is_none()
            && root.is_dir()
            && matches!(fmt.as_str(), "mp4" | "mov" | "avi" | "jpg" | "tga"),
        USAGE
    );
    ensure!(
        report
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("json")),
        USAGE
    );
    let custom = options(&raw)?;
    let mut reserved = HashSet::new();
    let rows = load_candidates(&input)?
        .iter()
        .map(|c| plan(&root, c, &fmt, &mut reserved))
        .collect::<Result<Vec<_>>>()?;
    let bytes = serde_json::to_vec_pretty(&json!({"version":1, "preview_only":true,
        "output_root": root.canonicalize()?, "format":fmt, "managed_novid":true,
        "validated_custom_arguments":custom, "clips":rows}))?;
    File::create_new(&report)?.write_all(&bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn managed_or_ambiguous_options_rejected() {
        assert_eq!(
            options("-high -nojoy -threads 8 -language \"english\" +mat_queue_mode -1").unwrap(),
            [
                "-high",
                "-nojoy",
                "-threads",
                "8",
                "-language",
                "english",
                "+mat_queue_mode",
                "-1"
            ]
        );
        for bad in [
            "-novid",
            "-w=800",
            "+playdemo demo",
            "+quit",
            "+con_logfile x",
            "-nojoy;quit",
            "-threads 0",
            "-threads 5 -THREADS 6",
            "-language \"-w\"",
            "-language \"x y\"",
            "-nojoy\n",
            "\"+exec\"",
        ] {
            assert!(options(bad).is_err(), "{bad}");
        }
    }
    #[test]
    fn victim_buckets() {
        for (ids, name) in [
            (vec![], "0 victims"),
            (vec![8, 8], "1 victim"),
            (vec![1, 2], "2 victims"),
            (vec![3, 4, 5, 6], "3+ victims"),
            (vec![2, 0], "Unknown"),
        ] {
            let c = Candidate {
                kills: ids
                    .into_iter()
                    .map(|id| json!({"victim_user_id":id}))
                    .collect(),
                ..Default::default()
            };
            assert_eq!(bucket(victims(&c)), name);
        }
    }
    #[test]
    fn existing_and_planned_paths_keep_identity() -> Result<()> {
        let root = std::env::temp_dir().join(format!(
            "batch plan {} {}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)?
                .as_nanos()
        ));
        std::fs::create_dir(&root)?;
        let source = root.join("demo with spaces.dem");
        std::fs::write(&source, b"fixture")?;
        let c = Candidate {
            source_demo: source.display().to_string(),
            primary_tag: "airshot".into(),
            point_of_kill_ticks: vec![42],
            ..Default::default()
        };
        for fmt in ["mp4", "avi", "mov", "jpg", "tga"] {
            let mut reserved = HashSet::new();
            let a = plan(&root, &c, fmt, &mut reserved)?;
            let path = root.join(a["relative_output"].as_str().unwrap());
            std::fs::create_dir_all(path.parent().unwrap())?;
            std::fs::write(&path, b"keep")?;
            reserved.clear();
            let b = plan(&root, &c, fmt, &mut reserved)?;
            let d = plan(&root, &c, fmt, &mut reserved)?;
            assert_eq!(b["recording_key"], a["recording_key"]);
            assert_ne!(a["relative_output"], b["relative_output"]);
            assert_ne!(d["relative_output"], b["relative_output"]);
            assert_eq!(std::fs::read(&path)?, b"keep");
            std::fs::remove_file(path)?;
        }
        std::fs::remove_dir_all(root)?;
        Ok(())
    }
}
