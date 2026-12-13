use super::*;
use serde_json::json;

fn candidate() -> Candidate {
    Candidate {
        source_demo: "fixture.dem".into(),
        attacker_user_id: 17,
        attacker_class: "soldier".into(),
        attacker_team: "BLU".into(),
        clip_start_tick: 10,
        clip_end_tick: 14,
        point_of_kill_ticks: vec![10, 10, 13],
        ..Default::default()
    }
}

fn packet(t: i32) -> Value {
    json!({"demo_tick":t,"packet_sequence":t+1,"server_tick":t+900,"tick_namespace":"server",
        "players":[{"user_id":17,"entity_id":4,"steam_id":"steam17","class":"Soldier",
        "team":"Blue","in_pvs":true,"life_state":"alive","health":170,
        "position":[70,80,90],"velocity":[3,4,12]}]})
}

#[test]
fn reads_demo_ticks_and_requires_a_unique_matching_player() {
    let c = candidate();
    let read = |v: Value| sample(serde_json::from_value(v).unwrap(), &c, Some("steam17"));
    let (_, p) = read(packet(10)).unwrap();
    assert_eq!((p.tick, p.hp, p.speed, p.x, p.y), (10, 170., 13., 70., 80.));
    for (field, value) in [
        ("team", json!("red")),
        ("class", json!("Spy")),
        ("in_pvs", json!(false)),
        ("user_id", json!(18)),
        ("steam_id", json!("steam18")),
        ("life_state", json!("death")),
        ("position", Value::Null),
        ("health", json!(0)),
    ] {
        let mut v = packet(10);
        v["players"][0][field] = value;
        assert!(read(v).is_none(), "{field}");
    }
    let mut v = packet(11);
    let duplicate = v["players"][0].clone();
    v["players"].as_array_mut().unwrap().push(duplicate);
    assert!(read(v).is_none());
}

#[test]
fn indexed_reads_skip_ambiguous_ticks_and_reject_identity_changes() {
    let root = std::env::temp_dir().join(format!(
        "tf2-graph-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_nanos_opt().unwrap()
    ));
    let dir = root.join("child");
    std::fs::create_dir_all(&dir).unwrap();
    std::fs::write(
        dir.join("manifest.json"),
        json!({"source_demo":"fixture.dem",
        "parser_reported_incomplete":false,"server_tick_interval":0.015})
        .to_string(),
    )
    .unwrap();
    let mut c = candidate();
    c.extra.insert(
        "batch_context".into(),
        json!({"export_directory":"old/child"}),
    );
    let path = dir.join("state_samples.ndjson");
    let lines = [10, 11, 11, 13, 14]
        .map(|t| packet(t).to_string())
        .join("\n");
    std::fs::write(&path, &lines).unwrap();
    let meta = path.metadata().unwrap();
    let modified = meta.modified().unwrap().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos();
    let mut bytes = b"TF2IDX01".to_vec();
    bytes.extend(meta.len().to_le_bytes());
    bytes.extend(modified.to_le_bytes());
    let mut offset = 0u64;
    for (tick, line) in [10u32, 11, 11, 13, 14].into_iter().zip(lines.split_inclusive('\n')) {
        bytes.extend(tick.to_le_bytes());
        bytes.extend(offset.to_le_bytes());
        offset += line.len() as u64;
    }
    let file = dir.join("state_samples.idx");
    std::fs::write(&file, &bytes).unwrap();
    let ticks = read_index(&file, &meta, 5).unwrap();
    assert_eq!(ticks[&10], Some(0));
    assert_eq!(ticks[&11], None);
    bytes[16] ^= 1;
    std::fs::write(&file, &bytes).unwrap();
    assert!(read_index(&file, &meta, 5).is_none());
    std::fs::remove_file(file).unwrap();
    let mut index = Index::default();
    assert!(index.load_current(&root, &c, || false).is_err());
    assert!(index.files.is_empty());
    let s = index.load(&root, &c).unwrap();
    assert_eq!(s.cues, vec![10, 13]);
    assert_eq!(
        s.points.iter().map(|p| p.tick).collect::<Vec<_>>(),
        [10, 13, 14]
    );
    assert!(!s.matched_steam);
    let reading = super::super::reading(super::super::exact(&s, 10));
    assert_eq!((reading.speed, reading.hp), (13, 170));
    assert!(!super::super::reading(super::super::exact(&s, 11)).available);
    c.attacker_user_id = 18;
    assert!(index.load(&root, &c).is_err());
    c.attacker_user_id = 17;
    std::fs::write(&path, lines.replacen("steam17", "different", 1)).unwrap();
    assert!(index.load(&root, &c).is_err());
    c.source_demo = "other.dem".into();
    assert!(index.load(&root, &c).is_err());
    std::fs::remove_file(path).unwrap();
    std::fs::remove_file(dir.join("manifest.json")).unwrap();
    std::fs::remove_dir(dir).unwrap();
    std::fs::remove_dir(root).unwrap();
}
