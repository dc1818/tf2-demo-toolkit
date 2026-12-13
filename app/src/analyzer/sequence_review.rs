//! Read-only comparisons for complete SourceTV exports. No production scoring changes.
use super::*;

const TOTAL_CAP: i64 = 2 * SEQUENCE_GAP;

fn groups<'a>(kills: &[&'a Death], extended: bool, spawns: &[(i64, i64)]) -> Vec<Vec<&'a Death>> {
    let mut result: Vec<Vec<&Death>> = Vec::new();
    for &kill in kills {
        let continues = result.last().is_some_and(|group| {
            let first = group[0].event_tick;
            if !extended {
                return kill.event_tick - first <= SEQUENCE_GAP;
            }
            let last = group.last().unwrap().event_tick;
            kill.event_tick - last <= SEQUENCE_GAP
                && kill.event_tick - first <= TOTAL_CAP
                && !group.iter().any(|previous| previous.victim == kill.victim)
                && !spawns.iter().any(|&(tick, user)| {
                    first < tick
                        && tick <= kill.event_tick
                        && (user == kill.attacker
                            || group
                                .iter()
                                .any(|k| k.victim == user && k.event_tick < tick))
                })
        });
        if continues {
            result.last_mut().unwrap().push(kill);
        } else {
            result.push(vec![kill]);
        }
    }
    result
}

fn bounds(group: &[&Death]) -> Value {
    let first = group[0];
    let last = group.last().unwrap();
    let duration = last.event_tick - first.event_tick;
    json!({
        "clip_start_tick": (first.demo_tick - PRE_ROLL).max(0),
        "clip_end_tick": last.demo_tick + POST_ROLL,
        "demo_ticks": group.iter().map(|k| k.demo_tick).collect::<Vec<_>>(),
        "victims": group.iter().map(|k| k.victim).collect::<Vec<_>>(),
        "duration_ticks": duration,
        "trial_duration_penalty": -2.0 * (duration - SEQUENCE_GAP).max(0) as f64 / TICKS_PER_SECOND,
    })
}

fn wipe_trial(candidate: &Candidate) -> Option<Value> {
    let bonus = candidate
        .score_breakdown
        .iter()
        .find(|b| b["reason"] == "sequence_finished_enemy_team")?;
    let first = candidate.kills.first()?;
    let state = &first["state_evidence"];
    let alive = state["enemy_alive_before"].as_u64()?;
    let roster = state["enemy_state_roster"].as_u64()?;
    let victims: HashSet<_> = candidate
        .kills
        .iter()
        .filter_map(|kill| kill["victim_user_id"].as_i64())
        .collect();
    let last = candidate.kills.last()?["event_tick"].as_i64()?;
    let respawn = candidate.kills.iter().any(|kill| {
        kill["state_evidence"]["victim_next_respawn_tick"]
            .as_i64()
            .is_some_and(|t| t <= last)
    });
    let original = bonus["points"].as_f64()?;
    let trial =
        if roster < 4 || alive == 0 || alive > roster || respawn || victims.len() as u64 != alive {
            None
        } else {
            Some(original * alive as f64 / roster as f64)
        };
    Some(
        json!({"candidate":candidate.candidate_id, "alive":alive, "roster":roster,
        "unique_victims":victims.len(), "observed_respawn":respawn,
        "bonus_before": original, "trial_bonus":trial, "score_before":candidate.overall_score,
        "trial_score":trial.map(|points| candidate.overall_score - original + points)}),
    )
}

pub(super) fn report(path: &Path) -> Result<Value> {
    let manifest = read_json(&path.join("manifest.json"));
    anyhow::ensure!(
        manifest["demo_capture"]["classification"] == "stv"
            && manifest["parser_reported_incomplete"] == false,
        "review requires a complete SourceTV export"
    );
    let header = read_json(&path.join("header.json"));
    anyhow::ensure!(
        header["ticks"].as_i64().is_some_and(|t| t > 0),
        "missing demo tick count"
    );
    let events = event_review::load(&path.join("events.ndjson"))?;
    let (bleeds, drops) = event_review::evidence(&events);
    let context = capture_context(
        &events,
        &header,
        &manifest,
        &read_json(&path.join("players.json")),
    );
    let rounds = build_rounds(&events, header["ticks"].as_i64().unwrap_or_default());
    let mut deaths = normalized_deaths(&events, &rounds, &context, &HashMap::new());
    deaths.sort_by_key(|d| {
        (
            d.round_index,
            d.attacker,
            d.event_tick,
            d.packet_sequence,
            d.event_index,
        )
    });
    let spawns: Vec<_> = events
        .iter()
        .filter(|e| e.event_type == "player_spawn")
        .map(|e| (e.analysis_tick(), e.int(&["user_id", "userid"])))
        .collect();
    let mut changes = Vec::new();
    let mut before_count = 0;
    let mut after_count = 0;
    for bucket in deaths.chunk_by(|a, b| a.round_index == b.round_index && a.attacker == b.attacker)
    {
        let kills: Vec<_> = bucket.iter().collect();
        let before = groups(&kills, false, &spawns);
        let after = groups(&kills, true, &spawns);
        before_count += before.len();
        after_count += after.len();
        if before.iter().map(Vec::len).ne(after.iter().map(Vec::len)) {
            changes.push(
                json!({"round":bucket[0].round_index,"attacker":bucket[0].attacker,
                    "before":before.iter().map(|g| bounds(g)).collect::<Vec<_>>(),
                    "after":after.iter().map(|g| bounds(g)).collect::<Vec<_>>() }),
            );
        }
    }
    let file = path.join("frag_candidates.ndjson");
    let candidates = if file.is_file() {
        read_ndjson::<Candidate>(&file, None, None)?
    } else {
        vec![]
    };
    let wipes: Vec<_> = candidates.iter().filter_map(wipe_trial).collect();
    let mut seen = HashSet::new();
    let mut profiles = Vec::new();
    for c in &candidates {
        anyhow::ensure!(
            !c.candidate_id.is_empty() && seen.insert((&c.source_demo, &c.candidate_id)),
            "missing or duplicate candidate identity"
        );
        profiles.push(profile(c));
    }
    Ok(
        json!({"version":"offline-review-v1","demo":manifest["source_demo"], "kills": deaths.len(), "before":before_count,
            "after":after_count, "changes":changes, "candidates":candidates.len(), "wipes":wipes,
            "bleed":bleeds,"drops":drops,"profiles":profiles}),
    )
}

pub(crate) fn review_export(path: &Path, output: &Path) -> Result<()> {
    let bytes = serde_json::to_vec_pretty(&report(path)?)?;
    File::create_new(output)
        .with_context(|| format!("cannot create new report {}", output.display()))?
        .write_all(&bytes)?;
    Ok(())
}

// Hypothetical weights only. No server classification or automatic profile selection.
fn profile(c: &Candidate) -> Value {
    let trial = |tag: &str| {
        c.overall_score
            + if c.tags.iter().any(|s| s == tag) {
                3.0
            } else {
                0.0
            }
    };
    let victims: BTreeSet<_> = c
        .kills
        .iter()
        .filter_map(|k| {
            k["victim_user_id"]
                .as_i64()
                .filter(|v| (1..65535).contains(v))
        })
        .collect();
    let category = if c.kills.iter().any(|k| {
        !k["victim_user_id"]
            .as_i64()
            .is_some_and(|v| (1..65535).contains(&v))
    }) {
        "unknown"
    } else {
        match victims.len() {
            0 => "0",
            1 => "1",
            2 => "2",
            _ => "3+",
        }
    };
    json!({"version":"sensitivity-v1","demo":Path::new(&c.source_demo).file_name().and_then(|s|s.to_str()),"candidate":c.candidate_id,"original":c.overall_score,"ticks":c.point_of_kill_ticks,
 "competitive":trial("medic_pick"),"pub":trial("multi_kill"),"fallback":c.overall_score,
 "unique_victim_folder_preview":category,"primary_tag":c.primary_tag,"tags":c.tags})
}

#[test]
fn stable_profiles_and_folder_preview() {
    let mut c = Candidate {
        overall_score: 22.0,
        tags: vec!["medic_pick".into(), "medic_pick".into()],
        ..Default::default()
    };
    let p = profile(&c);
    assert_eq!(p["competitive"], 25.0);
    assert_eq!(p["pub"], 22.0);
    assert_eq!(p["fallback"], 22.0);
    assert_eq!(p["unique_victim_folder_preview"], "0");
    for (v, expected) in [(2, "1"), (2, "1"), (3, "2"), (4, "3+"), (0, "unknown")] {
        c.kills.push(json!({"victim_user_id":v}));
        assert_eq!(profile(&c)["unique_victim_folder_preview"], expected);
    }
}

#[test]
fn wipe_trial_distinguishes_cleanup_and_withholds_on_respawn() {
    let mut candidate = Candidate {
        overall_score: 40.0,
        score_breakdown: vec![json!({"reason":"sequence_finished_enemy_team","points":18.0})],
        kills: vec![
            json!({"victim_user_id":1,"event_tick":100,"state_evidence":{
            "enemy_alive_before":1,"enemy_state_roster":6}}),
        ],
        ..Default::default()
    };
    assert_eq!(wipe_trial(&candidate).unwrap()["trial_bonus"], 3.0);
    candidate.kills[0]["state_evidence"]["enemy_alive_before"] = json!(2);
    candidate
        .kills
        .push(json!({"victim_user_id":2,"event_tick":240}));
    assert_eq!(wipe_trial(&candidate).unwrap()["trial_bonus"], 6.0);
    candidate.kills[0]["state_evidence"]["victim_next_respawn_tick"] = json!(230);
    assert!(wipe_trial(&candidate).unwrap()["trial_bonus"].is_null());
}

#[test]
fn sequence_controls() {
    let deaths = [0, 267, 534, 535, 803].map(|tick| Death {
        event_tick: tick,
        victim: tick + 10,
        attacker: 1,
        ..Default::default()
    });
    let kills: Vec<_> = deaths.iter().collect();
    let lengths = |extended, spawns: &[(i64, i64)]| {
        groups(&kills, extended, spawns)
            .iter()
            .map(Vec::len)
            .collect::<Vec<_>>()
    };
    assert_eq!(lengths(false, &[]), [2, 2, 1]);
    assert_eq!(lengths(true, &[]), [3, 1, 1]);
    assert_eq!(lengths(true, &[(268, 10)]), [2, 2, 1]);
    assert_eq!(lengths(true, &[(268, 1)]), [2, 2, 1]);
}
