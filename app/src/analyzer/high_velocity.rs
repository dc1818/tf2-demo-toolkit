use super::{check_runtime, Death, EventRecord, RuntimeGovernor};
use anyhow::{Context, Result};
use serde::Serialize;
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    fs::File,
    path::Path,
    sync::atomic::AtomicBool,
};

pub(super) const TAG: &str = "high_velocity";
const SPEED_FLOOR: f64 = 600.0;
const BULLET_DAMAGE: i64 = (1 << 1) | (1 << 29);
type Vector = [f64; 3];
type EventKey = (i64, i64);

#[derive(Clone, Debug, Serialize)]
pub(super) struct Evidence {
    cutoff_units_per_second: f64,
    minimum_speed: f64,
    maximum_speed: f64,
    velocity_agreements: usize,
    firing_server_tick: i64,
}

#[derive(Clone, Copy, Debug)]
struct Sample {
    packet: i64,
    tick: i64,
    entity: i64,
    segment: i64,
    position: Vector,
}

#[derive(Default)]
struct PlayerTrack {
    last: Option<Sample>,
    history: VecDeque<Sample>,
}

struct Target<'a> {
    event: &'a EventRecord,
    latest: Sample,
    history: Vec<Sample>,
}

fn key(event: &EventRecord) -> EventKey {
    (event.packet_sequence, event.event_index_in_packet)
}

fn shot_key(event: &EventRecord) -> (i64, i64, i64, i64) {
    (
        event.packet_sequence,
        event.int(&["attacker"]),
        event.int(&["user_id"]),
        event.int(&["weapon_id"]),
    )
}

fn round_boundary(kind: &str) -> bool {
    matches!(
        kind,
        "round_start" | "teamplay_round_start" | "teamplay_round_active" | "teamplay_round_win"
    )
}

fn player_boundary(kind: &str) -> bool {
    matches!(
        kind,
        "player_spawn"
            | "player_death"
            | "player_teleported"
            | "player_team"
            | "player_changeclass"
            | "player_connect"
            | "player_disconnect"
    )
}

fn rows(value: &Value) -> impl Iterator<Item = &Value> {
    value.as_array().into_iter().flatten()
}

fn vector(value: &Value) -> Option<Vector> {
    let entries = value.as_array()?;
    if entries.len() != 3 {
        return None;
    }
    Some([
        entries[0].as_f64()?,
        entries[1].as_f64()?,
        entries[2].as_f64()?,
    ])
}

// Consume the same ordered deltas that the main analyzer already decoded.
// Keep only the short movement history and verify nominated events against raw packets.
pub(super) struct Scanner<'a> {
    actions: std::iter::Peekable<std::vec::IntoIter<&'a EventRecord>>,
    eligible: HashSet<EventKey>,
    tracks: HashMap<i64, PlayerTrack>,
    users: HashMap<i64, i64>,
    targets: Vec<Target<'a>>,
    remaining: usize,
    seconds: f64,
}

impl<'a> Scanner<'a> {
    pub(super) fn new(
        manifest: &Value,
        events: &'a [EventRecord],
        deaths: &[Death],
    ) -> Option<Self> {
        if manifest["demo_capture"]["classification"].as_str() != Some("stv")
            || manifest["parser_reported_incomplete"].as_bool() != Some(false)
        {
            return None;
        }
        let Some(seconds) = manifest["server_tick_interval"]
            .as_f64()
            .filter(|value| *value > 0.0)
        else {
            return None;
        };
        let accepted: HashSet<_> = deaths
            .iter()
            .map(|death| (death.packet_sequence, death.event_index))
            .collect();
        let mut hurts = HashMap::<_, usize>::new();
        for event in events.iter().filter(|event| {
            event.event_type == "player_hurt"
                && event.tick_namespace == "server"
                && event.server_tick.is_some()
                && event
                    .event
                    .get("health")
                    .and_then(Value::as_i64)
                    .is_some_and(|health| health <= 0)
        }) {
            *hurts.entry(shot_key(event)).or_default() += 1;
        }
        let eligible: HashSet<_> = events
            .iter()
            .filter(|event| {
                event.event_type == "player_death"
                    && event.tick_namespace == "server"
                    && event.server_tick.is_some_and(|tick| tick > 0)
                    && event.int(&["damage_bits"]) & BULLET_DAMAGE != 0
                    && event.int(&["inflictor_ent_index"]) > 0
                    && accepted.contains(&key(event))
                    && hurts.get(&shot_key(event)) == Some(&1)
            })
            .map(key)
            .collect();
        if eligible.is_empty() {
            return None;
        }
        let mut actions: Vec<_> = events
            .iter()
            .filter(|event| round_boundary(&event.event_type) || player_boundary(&event.event_type))
            .collect();
        actions.sort_by_key(|event| key(event));
        Some(Self {
            actions: actions.into_iter().peekable(),
            remaining: eligible.len(),
            eligible,
            seconds,
            tracks: HashMap::new(),
            users: HashMap::new(),
            targets: Vec::new(),
        })
    }

    pub(super) fn state(&mut self, state: &Value) {
        if self.remaining == 0 {
            return;
        }
        let Some(packet) = state["packet_sequence"].as_i64() else {
            return;
        };
        let Self {
            actions,
            eligible,
            tracks,
            users,
            targets,
            remaining,
            seconds,
        } = self;
        let mut boundary_users = HashSet::new();
        let mut round_reset = false;
        while let Some(action) = actions.next_if(|event| event.packet_sequence <= packet) {
            if eligible.contains(&key(action)) {
                *remaining -= 1;
                if let Some(target) = nominate(action, tracks, users, *seconds) {
                    targets.push(target);
                }
            }
            if round_boundary(&action.event_type) {
                tracks.clear();
                round_reset |= action.packet_sequence == packet;
            } else {
                let user = action.int(&["user_id"]);
                tracks.remove(&user);
                if action.packet_sequence == packet {
                    boundary_users.insert(user);
                }
            }
        }
        if *remaining == 0 {
            return;
        }
        for entity in rows(&state["removed_players"]).filter_map(Value::as_i64) {
            if let Some(user) = users.remove(&entity) {
                tracks.remove(&user);
            }
        }
        for player in rows(&state["players"]) {
            let Some(entity) = player["entity_id"].as_i64() else {
                continue;
            };
            let user = player["user_id"].as_i64().unwrap_or(0);
            if let Some(previous) = users
                .insert(entity, user)
                .filter(|previous| *previous != user)
            {
                tracks.remove(&previous);
            }
            if user <= 0 || round_reset || boundary_users.contains(&user) {
                continue;
            }
            let valid = state["tick_namespace"].as_str() == Some("server")
                && player["in_pvs"].as_bool() == Some(true)
                && player["life_state"].as_str() == Some("alive")
                && player["health"].as_i64().is_some_and(|health| health > 0);
            let (Some(tick), Some(position)) =
                (state["server_tick"].as_i64(), vector(&player["position"]))
            else {
                tracks.remove(&user);
                continue;
            };
            if !valid {
                tracks.remove(&user);
                continue;
            }
            let track = tracks.entry(user).or_default();
            if track
                .last
                .is_some_and(|last| last.entity != entity || !(0..=6).contains(&(tick - last.tick)))
            {
                *track = PlayerTrack::default();
            }
            let sample = Sample {
                packet,
                tick,
                entity,
                position,
                segment: track.last.map_or(packet, |last| last.segment),
            };
            if track.last.is_none_or(|last| last.position != position) {
                if track.history.back().is_some_and(|last| last.tick == tick) {
                    track.history.pop_back();
                }
                if track.history.len() == 48 {
                    track.history.pop_front();
                }
                track.history.push_back(sample);
            }
            track.last = Some(sample);
        }
    }

    pub(super) fn finish(
        self,
        export: &Path,
        deaths: &mut [Death],
        cancelled: Option<&AtomicBool>,
        governor: Option<&RuntimeGovernor>,
        progress: &dyn Fn(f64),
    ) -> Result<()> {
        let Self {
            actions,
            eligible,
            mut tracks,
            users,
            mut targets,
            mut remaining,
            seconds,
        } = self;
        // A final event can occur in a packet with no changed player state.
        for action in actions {
            if remaining == 0 {
                break;
            }
            if eligible.contains(&key(action)) {
                remaining -= 1;
                if let Some(target) = nominate(action, &tracks, &users, seconds) {
                    targets.push(target);
                }
            }
            if round_boundary(&action.event_type) {
                tracks.clear();
            } else {
                tracks.remove(&action.int(&["user_id"]));
            }
        }
        if targets.is_empty() {
            return Ok(());
        }
        let proofs = verify_packets(export, &targets, seconds, cancelled, governor, &|part| {
            progress(0.73 + part * 0.21)
        })?;
        for death in deaths {
            death.state.high_velocity = proofs
                .get(&(death.packet_sequence, death.event_index))
                .cloned();
        }
        Ok(())
    }
}

fn nominate<'a>(
    event: &'a EventRecord,
    tracks: &HashMap<i64, PlayerTrack>,
    users: &HashMap<i64, i64>,
    seconds: f64,
) -> Option<Target<'a>> {
    let attacker = event.int(&["attacker"]);
    let tick = event.server_tick?;
    let track = tracks.get(&attacker)?;
    let latest = track.last?;
    if latest.entity != event.int(&["inflictor_ent_index"])
        || !(1..=6).contains(&(tick - latest.tick))
        || !(1..=96).contains(&(event.packet_sequence - latest.packet))
        || users.values().filter(|&&user| user == attacker).count() != 1
    {
        return None;
    }
    let history: Vec<_> = track
        .history
        .iter()
        .copied()
        .filter(|sample| {
            sample.packet < event.packet_sequence && (1..=12).contains(&(tick - sample.tick))
        })
        .collect();
    let range = trailing_range(&history, tick)?;
    if history[range]
        .windows(2)
        .any(|pair| magnitude(step(pair[0], pair[1], seconds)) < SPEED_FLOOR)
    {
        return None;
    }
    Some(Target {
        event,
        latest,
        history,
    })
}

fn trailing_range(samples: &[Sample], tick: i64) -> Option<std::ops::Range<usize>> {
    let last = samples.last()?;
    if tick - last.tick > 6 {
        return None;
    }
    let segment_start = continuous_start(samples);
    if samples.len() - segment_start < 4 || last.tick - samples[segment_start].tick < 6 {
        return None;
    }
    let mut start = samples.len() - 4;
    while last.tick - samples[start].tick < 6 {
        start -= 1;
    }
    Some(start..samples.len())
}

fn continuous_start(samples: &[Sample]) -> usize {
    samples
        .windows(2)
        .rposition(|pair| {
            pair[0].entity != pair[1].entity
                || pair[0].segment != pair[1].segment
                || !(1..=4).contains(&(pair[1].tick - pair[0].tick))
        })
        .map_or(0, |index| index + 1)
}

#[derive(Clone, Copy)]
struct Axis {
    tick: i64,
    packet: i64,
    value: f64,
}

#[derive(Clone, Copy)]
struct Origin {
    tick: i64,
    packet: i64,
    value: [f64; 2],
}

#[derive(Clone, Copy, Default)]
struct Wire {
    boundary: i64,
    entry: Option<(i64, i64)>,
    axes: [Option<Axis>; 3],
    origins: [Option<Origin>; 2],
}

#[derive(Clone, Copy)]
struct WireSnapshot {
    tick: Option<i64>,
    round: i64,
    wire: Wire,
}

#[derive(Default)]
struct Fields {
    player_class: Option<i64>,
    bullet_class: Option<i64>,
    bullet_player: String,
    bullet_weapon: String,
    axes: HashMap<String, usize>,
    origins: HashMap<String, usize>,
}

impl Fields {
    fn read(packet: &Value) -> Self {
        let mut fields = Self::default();
        for class in rows(&packet["server_classes"]) {
            if class["name"].as_str() == Some("CTFPlayer") {
                fields.player_class = class["id"].as_i64();
            }
            if class["data_table"].as_str() == Some("DT_TEFireBullets") {
                fields.bullet_class = class["id"].as_i64();
            }
        }
        for table in rows(&packet["tables"]) {
            let name = table["name"].as_str().unwrap_or("");
            for prop in rows(&table["props"]) {
                let Some(id) = prop["identifier"].as_str() else {
                    continue;
                };
                match (name, prop["name"].as_str().unwrap_or("")) {
                    ("DT_LocalPlayerExclusive", "m_vecVelocity[0]") => {
                        fields.axes.insert(id.into(), 0);
                    }
                    ("DT_LocalPlayerExclusive", "m_vecVelocity[1]") => {
                        fields.axes.insert(id.into(), 1);
                    }
                    ("DT_LocalPlayerExclusive", "m_vecVelocity[2]") => {
                        fields.axes.insert(id.into(), 2);
                    }
                    (
                        "DT_TFLocalPlayerExclusive" | "DT_TFNonLocalPlayerExclusive",
                        "m_vecOrigin",
                    ) => {
                        fields.origins.insert(id.into(), 0);
                    }
                    (
                        "DT_TFLocalPlayerExclusive" | "DT_TFNonLocalPlayerExclusive",
                        "m_vecOrigin[2]",
                    ) => {
                        fields.origins.insert(id.into(), 1);
                    }
                    ("DT_TEFireBullets", "m_iPlayer") => fields.bullet_player = id.into(),
                    ("DT_TEFireBullets", "m_iWeaponID") => fields.bullet_weapon = id.into(),
                    _ => {}
                }
            }
        }
        fields
    }

    fn bullet(&self, packet: &Value) -> Option<(i64, i64)> {
        let class = self.bullet_class?;
        let mut found = None;
        for temp in rows(&packet["messages"]).filter(|msg| msg["type"] == "TempEntities") {
            if temp["decode_failed"].as_bool() == Some(true) {
                return None;
            }
            let events = temp["events"].as_array()?;
            if events.is_empty() {
                return None;
            }
            for effect in events
                .iter()
                .filter(|effect| effect["class_id"].as_i64() == Some(class))
            {
                if found.is_some() || effect["fire_delay"].as_f64() != Some(0.0) {
                    return None;
                }
                let mut player = None;
                let mut weapon = None;
                for prop in rows(&effect["props"]) {
                    if prop["identifier"].as_str() == Some(&self.bullet_player) {
                        player = prop["value"].as_i64();
                    }
                    if prop["identifier"].as_str() == Some(&self.bullet_weapon) {
                        weapon = prop["value"].as_i64();
                    }
                }
                found = Some((
                    player.filter(|id| *id >= 0)?.checked_add(1)?,
                    weapon.filter(|id| *id > 0)?,
                ));
            }
        }
        found
    }
}

fn verify_packets(
    export: &Path,
    targets: &[Target<'_>],
    seconds: f64,
    cancelled: Option<&AtomicBool>,
    governor: Option<&RuntimeGovernor>,
    progress: &dyn Fn(f64),
) -> Result<HashMap<EventKey, Evidence>> {
    let path = export.join("packets.ndjson");
    let source = File::open(&path).with_context(|| format!("missing {}", path.display()))?;
    let mut requested = HashMap::<i64, HashSet<i64>>::new();
    let mut tracks = HashMap::new();
    let mut events = BTreeMap::<i64, HashMap<usize, &Target<'_>>>::new();
    for target in targets {
        for sample in target.history.iter().chain(std::iter::once(&target.latest)) {
            requested
                .entry(sample.packet)
                .or_default()
                .insert(sample.entity);
            tracks.entry(sample.entity).or_insert_with(Wire::default);
        }
        let (packet, index) = key(target.event);
        events
            .entry(packet)
            .or_default()
            .insert(index as usize, target);
    }
    let end = *events.last_key_value().expect("at least one target").0;
    let mut raw = HashMap::new();
    let mut results = HashMap::new();
    let mut fields = Fields::default();
    let mut tick = None;
    let mut round = 0;
    for (packet, line) in super::progress_lines(source, progress).enumerate() {
        if packet % 256 == 0 {
            check_runtime(cancelled, governor)?;
        }
        let packet = packet as i64;
        if packet > end {
            break;
        }
        let record: Value = serde_json::from_str(&line?)?;
        if record["type"] == "DataTables" {
            fields = Fields::read(&record);
            for wire in tracks.values_mut() {
                *wire = Wire {
                    boundary: packet,
                    ..Wire::default()
                };
            }
        }
        if let Some(next) = rows(&record["messages"])
            .find(|msg| msg["type"] == "NetTick")
            .and_then(|msg| msg["tick"].as_i64())
        {
            if tick.is_some_and(|previous| next < previous) {
                for wire in tracks.values_mut() {
                    *wire = Wire {
                        boundary: packet,
                        ..Wire::default()
                    };
                }
            }
            tick = Some(next);
        }
        let targets = events.get(&packet);
        let bullet = targets.and_then(|_| fields.bullet(&record));
        for (index, message) in rows(&record["messages"])
            .filter(|msg| msg["type"] != "TempEntities")
            .enumerate()
        {
            if message["type"] == "PacketEntities" {
                update_wire(message, &fields, packet, tick, &mut tracks);
            } else if message["type"] == "GameEvent" {
                if matches!(
                    message["event_type"].as_str(),
                    Some("round_start" | "teamplay_round_start")
                ) {
                    round += 1;
                }
                if let Some(target) = targets.and_then(|targets| targets.get(&index)) {
                    let event = target.event;
                    let entity = target.latest.entity;
                    let Some(latest) = raw.get(&(target.latest.packet, entity)).copied() else {
                        continue;
                    };
                    let latest: WireSnapshot = latest;
                    if bullet == Some((entity, event.int(&["weapon_id"])))
                        && message["event_type"] == "player_death"
                        && message["event"].as_object() == Some(&event.event)
                        && latest.wire.entry.is_some()
                        && latest.wire.entry == tracks[&entity].entry
                        && latest.round == round
                    {
                        if let Some(evidence) = corroborate(target, &raw, seconds) {
                            results.insert(key(event), evidence);
                        }
                    }
                }
            }
        }
        for entity in requested.get(&packet).into_iter().flatten() {
            raw.insert(
                (packet, *entity),
                WireSnapshot {
                    tick,
                    round,
                    wire: tracks[entity],
                },
            );
        }
    }
    Ok(results)
}

fn update_wire(
    message: &Value,
    fields: &Fields,
    packet: i64,
    tick: Option<i64>,
    tracks: &mut HashMap<i64, Wire>,
) {
    for entity in rows(&message["entities"]) {
        let Some(wire) = entity["entity_index"]
            .as_i64()
            .and_then(|id| tracks.get_mut(&id))
        else {
            continue;
        };
        let visible = fields.player_class.is_some()
            && entity["server_class"].as_i64() == fields.player_class
            && entity["in_pvs"].as_bool() == Some(true);
        let update_type = entity["update_type"].as_i64();
        if !visible || update_type != Some(0) {
            let entry = if visible && update_type == Some(2) {
                entity["serial_number"]
                    .as_i64()
                    .map(|serial| (serial, packet))
            } else {
                None
            };
            *wire = Wire {
                boundary: packet,
                entry,
                ..Wire::default()
            };
        }
        let Some(tick) = tick.filter(|_| visible) else {
            continue;
        };
        for prop in rows(&entity["props"]) {
            let Some(id) = prop["identifier"].as_str() else {
                continue;
            };
            if let Some((&axis, value)) = fields.axes.get(id).zip(prop["value"].as_f64()) {
                wire.axes[axis] = Some(Axis {
                    tick,
                    packet,
                    value,
                });
            }
            if let Some(&part) = fields.origins.get(id) {
                let value = &prop["value"];
                let coords = if part == 0 {
                    value["x"]
                        .as_f64()
                        .zip(value["y"].as_f64())
                        .map(|(x, y)| [x, y])
                } else {
                    value.as_f64().map(|z| [z, 0.0])
                };
                if let Some(value) = coords {
                    wire.origins[part] = Some(Origin {
                        tick,
                        packet,
                        value,
                    });
                }
            }
        }
    }
    for entity in rows(&message["removed_entities"]).filter_map(Value::as_i64) {
        if let Some(wire) = tracks.get_mut(&entity) {
            *wire = Wire {
                boundary: packet,
                ..Wire::default()
            };
        }
    }
}

fn difference(from: Vector, to: Vector) -> Vector {
    std::array::from_fn(|index| to[index] - from[index])
}

fn magnitude(value: Vector) -> f64 {
    value.iter().map(|axis| axis * axis).sum::<f64>().sqrt()
}

fn step(from: Sample, to: Sample, seconds: f64) -> Vector {
    difference(from.position, to.position)
        .map(|axis| axis / ((to.tick - from.tick) as f64 * seconds))
}

fn origin(sample: Sample, wire: Wire, part: usize) -> Option<Origin> {
    let origin = wire.origins[part].filter(|stamp| stamp.packet >= sample.segment)?;
    let expected = if part == 0 {
        [sample.position[0], sample.position[1]]
    } else {
        [sample.position[2], 0.0]
    };
    expected
        .iter()
        .zip(origin.value)
        .all(|(a, b)| (a - b).abs() <= 0.02)
        .then_some(origin)
}

fn timed(left: Sample, left_wire: Wire, right: Sample, right_wire: Wire) -> bool {
    (0..2).all(|part| {
        let Some(before) = origin(left, left_wire, part) else {
            return false;
        };
        let Some(after) = origin(right, right_wire, part) else {
            return false;
        };
        let ages = [(left.tick - before.tick), (right.tick - after.tick)];
        ages.iter().all(|age| *age >= 0)
            && if before.value == after.value {
                ages.iter().all(|age| *age <= 24)
            } else {
                ages.iter().all(|age| *age <= 1) && before.tick < after.tick
            }
    })
}

fn compare(sample: Sample, wire: Wire, displacement: Vector) -> Option<([i64; 3], bool)> {
    let [Some(x), Some(y), Some(z)] = wire.axes else {
        return None;
    };
    let axes = [x, y, z];
    let ages = axes.map(|axis| sample.tick - axis.tick);
    if ages.iter().any(|age| !(0..=24).contains(age))
        || ages.iter().all(|age| *age > 6)
        || axes
            .iter()
            .any(|axis| !(sample.segment..=sample.packet).contains(&axis.packet))
    {
        return None;
    }
    let velocity = axes.map(|axis| axis.value);
    let speed = magnitude(displacement);
    let raw_speed = magnitude(velocity);
    let dot: f64 = velocity.iter().zip(displacement).map(|(a, b)| a * b).sum();
    let aligned = speed > 0.0 && raw_speed > 0.0 && dot >= 0.8 * speed * raw_speed;
    let agrees = aligned
        && (raw_speed - speed).abs() <= (speed * 0.25).max(100.0)
        && (ages.iter().all(|age| *age <= 12)
            || velocity
                .iter()
                .zip(displacement)
                .all(|(v, d)| (v - d).abs() <= (d.abs() * 0.25).max(60.0)));
    let conflicts = magnitude(difference(velocity, displacement)) > (raw_speed * 0.5).max(180.0);
    Some((axes.map(|axis| axis.packet), agrees && !conflicts))
}

fn corroborate(
    target: &Target<'_>,
    raw: &HashMap<(i64, i64), WireSnapshot>,
    seconds: f64,
) -> Option<Evidence> {
    let tick = target.event.server_tick?;
    let mut samples = target.history.clone();
    for sample in &mut samples {
        let snapshot = raw.get(&(sample.packet, sample.entity))?;
        sample.segment = sample.segment.max(snapshot.wire.boundary);
    }
    let range = trailing_range(&samples, tick)?;
    if samples[continuous_start(&samples)..]
        .windows(2)
        .any(|pair| magnitude(step(pair[0], pair[1], seconds)) > 1800.0)
    {
        return None;
    }
    let trailing = &samples[range];
    let mut minimum = f64::INFINITY;
    let mut maximum: f64 = 0.0;
    let mut distance = 0.0;
    let mut agreements = HashSet::new();
    for pair in trailing.windows(2) {
        let [left, right] = [pair[0], pair[1]];
        let velocity = step(left, right, seconds);
        let speed = magnitude(velocity);
        minimum = minimum.min(speed);
        maximum = maximum.max(speed);
        distance += magnitude(difference(left.position, right.position));
        let left_wire = raw.get(&(left.packet, left.entity))?;
        let right_wire = raw.get(&(right.packet, right.entity))?;
        if speed < SPEED_FLOOR
            || left_wire.tick != Some(left.tick)
            || right_wire.tick != Some(right.tick)
            || !timed(left, left_wire.wire, right, right_wire.wire)
        {
            return None;
        }
        if let Some((signature, agrees)) = compare(right, right_wire.wire, velocity) {
            if !agrees {
                return None;
            }
            agreements.insert(signature);
        }
    }
    if agreements.len() < 2
        || magnitude(difference(
            trailing.first()?.position,
            trailing.last()?.position,
        )) < distance * 0.8
    {
        return None;
    }
    Some(Evidence {
        cutoff_units_per_second: SPEED_FLOOR,
        minimum_speed: (minimum * 10.0).round() / 10.0,
        maximum_speed: (maximum * 10.0).round() / 10.0,
        velocity_agreements: agreements.len(),
        firing_server_tick: tick,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn unique_undelayed_bullet_effect_requires_matching_wire_fields() {
        let fields = Fields {
            bullet_class: Some(23),
            bullet_player: "player".into(),
            bullet_weapon: "weapon".into(),
            ..Fields::default()
        };
        let cue = json!({"class_id":23,"fire_delay":0,"props":[
            {"identifier":"player","value":3},
            {"identifier":"weapon","value":17}
        ]});
        let packet =
            |events: Vec<Value>| json!({"messages":[{"type":"TempEntities","events":events}]});
        assert_eq!(fields.bullet(&packet(vec![cue.clone()])), Some((4, 17)));
        assert_eq!(fields.bullet(&packet(vec![cue.clone(), cue.clone()])), None);
        assert_eq!(fields.bullet(&packet(vec![])), None);
        let mut failed = packet(vec![cue.clone()]);
        failed["messages"][0]["decode_failed"] = json!(true);
        assert_eq!(fields.bullet(&failed), None);
        let mut delayed = cue;
        delayed["fire_delay"] = json!(1);
        assert_eq!(fields.bullet(&packet(vec![delayed])), None);
    }

    fn motion(speed: f64) -> (Vec<Sample>, HashMap<(i64, i64), WireSnapshot>) {
        let mut samples = Vec::new();
        let mut raw = HashMap::new();
        for tick in 100..=107 {
            let x = speed * 0.015 * (tick - 100) as f64;
            let axis = |value| {
                Some(Axis {
                    tick,
                    packet: tick,
                    value,
                })
            };
            let stamp = |value| {
                Some(Origin {
                    tick,
                    packet: tick,
                    value,
                })
            };
            samples.push(Sample {
                tick,
                packet: tick,
                entity: 1,
                segment: 100,
                position: [x, 0.0, 0.0],
            });
            raw.insert(
                (tick, 1),
                WireSnapshot {
                    tick: Some(tick),
                    round: 1,
                    wire: Wire {
                        boundary: 100,
                        entry: Some((1, 100)),
                        axes: [axis(speed), axis(0.0), axis(0.0)],
                        origins: [stamp([x, 0.0]), stamp([0.0, 0.0])],
                    },
                },
            );
        }
        (samples, raw)
    }

    #[test]
    fn requires_sustained_timed_motion_with_distinct_raw_velocity_agreements() {
        let event = EventRecord {
            server_tick: Some(108),
            ..EventRecord::default()
        };
        let (history, mut raw) = motion(650.0);
        let target = Target {
            event: &event,
            latest: history[7],
            history,
        };
        let evidence = corroborate(&target, &raw, 0.015).unwrap();
        assert_eq!(evidence.minimum_speed, 650.0);
        assert!(evidence.velocity_agreements >= 2);
        let (history, slow) = motion(575.0);
        let slower = Target {
            event: &event,
            latest: history[7],
            history,
        };
        assert!(corroborate(&slower, &slow, 0.015).is_none());
        raw.get_mut(&(106, 1)).unwrap().wire.origins[0] = None;
        assert!(corroborate(&target, &raw, 0.015).is_none());
        let (_, mut raw) = motion(650.0);
        raw.get_mut(&(105, 1)).unwrap().wire.boundary = 105;
        assert!(corroborate(&target, &raw, 0.015).is_none());
    }

    #[test]
    fn stale_attacker_mapping_cannot_confirm_a_shot() {
        let (history, _) = motion(650.0);
        let track = PlayerTrack {
            last: Some(history[7]),
            history: history.into(),
        };
        let tracks = HashMap::from([(7, track)]);
        let users = HashMap::from([(1, 7)]);
        let mut event = EventRecord {
            server_tick: Some(108),
            packet_sequence: 203,
            event: json!({"attacker":7,"inflictor_ent_index":1})
                .as_object()
                .unwrap()
                .clone(),
            ..EventRecord::default()
        };
        assert!(nominate(&event, &tracks, &users, 0.015).is_some());
        event.packet_sequence = 204;
        assert!(nominate(&event, &tracks, &users, 0.015).is_none());
    }
}
