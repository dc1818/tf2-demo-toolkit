#[cfg(test)]
mod tests;

use crate::Candidate;
use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, VecDeque},
    fs::File,
    io::{BufRead, BufReader, Seek, SeekFrom},
    path::{Path, PathBuf},
};

#[derive(Debug, Clone, Copy)]
pub(super) struct Point {
    pub tick: i32,
    pub speed: f64,
    pub hp: f64,
    pub x: f64,
    pub y: f64,
}

pub(super) struct Series {
    pub points: Vec<Point>,
    pub cues: Vec<i32>,
    pub start: i32,
    pub end: i32,
    pub interval: f64,
    pub matched_steam: bool,
}

#[derive(Deserialize)]
struct Header {
    demo_tick: i64,
    packet_sequence: i64,
}

fn header(line: &[u8]) -> Option<Header> {
    // Most exports put these two integers first. Avoid decoding all players
    // in a multi-gigabyte file just to find the offsets of the clip.
    if let Some(prefix) = line.strip_prefix(br#"{"demo_tick":"#) {
        let mut fields = prefix.splitn(3, |b| *b == b',');
        let tick = fields.next()?;
        if let Some(sequence) = fields.next()?.strip_prefix(br#""packet_sequence":"#) {
            if let (Ok(demo_tick), Ok(packet_sequence)) = (
                std::str::from_utf8(tick).ok()?.parse(),
                std::str::from_utf8(sequence).ok()?.parse(),
            ) {
                return Some(Header {
                    demo_tick,
                    packet_sequence,
                });
            }
        }
    }
    serde_json::from_slice(line).ok()
}

#[derive(Deserialize)]
struct Frame {
    demo_tick: i64,
    packet_sequence: i64,
    tick_namespace: String,
    server_tick: Option<i64>,
    players: Vec<Player>,
}

#[derive(Deserialize, Default)]
#[serde(default)]
struct Player {
    user_id: Option<i64>,
    entity_id: Option<i64>,
    steam_id: Option<String>,
    team: String,
    class: String,
    life_state: String,
    health: i32,
    in_pvs: bool,
    velocity: Option<[f64; 3]>,
    position: Option<[f64; 3]>,
}

fn team(name: &str) -> Option<u8> {
    match name.to_ascii_lowercase().as_str() {
        "red" => Some(2),
        "blu" | "blue" => Some(3),
        _ => None,
    }
}

fn sample(
    frame: Frame,
    c: &Candidate,
    steam: Option<&str>,
) -> Option<((i64, Option<String>), Point)> {
    if frame.packet_sequence <= 0 || frame.tick_namespace != "server" || frame.server_tick.is_none()
    {
        return None;
    }
    let mut players = frame
        .players
        .into_iter()
        .filter(|p| p.user_id == Some(c.attacker_user_id));
    let p = players.next()?;
    if players.next().is_some()
        || c.attacker_user_id <= 0
        || !p.in_pvs
        || p.life_state != "alive"
        || p.health <= 0
        || team(&p.team)? != team(&c.attacker_team)?
        || !p.class.eq_ignore_ascii_case(&c.attacker_class)
        || steam.is_some_and(|s| p.steam_id.as_deref() != Some(s))
    {
        return None;
    }
    let [vx, vy, vz] = p.velocity?;
    let [x, y, _] = p.position?;
    let speed = vx.hypot(vy).hypot(vz);
    if !speed.is_finite() || !x.is_finite() || !y.is_finite() {
        return None;
    }
    Some((
        (p.entity_id?, p.steam_id),
        Point {
            tick: frame.demo_tick.try_into().ok()?,
            speed,
            hp: p.health as f64,
            x,
            y,
        },
    ))
}

#[derive(Default)]
pub(super) struct Index {
    files: VecDeque<IndexedFile>,
}

struct IndexedFile {
    path: PathBuf,
    modified: Option<std::time::SystemTime>,
    length: u64,
    offsets: BTreeMap<i64, Option<u64>>,
}

type Offsets = BTreeMap<i64, Option<u64>>;

fn insert_tick(offsets: &mut Offsets, tick: i64, offset: u64) {
    // An ambiguous tick must not select a player from the wrong packet.
    offsets
        .entry(tick)
        .and_modify(|p| *p = None)
        .or_insert(Some(offset));
}

fn read_index(path: &Path, meta: &std::fs::Metadata, samples: u64) -> Option<Offsets> {
    let modified = meta
        .modified()
        .ok()?
        .duration_since(std::time::UNIX_EPOCH)
        .ok()?
        .as_nanos();
    let size = path.metadata().ok()?.len();
    if !(32..=64 * 1024 * 1024).contains(&size) || (size - 32) % 12 != 0 {
        return None;
    }
    let count = (size - 32) / 12;
    // Sequence zero, if present, is never used for graph samples.
    if count != samples && count + 1 != samples {
        return None;
    }
    let bytes = std::fs::read(path).ok()?;
    if bytes.len() as u64 != size
        || &bytes[..8] != b"TF2IDX01"
        || bytes[8..16] != meta.len().to_le_bytes()
        || bytes[16..32] != modified.to_le_bytes()
    {
        return None;
    }
    let mut offsets = Offsets::new();
    let mut last = None;
    for entry in bytes[32..].chunks_exact(12) {
        let tick = u32::from_le_bytes(entry[..4].try_into().ok()?);
        let offset = u64::from_le_bytes(entry[4..].try_into().ok()?);
        if offset >= meta.len() || last.is_some_and(|prev| offset <= prev) {
            return None;
        }
        insert_tick(&mut offsets, i64::from(tick), offset);
        last = Some(offset);
    }
    Some(offsets)
}

fn export_folder(root: &Path, c: &Candidate) -> Result<PathBuf> {
    let root = root.canonicalize()?;
    let Some(path) = c
        .extra
        .get("batch_context")
        .and_then(|b| b["export_directory"].as_str())
    else {
        return Ok(root);
    };
    // Only use files in the export the user opened, including relocated batches.
    if root.join("state_samples.ndjson").is_file() {
        return Ok(root);
    }
    let child = root
        .join(Path::new(path).file_name().context("Missing demo folder")?)
        .canonicalize()?;
    ensure!(child.starts_with(&root), "Demo is outside this batch");
    Ok(child)
}

impl Index {
    pub fn load(&mut self, root: &Path, c: &Candidate) -> Result<Series> {
        self.load_current(root, c, || true)
    }

    pub fn load_current(
        &mut self,
        root: &Path,
        c: &Candidate,
        current: impl Fn() -> bool,
    ) -> Result<Series> {
        let folder = export_folder(root, c)?;
        let manifest: Value = serde_json::from_reader(File::open(folder.join("manifest.json"))?)?;
        ensure!(
            manifest["source_demo"].as_str() == Some(&c.source_demo)
                && manifest["parser_reported_incomplete"] == false,
            "The export is incomplete or belongs to a different demo"
        );
        let interval = manifest["server_tick_interval"]
            .as_f64()
            .context("Missing tick interval")?;
        ensure!(interval > 0.0 && interval < 1.0, "Invalid tick interval");
        let (start, end) = (c.clip_start_tick, c.clip_end_tick);
        ensure!(
            start >= 0
                && start < end
                && end <= i32::MAX as i64
                && end - start <= 20000
                && !c.point_of_kill_ticks.is_empty()
                && c.point_of_kill_ticks
                    .iter()
                    .all(|t| (start..=end).contains(t)),
            "Invalid cue window"
        );
        let path = folder.join("state_samples.ndjson");
        let mut source = BufReader::with_capacity(256 * 1024, File::open(&path)?);
        let meta = source.get_ref().metadata()?;
        let mut line = Vec::new();
        let modified = meta.modified().ok();
        if let Some(slot) = self
            .files
            .iter()
            .position(|f| f.path == path && f.length == meta.len() && f.modified == modified)
        {
            let file = self.files.remove(slot).unwrap();
            self.files.push_front(file);
        } else {
            let cached = manifest["state_sample_count"]
                .as_u64()
                .and_then(|n| read_index(&folder.join("state_samples.idx"), &meta, n));
            let offsets = if let Some(map) = cached {
                map
            } else {
                // Existing exports remain read-only. Index each legacy file once
                // and stop scanning promptly if another row was selected.
                let mut map = Offsets::new();
                let mut offset = 0;
                loop {
                    ensure!(current(), "Superseded selection");
                    line.clear();
                    let n = source.read_until(b'\n', &mut line)?;
                    if n == 0 {
                        break;
                    }
                    if let Some(h) = header(&line).filter(|h| h.packet_sequence > 0) {
                        insert_tick(&mut map, h.demo_tick, offset);
                    }
                    offset += n as u64;
                }
                map
            };
            self.files.retain(|file| file.path != path);
            self.files.push_front(IndexedFile {
                path,
                modified,
                length: meta.len(),
                offsets,
            });
            // Bound memory even for long SourceTV matches.
            while self.files.len() > 1
                && (self.files.len() > 8
                    || self.files.iter().map(|f| f.offsets.len()).sum::<usize>() > 800_000)
            {
                self.files.pop_back();
            }
        }
        let steam = c
            .extra
            .get("attacker_steam_id")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty());
        let mut identity = None;
        let mut points = Vec::new();
        let mut next = None;
        for (&tick, &offset) in self.files[0].offsets.range(start..=end) {
            ensure!(current(), "Superseded selection");
            let Some(offset) = offset else { continue };
            if next != Some(offset) {
                source.seek(SeekFrom::Start(offset))?;
            }
            line.clear();
            next = Some(offset + source.read_until(b'\n', &mut line)? as u64);
            let Ok(frame) = serde_json::from_slice::<Frame>(&line) else {
                continue;
            };
            if frame.demo_tick != tick {
                continue;
            }
            let Some((id, point)) = sample(frame, c, steam) else {
                continue;
            };
            ensure!(
                identity.get_or_insert_with(|| id.clone()) == &id,
                "Player identity changed"
            );
            points.push(point);
        }
        ensure!(!points.is_empty(), "No matching samples");
        let mut cues: Vec<_> = c.point_of_kill_ticks.iter().map(|t| *t as i32).collect();
        cues.dedup();
        Ok(Series {
            points,
            cues,
            start: start as i32,
            end: end as i32,
            interval,
            matched_steam: steam.is_some(),
        })
    }
}
