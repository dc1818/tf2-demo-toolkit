//! Packet-level evidence for the review command only.
use super::*;

pub(super) fn load(path: &Path) -> Result<Vec<EventRecord>> {
    let mut events = Vec::new();
    for line in BufReader::new(File::open(path)?).lines() {
        let line = line?;
        if line.trim().is_empty() {
            continue;
        }
        let value: Value = serde_json::from_str(&line)?;
        for field in ["demo_tick", "packet_sequence", "event_index_in_packet"] {
            anyhow::ensure!(
                value[field].as_u64().is_some(),
                "missing or invalid {field}"
            );
        }
        events.push(serde_json::from_value::<EventRecord>(value)?);
    }
    events.sort_by_key(|r| (r.packet_sequence, r.event_index_in_packet));
    Ok(events)
}

fn id(r: &EventRecord, key: &str) -> i64 {
    r.event
        .get(key)
        .and_then(Value::as_i64)
        .filter(|x| (1..65535).contains(x))
        .unwrap_or(0)
}

fn bleed(d: &EventRecord, group: &[&EventRecord]) -> &'static str {
    let a = id(d, "attacker");
    let v = id(d, "user_id");
    if d.event.get("weapon").and_then(Value::as_str) != Some("bleed_kill")
        || d.event.get("custom_kill").and_then(Value::as_i64) != Some(34)
    {
        return "conflicting_death_markers";
    }
    if d.tick_namespace != "server" || !d.server_tick.is_some_and(|t| t >= 0) {
        return "missing_clock";
    }
    if a == 0 || v == 0 || a == v {
        return "invalid_identity";
    }
    let Some(flags) = d.event.get("death_flags").and_then(Value::as_u64) else {
        return "unknown_flags";
    };
    if flags & 32 != 0 {
        return "feigned";
    }
    let Some(h) = group.iter().find(|r| r.event_type == "player_hurt") else {
        return "missing_hurt";
    };
    if group.len() != 2 {
        return "competing_events";
    }
    if h.tick_namespace != "server"
        || h.packet_sequence != d.packet_sequence
        || h.demo_tick != d.demo_tick
        || h.server_tick != d.server_tick
    {
        return "clock_mismatch";
    }
    if h.event_index_in_packet >= d.event_index_in_packet {
        return "order_mismatch";
    }
    if id(h, "attacker") != a || h.event.get("custom").and_then(Value::as_i64) != Some(34) {
        return "conflicting_damage";
    }
    if h.event.get("health").and_then(Value::as_i64) != Some(0) {
        return "unproven_lethal";
    }
    if !h
        .event
        .get("damage_amount")
        .and_then(Value::as_u64)
        .is_some_and(|x| x > 0)
    {
        return "missing_damage";
    }
    "lethal_bleed"
}

pub(super) fn evidence(events: &[EventRecord]) -> (Vec<Value>, Vec<Value>) {
    let mut bleeds = vec![];
    let mut drops = vec![];
    let mut groups: HashMap<_, Vec<_>> = HashMap::new();
    for e in events
        .iter()
        .filter(|r| matches!(r.event_type.as_str(), "player_hurt" | "player_death"))
    {
        groups
            .entry((e.server_tick, id(e, "user_id")))
            .or_default()
            .push(e);
    }
    let mut live = false;
    let mut roster = HashMap::new();
    for block in events.chunk_by(|a, b| a.packet_sequence == b.packet_sequence) {
        let mut reset = false;
        let mut end = false;
        let mut active = false;
        for e in block {
            match e.event_type.as_str() {
                "teamplay_round_start" | "teamplay_restart_round" => reset = true,
                "teamplay_round_win" | "teamplay_win_panel" | "round_end" | "tf_game_over" => {
                    end = true
                }
                "teamplay_round_active" => {
                    active = e.tick_namespace == "server" && e.server_tick.is_some()
                }
                _ => {}
            }
        }
        if reset || end {
            live = false;
            roster.clear();
        }
        if active && !end {
            live = true;
        }
        for e in block.iter().filter(|r| {
            r.event_type == "player_spawn"
                && r.tick_namespace == "server"
                && r.server_tick.is_some()
        }) {
            roster.insert(id(e, "user_id"), (e.int(&["team"]), e.int(&["class"])));
        }
        for e in block.iter().filter(|r| {
            matches!(
                r.event_type.as_str(),
                "player_team" | "player_disconnect" | "player_changeclass" | "player_connect"
            )
        }) {
            roster.remove(&id(e, "user_id"));
        }
        for d in block {
            let v = id(d, "user_id");
            let a = id(d, "attacker");
            if d.event_type == "player_death"
                && (d.text(&["weapon"]) == "bleed_kill" || d.int(&["custom_kill"]) == 34)
            {
                let verdict = bleed(d, &groups[&(d.server_tick, v)]);
                bleeds.push(json!({"packet_sequence":d.packet_sequence,"demo_tick":d.demo_tick,"server_tick":d.server_tick,"event_index_in_packet":d.event_index_in_packet,"attacker":a,"victim":v,"verdict":verdict}));
            }
            if d.event_type != "medic_death"
                || d.event.get("charged").and_then(Value::as_bool) != Some(true)
                || d.tick_namespace != "server"
                || d.server_tick.is_none()
            {
                continue;
            }
            let (team, class) = roster.get(&v).copied().unwrap_or_default();
            let other = roster.get(&a).map(|x| x.0).unwrap_or_default();
            let same = |r: &&EventRecord| {
                r.tick_namespace == "server"
                    && r.server_tick == d.server_tick
                    && r.demo_tick == d.demo_tick
                    && id(r, "user_id") == v
            };
            let deaths: Vec<_> = block
                .iter()
                .filter(same)
                .filter(|r| r.event_type == "player_death")
                .collect();
            let lethal: Vec<_> = block
                .iter()
                .filter(same)
                .filter(|r| {
                    r.event_type == "player_hurt"
                        && r.event.get("health").and_then(Value::as_i64) == Some(0)
                        && r.int(&["damage_amount"]) > 0
                })
                .collect();
            let reason = if !live || reset || end {
                "outside_verified_round"
            } else if a == 0 || v == 0 || class != 5 || !matches!((team, other), (2, 3) | (3, 2)) {
                "unverified_roster"
            } else if deaths.len() != 1
                || lethal.len() != 1
                || id(deaths[0], "attacker") != a
                || id(lethal[0], "attacker") != a
                || !deaths[0]
                    .event
                    .get("death_flags")
                    .and_then(Value::as_u64)
                    .is_some_and(|f| f & 32 == 0)
                || block
                    .iter()
                    .filter(same)
                    .filter(|r| r.event_type == "medic_death")
                    .count()
                    != 1
            {
                "unverified_death"
            } else if block
                .iter()
                .any(|r| r.event_type == "player_chargedeployed" && id(r, "user_id") == v)
            {
                "deployment_conflict"
            } else {
                "charged_death_review"
            };
            drops.push(json!({"tick":d.demo_tick,"medic":v,"attacker":a,"team":(team>0).then_some(team),"result":reason}));
        }
        for d in block
            .iter()
            .filter(|e| e.event_type == "player_death" && e.int(&["death_flags"]) & 32 == 0)
        {
            roster.remove(&id(d, "user_id"));
        }
    }
    (bleeds, drops)
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row(kind: &str, idx: i64, event: Value) -> EventRecord {
        EventRecord {
            event_type: kind.into(),
            tick_namespace: "server".into(),
            server_tick: Some(5),
            packet_sequence: 1,
            event_index_in_packet: idx,
            event: event.as_object().unwrap().clone(),
            ..Default::default()
        }
    }
    #[test]
    fn bleed_needs_ordered_unique_lethal_hurt() {
        let h = row(
            "player_hurt",
            0,
            json!({"user_id":5,"attacker":8,"damage_amount":4,"health":0,"custom":34}),
        );
        let d = row(
            "player_death",
            1,
            json!({"user_id":5,"attacker":8,"weapon":"bleed_kill","death_flags":0,"custom_kill":34}),
        );
        let verdict = |events: Vec<EventRecord>| evidence(&events).0[0]["verdict"].clone();
        assert_eq!(verdict(vec![h.clone(), d.clone()]), "lethal_bleed");
        assert_eq!(
            verdict(vec![h.clone(), h.clone(), d.clone()]),
            "competing_events"
        );
        assert_eq!(verdict(vec![d.clone()]), "missing_hurt");
        let mut late = h.clone();
        late.event_index_in_packet = 2;
        assert_eq!(verdict(vec![late, d.clone()]), "order_mismatch");
        for (key, value, expected) in [
            ("health", 83, "unproven_lethal"),
            ("custom", 0, "conflicting_damage"),
            ("attacker", 7, "conflicting_damage"),
        ] {
            let mut bad = h.clone();
            bad.event.insert(key.into(), json!(value));
            assert_eq!(verdict(vec![bad, d.clone()]), expected);
        }
        let mut fake = d;
        fake.event.insert("death_flags".into(), json!(32));
        assert_eq!(verdict(vec![h, fake]), "feigned");
    }
    #[test]
    fn charged_death_requires_opposing_spawns_and_live_round() {
        let mut rows = vec![
            row("teamplay_round_active", 0, json!({})),
            row("player_spawn", 1, json!({"user_id":2,"team":2,"class":5})),
            row("player_spawn", 2, json!({"user_id":7,"team":3,"class":1})),
            row(
                "player_hurt",
                3,
                json!({"user_id":2,"attacker":7,"health":0,"damage_amount":4}),
            ),
            row(
                "medic_death",
                4,
                json!({"user_id":2,"attacker":7,"charged":true}),
            ),
            row(
                "player_death",
                5,
                json!({"user_id":2,"attacker":7,"death_flags":0}),
            ),
        ];
        let result = |events: &[EventRecord]| evidence(events).1[0]["result"].clone();
        assert_eq!(result(&rows), "charged_death_review");
        assert_eq!(result(&rows[1..]), "outside_verified_round");
        rows.push(row("player_chargedeployed", 6, json!({"user_id":2})));
        assert_eq!(result(&rows), "deployment_conflict");
        rows.pop();
        rows[2].event.insert("team".into(), json!(2));
        assert_eq!(result(&rows), "unverified_roster");
        rows.push(row("teamplay_round_win", 6, json!({})));
        assert_eq!(result(&rows), "outside_verified_round");
        rows[4].event.insert("charged".into(), json!(false));
        assert!(evidence(&rows).1.is_empty());
    }
}
