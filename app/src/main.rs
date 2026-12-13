#![cfg_attr(target_os = "windows", windows_subsystem = "windows")]
#![recursion_limit = "256"]

mod paths;
mod candidate_preview;
mod motion;
mod analyzer;
mod guide;
mod guide_ui;
mod director_guide_ui;
mod output_plan;
mod keyframe_plan;
mod item_schema;
mod events_txt;
mod batch;
mod demo_playback;
mod models;
mod preflight;
mod parse_exports;
mod recording;
mod scheduler;
#[cfg(test)]
mod candidate_drag_tests;

use crate::{
    batch::{BatchController, ProgressEvent},
    models::{AppSettings, Candidate},
    recording::{
        estimate_recording_space, latest_recording_session, launch_hlae_batch,
        launch_manual_hlae_candidate, preview_candidate,
        recover_interrupted_profile, recover_recording_sessions, shutdown_active_recording,
        RecordingIndex, RecordingProgress, RecordingProgressSink, RecordingReconciliation,
    },
    scheduler::PerformanceProfile,
};
use anyhow::{Context, Result};
use parking_lot::Mutex;
use slint::winit_030::{winit, EventResult, WinitWindowAccessor};
use slint::{Model, ModelRc, SharedString, VecModel, Weak};
use std::{
    any::Any,
    backtrace::Backtrace,
    collections::BTreeSet,
    fs::{self, File, OpenOptions},
    io::{BufRead, BufReader, Write},
    panic::{self, AssertUnwindSafe},
    path::{Path, PathBuf},
    process::Command,
    sync::Arc,
    thread,
    time::Duration,
};

slint::include_modules!();

#[derive(Clone, Debug, Default)]
struct CandidateUiFilters {
    tag_query: String,
    maps: BTreeSet<String>,
    classes: BTreeSet<String>,
    server_types: BTreeSet<String>,
    recorded: Option<bool>,
    map_search: String,
    server_type_search: String,
}

impl CandidateUiFilters {
    fn matches(&self, candidate: &Candidate, recorded: bool) -> bool {
        if self.recorded.is_some_and(|wanted| wanted != recorded) {
            return false;
        }
        if !self.maps.is_empty()
            && !self
                .maps
                .iter()
                .any(|map| candidate.map_name.eq_ignore_ascii_case(map))
        {
            return false;
        }
        if !self.classes.is_empty() {
            let actual = canonical_candidate_class(&candidate.attacker_class);
            if !self
                .classes
                .iter()
                .any(|class| actual == canonical_candidate_class(class))
            {
                return false;
            }
        }
        let server_type = candidate_server_type(candidate);
        if !self.server_types.is_empty()
            && !self
                .server_types
                .iter()
                .any(|wanted| server_type.eq_ignore_ascii_case(wanted))
        {
            return false;
        }
        if !matches_tag_query(&candidate.tags, &self.tag_query) {
            return false;
        }
        true
    }
}

/// Commas separate required phrases; each phrase must occur within one tag.
/// Preserve the existing space-separated keyword search when no comma is used.
fn matches_tag_query(tags: &[String], query: &str) -> bool {
    let tags: Vec<_> = tags.iter().map(|tag| normalize_tag_search(tag)).collect();
    if query.contains(',') {
        query.split(',')
            .map(normalize_tag_search)
            .filter(|phrase| !phrase.is_empty())
            .all(|phrase| tags.iter().any(|tag| tag.contains(&phrase)))
    } else {
        normalize_tag_search(query).split_whitespace()
            .all(|word| tags.iter().any(|tag| tag.contains(word)))
    }
}

fn canonical_candidate_class(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "1" => "scout".into(),
        "2" => "sniper".into(),
        "3" => "soldier".into(),
        "4" | "demo" => "demoman".into(),
        "5" => "medic".into(),
        "6" | "heavyweapons" | "heavyweaponsguy" => "heavy".into(),
        "7" => "pyro".into(),
        "8" => "spy".into(),
        "9" | "engi" | "engie" => "engineer".into(),
        value => value.replace([' ', '_', '-'], ""),
    }
}

fn normalize_tag_search(value: &str) -> String {
    value.to_ascii_lowercase().replace(['_', '-'], " ")
        .split_whitespace().collect::<Vec<_>>().join(" ")
}

fn candidate_server_type(candidate: &Candidate) -> &str {
    if candidate.demo_context.mode_label.is_empty() {
        "Unknown / Mixed"
    } else {
        &candidate.demo_context.mode_label
    }
}

struct CandidateDetailText {
    player: String,
    player_meta: String,
    has_player: bool,
    map: String,
    map_meta: String,
    has_map: bool,
    demo: String,
    demo_meta: String,
    has_demo: bool,
    score: String,
    score_meta: String,
    summary: String,
    has_summary: bool,
    kills: String,
    has_kills: bool,
    score_breakdown: String,
    has_score_breakdown: bool,
    tags: String,
    has_tags: bool,
}

fn nonempty_json_string(value: &serde_json::Value) -> Option<&str> {
    value
        .as_str()
        .map(str::trim)
        .filter(|value| !value.is_empty())
}

fn humanize_identifier(value: &str) -> String {
    let spaced = value.trim().replace(['_', '-'], " ");
    let mut characters = spaced.chars();
    match characters.next() {
        Some(first) => format!(
            "{}{}",
            first.to_uppercase().collect::<String>(),
            characters.as_str()
        ),
        None => String::new(),
    }
}

fn humanize_weapon(value: &str) -> String {
    match value.trim().to_ascii_lowercase().as_str() {
        "grenadelauncher" | "tf_projectile_pipe" => "Grenade Launcher".into(),
        "stickybomb_launcher" | "tf_projectile_pipe_remote" => "Stickybomb Launcher".into(),
        "quickiebomb_launcher" => "Quickiebomb Launcher".into(),
        "loch_n_load" => "Loch-n-Load".into(),
        "iron_bomber" => "Iron Bomber".into(),
        "loose_cannon" | "loose_cannon_impact" | "loose_cannon_explosion" => "Loose Cannon".into(),
        "rocketlauncher" => "Rocket Launcher".into(),
        "quake_rl" => "The Original".into(),
        "directhit" => "Direct Hit".into(),
        "blackbox" => "Black Box".into(),
        "liberty_launcher" => "Liberty Launcher".into(),
        "airstrike" => "Air Strike".into(),
        "market_gardener" => "Market Gardener".into(),
        "sniperrifle" => "Sniper Rifle".into(),
        "compound_bow" | "huntsman" => "Huntsman".into(),
        "crusaders_crossbow" | "crossbow" => "Crusader's Crossbow".into(),
        "knife" => "Knife".into(),
        "backburner" => "Backburner".into(),
        "flaregun" => "Flare Gun".into(),
        "detonator" => "Detonator".into(),
        "scorch_shot" => "Scorch Shot".into(),
        "" => "Unknown weapon".into(),
        other => humanize_identifier(other),
    }
}

fn friendly_tag(value: &str) -> String {
    match value {
        "confirmed_airshot" => "Airshot".into(),
        "high_velocity" => "High Velocity".into(),
        "direct_airshot" => "direct-hit airshot".into(),
        "long_flight_airshot" => "long-flight airshot".into(),
        "high_airshot" => "high relative airshot".into(),
        "skyward_airshot" => "steep skyward airshot".into(),
        "extreme_airshot" => "extreme skyward airshot".into(),
        "double_airshot_sequence" => "double-airshot sequence".into(),
        "airborne_projectile_kill" => "airborne projectile kill".into(),
        "rocket_jump_victim" => "rocket-jumping opponent kill".into(),
        "double_donk" => "double donk".into(),
        "market_garden" => "Market Garden".into(),
        "medic_pick" => "Medic pick".into(),
        "planted_sticky_kill" => "planted sticky kill".into(),
        "uber_drop" => "Über drop".into(),
        "medic_force" => "forced enemy Über".into(),
        "demoman_pick" => "Demoman pick".into(),
        "backstab" => "backstab".into(),
        "taunt_kill" => "taunt kill".into(),
        "shield_bash_kill" => "shield-bash kill".into(),
        "charge_melee_kill" => "charge melee kill".into(),
        "multi_kill" => "multi-kill".into(),
        "three_kill" => "three-kill sequence".into(),
        "four_kill_plus" => "four-or-more-kill sequence".into(),
        "rapid_sequence" => "rapid sequence".into(),
        "team_wipe" => "team wipe".into(),
        "player_count_swing" => "player-count swing".into(),
        "kills_to_secure_cap" => "kills that secured a capture".into(),
        "capture_denial_followup" => "capture denial".into(),
        "payload_progress_followup" => "payload progress after the frags".into(),
        "round_clinch" => "round-clinching sequence".into(),
        "late_round" => "late-round frags".into(),
        "random_full_crit" => "random full critical hit".into(),
        other => humanize_identifier(other).to_ascii_lowercase(),
    }
}

fn candidate_tag_text(candidate: &Candidate, multiline: bool, include_primary: bool) -> String {
    if candidate.tags.is_empty() {
        return "No frag tags were assigned.".into();
    }
    let mut groups = Vec::new();
    if include_primary {
        groups.push(format!(
            "Primary output category: {}",
            friendly_tag(&candidate.inferred_primary_tag())
        ));
    }
    for group in &candidate.tick_tags {
        if group.tags.is_empty() {
            continue;
        }
        groups.push(format!(
            "Tick {}: {}",
            group.demo_tick,
            group
                .tags
                .iter()
                .map(|tag| friendly_tag(tag))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if !candidate.sequence_tags.is_empty() {
        groups.push(format!(
            "Whole candidate: {}",
            candidate
                .sequence_tags
                .iter()
                .map(|tag| friendly_tag(tag))
                .collect::<Vec<_>>()
                .join(", ")
        ));
    }
    if candidate.tick_tags.is_empty() && candidate.sequence_tags.is_empty() {
        let tags = candidate
            .tags
            .iter()
            .map(|tag| friendly_tag(tag))
            .collect::<Vec<_>>()
            .join(", ");
        if candidate.point_of_kill_ticks.len() == 1 {
            groups.push(format!("Tick {}: {tags}", candidate.point_of_kill_ticks[0]));
        } else {
            groups.push(format!(
                "Legacy candidate (reparse for per-tick tags): {tags}"
            ));
        }
    }
    groups.join(if multiline { "\n" } else { " | " })
}

fn friendly_score_reason(value: &str) -> String {
    match value {
        "candidate_base" => "Base candidate value".into(),
        "confirmed_kritzkrieg_boosted_kill" => "Kritzkrieg-boosted kill".into(),
        "confirmed_market_garden" => "Confirmed Market Garden".into(),
        "confirmed_loose_cannon_double_donk" => "Confirmed Loose Cannon double donk".into(),
        "confirmed_sniper_dropshot" => "Confirmed airborne Sniper dropshot".into(),
        "confirmed_shield_bash_kill" => "Confirmed shield-bash kill".into(),
        "shield_charge_followed_by_melee_kill" => "Shield charge followed by a melee kill".into(),
        "player_melee_kill" => "Melee kill".into(),
        "confirmed_spy_backstab" => "Confirmed backstab".into(),
        "confirmed_taunt_kill" => "Confirmed taunt kill".into(),
        "medic_pick" => "Medic pick".into(),
        "confirmed_uber_drop" => "Medic killed with Über ready".into(),
        "demoman_pick" => "Demoman pick".into(),
        "state_confirmed_airshot" => "Airshot from player and projectile state".into(),
        "direct_airshot_proximity" => "Direct-hit airshot".into(),
        "long_flight_airshot" => "Long-flight airshot".into(),
        "relative_height_airshot_style" => "Relative height and upward aim bonus".into(),
        "state_confirmed_airborne_victim" => "Projectile kill on an airborne opponent".into(),
        "rocket_jump_victim" => "Killed a rocket-jumping opponent".into(),
        "streak_10_plus" => "Extended kill streak".into(),
        "random_full_crit" => "Random full-crit penalty".into(),
        "additional_kills" => "Additional unique victims".into(),
        "three_kill" => "Three-kill sequence bonus".into(),
        "four_kill_plus" => "Four-or-more-kill sequence bonus".into(),
        "multiple_confirmed_airshots" => "Multiple airshots".into(),
        "sequence_finished_enemy_team" => "Sequence eliminated every remaining enemy".into(),
        "enemy_medic_forced_uber_after_sequence" => {
            "Sequence forced the enemy Medic to Über".into()
        }
        "sequence_created_player_count_window" => "Sequence created a player advantage".into(),
        "sack_uber_recovery_after_losses" => {
            "Recovered an Über disadvantage after team losses".into()
        }
        "sack_uber_medic_equalizer" => "Medic pick equalized the Über situation".into(),
        "rapid_sequence" => "Rapid multi-kill sequence".into(),
        "projectile_sequence" => "Projectile frag sequence".into(),
        "late_round" => "Late-round impact".into(),
        "team_won_immediately_after_sequence" => "Team won immediately after the sequence".into(),
        "building_destruction_led_to_kills" => "Building destruction led into the frags".into(),
        "kills_to_secure_cap" => "Frags directly secured a capture".into(),
        "kill_sequence_blocked_capture" => "Frag sequence denied a capture".into(),
        "kill_sequence_led_to_payload_progress" => "Frag sequence enabled payload progress".into(),
        "bookmark" => "User-bookmarked moment".into(),
        other => humanize_identifier(other),
    }
}

fn human_join(values: &[String]) -> String {
    match values {
        [] => String::new(),
        [only] => only.clone(),
        [first, second] => format!("{first} and {second}"),
        _ => format!(
            "{}, and {}",
            values[..values.len() - 1].join(", "),
            values.last().unwrap()
        ),
    }
}

fn known_candidate_player_name(candidate: &Candidate) -> Option<String> {
    candidate
        .extra
        .get("attacker_name")
        .and_then(nonempty_json_string)
        .or_else(|| {
            candidate
                .kills
                .first()
                .and_then(|kill| kill.get("attacker_name"))
                .and_then(nonempty_json_string)
        })
        .or_else(|| {
            candidate
                .kills
                .first()
                .and_then(|kill| kill.get("state_evidence"))
                .and_then(|state| state.get("attacker"))
                .and_then(|attacker| attacker.get("name"))
                .and_then(nonempty_json_string)
        })
        .or_else(|| {
            (candidate.demo_context.pov_player_user_id == Some(candidate.attacker_user_id))
                .then_some(candidate.demo_context.header_nick.as_deref())
                .flatten()
        })
        .map(str::to_owned)
}

fn candidate_player_name(candidate: &Candidate) -> String {
    known_candidate_player_name(candidate).unwrap_or_else(|| format!("Player #{}", candidate.attacker_user_id))
}

fn kill_notes(kill: &serde_json::Value) -> Vec<String> {
    let mut notes = Vec::new();
    let state = kill.get("state_evidence");
    let projectile = state.and_then(|value| value.get("projectile"));
    let airborne = state
        .and_then(|value| value.get("victim_airborne_before_projectile_impact"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    let airshot_eligible = projectile
        .and_then(|value| value.get("airshot_eligible"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false);
    if airborne && airshot_eligible {
        notes.push("Airshot".into());
    }
    if airborne
        && projectile
            .and_then(|value| value.get("impact_proximity"))
            .and_then(serde_json::Value::as_str)
            == Some("direct")
    {
        notes.push("direct hit".into());
    }
    if state
        .and_then(|value| value.get("confirmed_double_donk"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        notes.push("double donk".into());
    }
    if state
        .and_then(|value| value.get("confirmed_kritzkrieg_boost"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        notes.push("Kritzkrieg boosted".into());
    }
    if state
        .and_then(|value| value.get("confirmed_uber_drop"))
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
    {
        notes.push("Über drop".into());
    }
    if kill
        .get("rocket_jump_victim")
        .and_then(serde_json::Value::as_bool)
        .unwrap_or(false)
        && !notes.iter().any(|note| note == "Airshot")
    {
        notes.push("rocket-jumping opponent".into());
    }
    notes
}

fn candidate_detail_text(candidate: &Candidate) -> CandidateDetailText {
    let known_player = known_candidate_player_name(candidate);
    let has_player = known_player.is_some()
        || (candidate.attacker_user_id != 0
            && !candidate.attacker_class.eq_ignore_ascii_case("bookmark"));
    let player = known_player
        .unwrap_or_else(|| format!("Player #{}", candidate.attacker_user_id));
    let class = if candidate.attacker_class.is_empty() {
        "Unknown class".into()
    } else {
        humanize_identifier(&candidate.attacker_class)
    };
    let team = if candidate.attacker_team.is_empty() {
        "Unknown team".into()
    } else {
        candidate.attacker_team.to_ascii_uppercase()
    };
    let has_map = !candidate.map_name.trim().is_empty();
    let map = candidate.map_name.clone();
    let demo_name = Path::new(&candidate.source_demo)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or(candidate.source_demo.as_str());
    let round = if candidate.round_index > 0 {
        format!(" • Round {}", candidate.round_index)
    } else {
        String::new()
    };
    let mut map_meta_parts = Vec::new();
    if candidate_server_type(candidate) != "Unknown / Mixed" {
        map_meta_parts.push(candidate_server_type(candidate).to_owned());
    }
    if !round.is_empty() {
        map_meta_parts.push(round.trim_start_matches(" • ").to_owned());
    }
    let map_meta = map_meta_parts.join(" • ");
    let has_demo = !demo_name.trim().is_empty();
    let demo = demo_name.to_owned();
    let demo_meta = "Source demo file".to_owned();
    let kill_count = candidate.kill_count();
    let kill_word = if kill_count == 1 { "kill" } else { "kills" };

    let mut victims = Vec::new();
    let mut weapons = BTreeSet::new();
    let mut kill_lines = Vec::new();
    for (index, kill) in candidate.kills.iter().enumerate() {
        let victim_id = kill
            .get("victim_user_id")
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_default();
        let victim_name = kill
            .get("victim_name")
            .and_then(nonempty_json_string)
            .or_else(|| {
                kill.get("state_evidence")
                    .and_then(|state| state.get("victim"))
                    .and_then(|victim| victim.get("name"))
                    .and_then(nonempty_json_string)
            })
            .map(str::to_owned)
            .unwrap_or_else(|| format!("Player #{victim_id}"));
        let victim_class = kill
            .get("victim_class")
            .and_then(nonempty_json_string)
            .map(humanize_identifier)
            .unwrap_or_default();
        let victim_display = if victim_class.is_empty() {
            victim_name
        } else {
            format!("{victim_name} ({victim_class})")
        };
        if !victims.contains(&victim_display) {
            victims.push(victim_display.clone());
        }
        let weapon = humanize_weapon(
            kill.get("weapon")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default(),
        );
        if weapon != "Unknown weapon" {
            weapons.insert(weapon.clone());
        }
        let tick = kill
            .get("demo_tick")
            .or_else(|| kill.get("tick"))
            .and_then(serde_json::Value::as_i64)
            .unwrap_or_default();
        let notes = kill_notes(kill);
        let note = if notes.is_empty() {
            String::new()
        } else {
            format!(" ({})", notes.join(", "))
        };
        kill_lines.push(format!(
            "{}. Tick {} — {} with {}{}",
            index + 1,
            tick,
            victim_display,
            weapon,
            note
        ));
    }

    let sequence_seconds = candidate
        .metrics
        .get("duration_seconds")
        .and_then(serde_json::Value::as_f64)
        .unwrap_or_else(|| {
            let first = candidate
                .kills
                .first()
                .and_then(|kill| kill.get("server_tick"))
                .and_then(serde_json::Value::as_i64)
                .unwrap_or_default();
            let last = candidate
                .kills
                .last()
                .and_then(|kill| kill.get("server_tick"))
                .and_then(serde_json::Value::as_i64)
                .unwrap_or(first);
            (last - first).max(0) as f64 / 66.666_666_7
        });
    let mut summary = if kill_count == 0 {
        if candidate.bookmark_comment.trim().is_empty() {
            candidate
                .extra
                .get("description")
                .or_else(|| candidate.extra.get("summary"))
                .and_then(nonempty_json_string)
                .map(str::to_owned)
                .unwrap_or_else(|| "A non-kill candidate was identified.".into())
        } else {
            let location = has_map.then_some(map.as_str()).unwrap_or("this demo");
            format!("A bookmarked moment was identified on {location}: {}", candidate.bookmark_comment.trim())
        }
    } else if kill_count == 1 {
        format!("{player}, playing {class} for {team}, gets a kill on {map}")
    } else {
        format!("{player}, playing {class} for {team}, gets a {kill_count}-kill sequence on {map}")
    };
    if kill_count > 1 && sequence_seconds > 0.0 {
        summary.push_str(&format!(" over {sequence_seconds:.1} seconds"));
    }
    if !victims.is_empty() {
        summary.push_str(&format!(", eliminating {}", human_join(&victims)));
    }
    let weapons = weapons.into_iter().collect::<Vec<_>>();
    if !weapons.is_empty() {
        summary.push_str(&format!(" with {}", human_join(&weapons)));
    }
    if !summary.ends_with('.') {
        summary.push('.');
    }

    let highlight_priority = [
        "team_wipe",
        "kills_to_secure_cap",
        "capture_denial_followup",
        "round_clinch",
        "uber_drop",
        "medic_force",
        "double_airshot_sequence",
        "confirmed_airshot",
        "direct_airshot",
        "double_donk",
        "market_garden",
        "backstab",
        "taunt_kill",
        "shield_bash_kill",
        "charge_melee_kill",
        "three_kill",
        "four_kill_plus",
        "rapid_sequence",
        "player_count_swing",
        "medic_pick",
        "demoman_pick",
        "late_round",
    ];
    let highlights = highlight_priority
        .iter()
        .filter(|wanted| candidate.tags.iter().any(|tag| tag.as_str() == **wanted))
        .take(5)
        .map(|tag| friendly_tag(tag))
        .collect::<Vec<_>>();
    if !highlights.is_empty() {
        summary.push_str(&format!(" Highlights include {}.", human_join(&highlights)));
    }

    let score_breakdown = if candidate.score_breakdown.is_empty() {
        String::new()
    } else {
        candidate
            .score_breakdown
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let reason = friendly_score_reason(
                    item.get("reason")
                        .and_then(serde_json::Value::as_str)
                        .unwrap_or("score adjustment"),
                );
                let points = item
                    .get("points")
                    .and_then(serde_json::Value::as_f64)
                    .unwrap_or_default();
                let tick = item
                    .get("event_tick")
                    .and_then(serde_json::Value::as_i64)
                    .filter(|tick| *tick > 0)
                    .map(|tick| format!(" at server tick {tick}"))
                    .unwrap_or_default();
                let count = item
                    .get("count")
                    .and_then(serde_json::Value::as_u64)
                    .filter(|count| *count > 0)
                    .map(|count| format!(" ({count} counted)"))
                    .unwrap_or_default();
                format!("{}. {reason}: {points:+.1} points{tick}{count}", index + 1)
            })
            .collect::<Vec<_>>()
            .join("\n")
    };

    let mut player_meta_parts = Vec::new();
    if class != "Unknown class" && !class.eq_ignore_ascii_case("bookmark") {
        player_meta_parts.push(class.clone());
    }
    if team != "Unknown team" {
        player_meta_parts.push(team.clone());
    }
    if candidate.attacker_user_id != 0 {
        player_meta_parts.push(format!("User ID #{}", candidate.attacker_user_id));
    }
    let player_meta = player_meta_parts.join(" • ");
    let score_meta = if kill_count > 0 {
        format!(
            "{kill_count} {kill_word} • Clip ticks {}–{}",
            candidate.clip_start_tick, candidate.clip_end_tick
        )
    } else if candidate.clip_start_tick != 0 || candidate.clip_end_tick != 0 {
        format!(
            "Clip ticks {}–{}",
            candidate.clip_start_tick, candidate.clip_end_tick
        )
    } else {
        "Candidate score".into()
    };
    let tags = if candidate.tags.is_empty() {
        String::new()
    } else {
        candidate_tag_text(candidate, true, true)
    };

    CandidateDetailText {
        player,
        player_meta,
        has_player,
        map,
        map_meta,
        has_map,
        demo,
        demo_meta,
        has_demo,
        score: format!("{:.1} POINTS", candidate.overall_score),
        score_meta,
        summary,
        has_summary: true,
        kills: kill_lines.join("\n"),
        has_kills: !kill_lines.is_empty(),
        has_score_breakdown: !score_breakdown.is_empty(),
        score_breakdown,
        has_tags: !tags.is_empty(),
        tags,
    }
}

fn filter_summary(selected: &BTreeSet<String>, plural: &str) -> String {
    match selected.len() {
        0 => format!("All {plural}"),
        1 => selected.iter().next().cloned().unwrap_or_default(),
        count => format!("{count} {plural} selected"),
    }
}

fn class_summary(classes: &BTreeSet<String>) -> String {
    if classes.is_empty() {
        return "All classes".into();
    }
    classes.iter().map(String::as_str).collect::<Vec<_>>().join(", ")
}

fn filter_dropdown_width(values: &BTreeSet<String>, minimum: i32, supporting_text: &[&str]) -> i32 {
    let longest = values
        .iter()
        .map(|value| value.chars().count())
        .chain(supporting_text.iter().map(|value| value.chars().count()))
        .max()
        .unwrap_or_default();
    let estimated = longest.saturating_mul(8).saturating_add(52);
    minimum.max(estimated.min(i32::MAX as usize) as i32)
}

fn candidate_tags_width(rows: &[CandidateRow]) -> i32 {
    let longest = rows
        .iter()
        .map(|row| row.tag_width)
        .max()
        .unwrap_or_default();
    118.max(longest)
}

fn selectable_options(
    values: BTreeSet<String>,
    selected: &BTreeSet<String>,
    search: &str,
) -> Vec<FilterOption> {
    let search = search.trim().to_ascii_lowercase();
    values
        .into_iter()
        .filter(|value| search.is_empty() || value.to_ascii_lowercase().contains(&search))
        .map(|value| FilterOption {
            selected: selected.contains(&value),
            value: value.into(),
        })
        .collect()
}

fn sync_candidate_filter_controls(ui: &AppWindow, state: &State) {
    let maps = state
        .candidates
        .iter()
        .filter_map(|candidate| {
            (!candidate.map_name.is_empty()).then(|| candidate.map_name.clone())
        })
        .collect::<BTreeSet<_>>();
    let server_types = state
        .candidates
        .iter()
        .map(|candidate| candidate_server_type(candidate).to_owned())
        .collect::<BTreeSet<_>>();
    let filters = &state.candidate_filters;

    ui.set_map_filter_width(filter_dropdown_width(
        &maps,
        180,
        &["All maps", "Search maps...", "maps selected"],
    ));
    ui.set_server_type_filter_width(filter_dropdown_width(
        &server_types,
        220,
        &[
            "All server types",
            "Search server types...",
            "server types selected",
        ],
    ));

    ui.set_map_filter_options(ModelRc::new(VecModel::from(selectable_options(
        maps,
        &filters.maps,
        &filters.map_search,
    ))));
    ui.set_server_type_filter_options(ModelRc::new(VecModel::from(selectable_options(
        server_types,
        &filters.server_types,
        &filters.server_type_search,
    ))));
    ui.set_map_filter_summary(filter_summary(&filters.maps, "maps").into());
    ui.set_class_filter_summary(class_summary(&filters.classes).into());
    ui.set_server_type_filter_summary(filter_summary(&filters.server_types, "server types").into());
    ui.set_tag_filter(filters.tag_query.clone().into());
    ui.set_map_filter_search(filters.map_search.clone().into());
    ui.set_server_type_filter_search(filters.server_type_search.clone().into());
    ui.set_recorded_filter(
        match filters.recorded {
            Some(true) => "Yes",
            Some(false) => "No",
            None => "Any",
        }
        .into(),
    );

    let has_class = |class: &str| {
        filters
            .classes
            .iter()
            .any(|selected| selected.eq_ignore_ascii_case(class))
    };
    ui.set_selected_scout(has_class("Scout"));
    ui.set_selected_soldier(has_class("Soldier"));
    ui.set_selected_pyro(has_class("Pyro"));
    ui.set_selected_demoman(has_class("Demoman"));
    ui.set_selected_heavy(has_class("Heavy"));
    ui.set_selected_engineer(has_class("Engineer"));
    ui.set_selected_medic(has_class("Medic"));
    ui.set_selected_sniper(has_class("Sniper"));
    ui.set_selected_spy(has_class("Spy"));
}

struct State {
    demos: Vec<PathBuf>,
    export_root: Option<PathBuf>,
    recording_reconciliation_revision: u64,
    candidates: Vec<Candidate>,
    recorded: Vec<bool>,
    visible: Vec<usize>,
    selected: Vec<bool>,
    candidate_filters: CandidateUiFilters,
    settings: AppSettings,
    controller: Option<BatchController>,
    recording_index: RecordingIndex,
    last_recording_session: Option<PathBuf>,
    recording_active: bool,
    recovery_active: bool,
}

fn crash_log_path() -> PathBuf {
    crate::paths::data_root()
        .join("crash.log")
}

fn panic_payload_message(payload: &(dyn Any + Send)) -> String {
    payload
        .downcast_ref::<&str>()
        .map(|value| (*value).to_owned())
        .or_else(|| payload.downcast_ref::<String>().cloned())
        .unwrap_or_else(|| "non-text Rust panic".into())
}

fn install_panic_logger() {
    let previous = panic::take_hook();
    panic::set_hook(Box::new(move |info| {
        let path = crash_log_path();
        if let Some(parent) = path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(mut output) = OpenOptions::new().create(true).append(true).open(&path) {
            let message = info
                .payload()
                .downcast_ref::<&str>()
                .map(|value| (*value).to_owned())
                .or_else(|| info.payload().downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "non-text Rust panic".into());
            let location = info
                .location()
                .map(|location| {
                    format!(
                        "{}:{}:{}",
                        location.file(),
                        location.line(),
                        location.column()
                    )
                })
                .unwrap_or_else(|| "unknown location".into());
            let _ = writeln!(
                output,
                "\n[{}] PANIC: {}\nLocation: {}\nBacktrace:\n{}\n",
                chrono::Local::now().to_rfc3339(),
                message,
                location,
                Backtrace::force_capture(),
            );
        }
        previous(info);
    }));
}

// Debug-only visual regression capture. Never reads user settings or starts jobs.
#[cfg(debug_assertions)]
fn capture_ui_snapshots(directory: PathBuf) -> Result<()> {
    use std::{cell::RefCell, rc::Rc};
    use slint::ComponentHandle;
    fs::create_dir_all(&directory)?;
    let ui = AppWindow::new()?;
    candidate_preview::bind_window(&ui);
    ui.set_imported_demo_count(12);
    ui.set_imported_demos(ModelRc::new(VecModel::from((1..=12).map(|n| SharedString::from(format!("cp_process_match_{n:02}.dem"))).collect::<Vec<_>>())));
    ui.set_export_directory("D:/TF2/Parsed/Demo Toolkit Exports".into());
    ui.set_performance_profile("Medium".into());
    ui.set_parse_options_ready(true);
    ui.set_parse_estimate_overview("Estimated total time: 3m 20s (2m 10s parsing + 1m 10s analysis)\nEstimated export size: 2.1 GiB | Required free space: 2.5 GiB | Available: 120 GiB".into());
    ui.set_parse_time_left("Estimated total: 3m 20s".into());
    ui.set_status_text("".into());
    ui.set_candidate_rows(ModelRc::new(VecModel::from((0..24).map(|index| CandidateRow {
        rank: index + 1, score: "90".into(), recorded: if index % 2 == 0 { "Recorded" } else { "" }.into(), map_name: "cp_process".into(), class_name: "Demoman".into(), ticks: "10000, 12000".into(), mode: "Competitive".into(), team: "RED".into(), ..Default::default()
    }).collect::<Vec<_>>())));
    ui.set_help_dialog_title("How to find the item schema".into());
    ui.set_help_dialog_body("Demo Toolkit checks the selected demo folders and your TF2 installation automatically.\n\n1. In Steam, open Team Fortress 2 > Properties > Installed Files > Browse.\n2. Look for tf/scripts/items/items_game.txt.\n3. Use Choose file to select it.\n\nThe schema is optional. You can continue without it.".into());
    let mut cases = vec![(800.,480.,0,false), (800.,480.,1,false), (800.,480.,2,false), (800.,480.,1,true), (900.,520.,0,false), (900.,520.,1,false), (900.,520.,2,false), (1280.,720.,1,false), (1480.,860.,0,false), (1480.,860.,1,false), (1480.,860.,2,false), (1920.,1080.,1,false), (800.,480.,4,false), (800.,480.,5,false), (800.,480.,6,false), (800.,480.,7,false), (800.,480.,8,false), (800.,480.,9,false), (1280.,720.,4,false), (1280.,720.,7,false), (1280.,720.,8,false), (1280.,720.,9,false), (1280.,720.,5,false), (800.,480.,12,false), (800.,480.,13,false), (800.,480.,14,false), (800.,480.,15,false), (1100.,600.,0,false), (1100.,600.,1,false), (1100.,600.,2,false), (1100.,600.,4,false), (1100.,600.,7,false), (1100.,600.,8,false), (1100.,600.,9,false), (1100.,600.,5,false), (1100.,600.,6,false), (1100.,600.,16,false), (1100.,600.,17,false), (800.,480.,16,false), (1100.,600.,18,false), (1480.,860.,6,false), (1320.,674.,18,false), (1320.,674.,1,false), (1320.,607.,2,false), (1320.,539.,4,false), (1320.,472.,7,false), (1320.,565.,8,false), (1320.,530.,9,false), (1320.,557.,5,false), (1100.,580.,18,false), (1100.,411.,7,false), (1100.,467.,4,false), (1100.,489.,8,false), (1320.,674.,19,false), (1100.,400.,20,false), (1320.,458.,20,false), (800.,480.,20,false), (900.,520.,20,false), (1480.,860.,21,false), (800.,480.,22,false), (1480.,860.,23,false), (800.,480.,24,false), (800.,480.,25,false)];
    for tour_step in guide::ORDER {
        for (width, height) in [(1320., 720.), (800., 480.)] {
            cases.push((width, height, 100 + tour_step, false));
        }
    }
    for dialog in 1..=3 { cases.push((800., 480., 200 + dialog, false)); }
    let preview_fixture = std::env::var_os("TF2_PREVIEW_FIXTURE");
    let clicked_row = Rc::new(std::cell::Cell::new(-1));
    let clicked = clicked_row.clone();
    ui.on_preview_row(move |row| clicked.set(row));
    if let Some(file) = &preview_fixture {
        let candidates = load_candidates(Path::new(file))?;
        anyhow::ensure!(!candidates.is_empty(), "empty preview fixture");
        let mut selected = vec![false; candidates.len()];
        selected[0] = true;
        let (_, rows) = build_candidate_rows(&candidates, &[], &selected, &CandidateUiFilters::default(), 0);
        ui.set_candidate_tags_width(candidate_tags_width(&rows));
        ui.set_candidate_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_preview_timeline(candidate_preview::timeline(&candidates[0]));
        if let Some(root) = std::env::var_os("TF2_MOTION_FIXTURE") {
            motion::fixture(&ui, Path::new(&root), &candidates[0])?;
        }
        ui.set_candidate_summary(format!("{} ranked candidates", candidates.len()).into());
        cases = vec![(1480.,860.,6,false),(900.,530.,6,false),(800.,480.,6,false),
            (1480.,860.,23,false),(1480.,860.,135,false),(900.,530.,135,false)];
        if ui.get_motion().count > 0 {
            cases.extend([(900.,530.,304,false),(800.,480.,304,false),(1480.,860.,304,false)]);
        }
        if ui.get_preview_timeline().cues.row_count() > 0 {
            cases.extend([(900.,530.,301,false),(900.,530.,302,false),(900.,530.,303,false)]);
            if ui.get_preview_timeline().cues.row_count() >= 2 {
                cases.extend([(900.,530.,305,false),(900.,530.,306,false),(900.,530.,307,false),
                    (800.,480.,307,false),(1280.,720.,307,false),(1480.,860.,307,false),(1920.,1080.,307,false),
                    (1340.,820.,307,false),(900.,530.,308,false),(800.,480.,308,false)]);
            }
        }
    }
    if std::env::var_os("TF2_BATCH_SETTINGS_FIXTURE").is_some() {
        cases = vec![(1280.,720.,4,false),(800.,480.,4,false),(900.,530.,4,false),(1480.,860.,6,false)];
        let settings = AppSettings {
            recording_output_directory: PathBuf::from("J:/"),
            batch_group_victims: true, batch_short_names: true, batch_launch_options: "-nojoy".into(),
            ..Default::default()
        };
        sync_batch_options(&ui, &settings);
        ui.set_recording_directory("J:/".into());
        ui.set_batch_stoppable(true);
    }
    let progress_fixture = std::env::var_os("TF2_PROGRESS_FIXTURE").is_some();
    if progress_fixture {
        cases = vec![(800.,480.,2,false),(1440.,850.,2,false),(900.,530.,2,false)];
    }
    let failure = Rc::new(RefCell::new(None::<String>));
    let capture_failure = failure.clone();
    let weak = ui.as_weak();
    let timer = slint::Timer::default();
    let mut frame = 0usize;
    timer.start(slint::TimerMode::Repeated, Duration::from_millis(if preview_fixture.is_some() { 950 } else { 250 }), move || {
        let Some(ui) = weak.upgrade() else { return };
        if frame / 2 >= cases.len() { let _ = slint::quit_event_loop(); return; }
        let (width, height, step, popup) = cases[frame / 2];
        if frame % 2 == 0 {
            eprintln!("Rendering case {}: {}x{} step {} popup {}", frame / 2, width, height, step, popup);
            // The snapshot backend can override the system DPI. Request the
            // physical pixel size that preserves the logical test coordinates.
            let size = slint::LogicalSize::new(width, height).to_physical(ui.window().scale_factor());
            ui.window().set_size(size);
            ui.set_frame_debug(format!("WINDOW {} x {}", width as u32, height as u32).into());
            ui.set_imported_demo_count(if step == 18 { 0 } else { 12 });
            ui.set_item_schema_available(step == 19);
            ui.set_item_schema(if step == 19 { "D:/TF2/tf/scripts/items/items_game.txt" } else { "" }.into());
            // Exercise asymmetric padding separately from the default view.
            ui.set_lead_seconds(if (301..=307).contains(&step) && step != 304 { 5 } else { 3 });
            ui.set_graphs_open(step == 304);
            ui.set_candidate_filters_open(step == 308);
            if step == 308 {
                ui.set_class_filter_summary(class_summary(&["Demoman","Engineer","Soldier","Sniper","Heavy","Medic"].map(String::from).into()).into());
                ui.set_selected_demoman(true);
                ui.set_selected_engineer(true);
                ui.set_selected_soldier(true);
                ui.set_selected_sniper(true);
                ui.set_selected_heavy(true);
                ui.set_selected_medic(true);
            }
            ui.set_selected_page(if (301..=308).contains(&step) { 1 } else if step == 20 || step == 25 { 3 } else if (21..=24).contains(&step) { 1 } else if step == 19 { 0 } else if step == 16 { 5 } else if step == 17 { 4 } else if step == 18 { 0 } else if step == 6 { 1 } else if step >= 4 { 2 } else { 0 });
            ui.set_has_export(step >= 4);
            ui.set_recording_settings_section(match step { 5 => 4, 7 => 1, 8 | 12..=15 => 2, 9 => 3, _ => 0 });
            ui.set_recording_format(match step { 12 => "JPG Image Sequence", 13 => "MOV - DNxHR", 14 => "AVI - Raw", _ => "MP4 - Standard" }.into());
            ui.set_mp4_compatibility(if step == 15 { "DaVinci Resolve / Universal" } else { "Custom" }.into());
            ui.set_parse_step(if step == 19 { 1 } else if step < 3 { step } else { 0 });
            ui.set_help_dialog_open(popup);
            ui.set_guide_open(false);
            ui.set_guide_dialog(if step == 25 { 1 } else { 0 });
            ui.set_show_tooltips(step != 24);
            ui.set_recording_ready(true);
            ui.set_selected_count(if preview_fixture.is_some() || (21..=24).contains(&step) { 1 } else { 0 });
            let tips = ui.global::<Tf2Tooltips>();
            tips.set_visible((21..=24).contains(&step));
            tips.set_anchor_x(if step == 23 { 39. } else if width < 1000. { 459. } else { 763.5 });
            tips.set_anchor_top(if step == 23 { 322. } else if width < 1000. { 73. } else { 240. });
            tips.set_anchor_bottom(if step == 23 { 344. } else if width < 1000. { 105. } else { 280. });
            tips.set_title(match step { 22 => "MANUAL CAMERA (MIRV)", 23 => "PREVIEW IN TF2", _ => "RECORD SELECTED" }.into());
            tips.set_body(match step {
                22 => "Choose custom angles and save camera positions as keyframes to create smooth movement. Useful for following a charge or showing an airshot from another angle.",
                23 => "Open this highlight in TF2 with your lead-in time. Your selection stays unchanged.",
                _ => "Automatically records your selected candidates using your Recording Settings: format, FPS, HUD, graphics and output folder.",
            }.into());
            tips.set_footer(match step { 22 => "Opens TF2 paused. You decide when to record.", 23 => "Previewing does not start recording.", _ => "Change these in Recording Settings." }.into());
            if (101..=100 + guide::MAX_STEP).contains(&step) {
                ui.set_has_export(true);
                ui.set_selected_count(1);
                ui.set_parse_started(step == 112);
                ui.set_busy(step == 112);
                guide_ui::show_step(&ui, step - 100);
                ui.set_guide_note(match step - 100 {
                    1 => "Add demos to continue, or load a previously parsed export using the gold button.",
                    8 => "Choose a valid export location. Item schema is optional.",
                    11 => "Use the app's Parse Demos button. The guide never starts parsing for you.",
                    12 => "Parsing stopped or results could not be loaded. Check Application Logs, then go Back to retry.",
                    13 => "This export has no candidates. Go Back to choose other demos, or pause the guide in Options.",
                    16 => "No rows match. Clear the search or relax Filters before selecting a candidate.",
                    _ => "",
                }.into());
            } else {
                ui.set_parse_started(false); ui.set_busy(false);
            }
            if progress_fixture {
                ui.set_parse_started(true);
                ui.set_busy(true);
                ui.set_has_export(false);
                let analyzing = frame >= 4;
                update_progress(&weak, ProgressEvent::Phase {
                    phase: if analyzing { 2 } else { 1 }, completed: if analyzing { 2 } else { 0 },
                    total: 7, fraction: if analyzing { 0.678 } else { 0.123 },
                    eta_seconds: Some(if analyzing { 42 } else { 135 }),
                    active_workers: 5, worker_limit: 5,
                });
                let mut lines = (1..=60).map(|i| format!("[{i:03}] Parsing  ·  0/7 demos finished  ·  5 active  ·  about {}s left", 190 - i)).collect::<Vec<_>>();
                lines.push(format!("[PARSE 005] C:/Example/Team Fortress 2/tf/demos/{}2026-12-05_22-34-54.dem (active 5/5)", "demo_folder_".repeat(12)));
                lines.push(format!("[{}] {} · 5 workers active · {}", ui.get_parse_percent(), ui.get_parse_phase(), ui.get_parse_time_left()));
                ui.set_log_text(lines.join("\n").into());
            }
            if preview_fixture.is_some() && (step == 23 || (301..=303).contains(&step) || (305..=307).contains(&step)) {
                let position = if step == 23 {
                    slint::LogicalPosition::new(39., 333.)
                } else {
                    let cues = ui.get_preview_timeline().cues;
                    let first = cues.row_data(0).unwrap().tick;
                    let last = cues.row_data(cues.row_count()-1).unwrap().tick;
                    let bounds = ui.invoke_timeline_bounds(first, last, 5, 3);
                    let tick = match step {301 | 305 => bounds.start, 302 => first, 307 => last, _ => bounds.end};
                    let ratio = (tick - bounds.view_start) as f32 / (bounds.view_end - bounds.view_start) as f32;
                    let (left, right, bottom) = if width <= 1220. || height <= 700. {
                        (211., 29., 74.)
                    } else { (296., 34., 88.) };
                    slint::LogicalPosition::new(left + ratio * (width-left-right), height - bottom + if matches!(step, 302 | 307) { 0. } else { 14. })
                };
                tips.set_visible(false);
                let weak = ui.as_weak();
                slint::Timer::single_shot(Duration::from_millis(180), move || {
                    if let Some(ui) = weak.upgrade() {
                        use slint::platform::{PointerEventButton, WindowEvent};
                        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
                        if (305..=307).contains(&step) {
                            let button = PointerEventButton::Left;
                            ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                            ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                            ui.window().dispatch_event(WindowEvent::PointerExited);
                        }
                    }
                });
            }
            if (201..=203).contains(&step) { ui.set_selected_page(0); ui.set_guide_dialog(step - 200); }

        } else {
            let result = (|| -> Result<()> {
                if preview_fixture.is_some() && (step == 23 || (301..=303).contains(&step)) {
                    let tips = ui.global::<Tf2Tooltips>();
                    let expected = match step { 301 => -1, 302 => -10, 303 => -2, _ => 1000 };
                    anyhow::ensure!(tips.get_visible() && tips.get_owner() == expected, "tooltip {expected} failed");
                } else {
                    ui.global::<Tf2Tooltips>().set_visible((21..=24).contains(&step));
                }
                if (101..=100 + guide::MAX_STEP).contains(&step) && !ui.global::<GuideFocus>().get_available() {
                    anyhow::bail!("Guide target {} is missing at {}x{}", step - 100, width, height);
                }
                if (305..=307).contains(&step) {
                    let cues = ui.get_preview_timeline().cues;
                    let first = cues.row_data(0).unwrap().tick;
                    let last = cues.row_data(cues.row_count()-1).unwrap().tick;
                    let bounds = ui.invoke_timeline_bounds(first, last, 5, 3);
                    let (index, tick) = match step {
                        305 => (-1, bounds.start), 306 => (-2, bounds.end),
                        _ => (cues.row_count() as i32 - 1, last)
                    };
                    anyhow::ensure!((ui.get_selected_marker(), ui.get_inspected_tick()) == (index,tick),
                        "wrong marker at {width}x{height}: got {} / {}, wanted {index} / {tick}", ui.get_selected_marker(), ui.get_inspected_tick());
                    anyhow::ensure!((ui.get_lead_seconds(), ui.get_outro_seconds()) == (5,3), "click changed padding");
                }
                let pixels = ui.window().take_snapshot()?;
                if step == 304 && width == 900. {
                    use slint::platform::{PointerEventButton, WindowEvent};
                    let drag = |x, y, end_x| {
                        let button = PointerEventButton::Left;
                        let position = slint::LogicalPosition::new(x, y);
                        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
                        ui.window().dispatch_event(WindowEvent::PointerPressed { position, button });
                        let position = slint::LogicalPosition::new(end_x, y);
                        ui.window().dispatch_event(WindowEvent::PointerMoved { position });
                        ui.window().dispatch_event(WindowEvent::PointerReleased { position, button });
                    };
                    let graph = ui.get_motion();
                    // Start inside the plot below the variable-height tag rows.
                    drag(135., 285., 370.);
                    let tick = ui.get_inspected_tick();
                    let expected = graph.start + ((graph.end - graph.start) as f32 * 0.75).round() as i32;
                    anyhow::ensure!((tick - expected).abs() <= 2 + (graph.end - graph.start) / 100, "graph drag failed at {tick}, expected near {expected}");
                    let cues = ui.get_preview_timeline().cues;
                    let first = cues.row_data(0).unwrap().tick;
                    let last = cues.row_data(cues.row_count()-1).unwrap().tick;
                    let bounds = ui.invoke_timeline_bounds(first, last, 3, 3);
                    let x = 211. + 660. * (first - bounds.view_start) as f32 / (bounds.view_end - bounds.view_start) as f32;
                    drag(x, 456., x);
                    anyhow::ensure!(ui.get_inspected_tick() == first, "timeline did not return the graphs to the first cue");
                    drag(24., 250., 24.);
                    anyhow::ensure!(!ui.get_graphs_open(), "collapse did not restore the table");
                    drag(876., 250., 876.);
                    anyhow::ensure!(ui.get_graphs_open(), "expand did not reopen the panel");
                    ui.window().dispatch_event(WindowEvent::PointerExited);
                }
                if preview_fixture.is_some() && step == 23 {
                    // The fixture replaces the launch handler. Click an unselected row.
                    use slint::platform::{PointerEventButton, WindowEvent};
                    let position = slint::LogicalPosition::new(39., 363.);
                    let button = PointerEventButton::Left;
                    ui.window().dispatch_event(WindowEvent::PointerMoved {position});
                    ui.window().dispatch_event(WindowEvent::PointerPressed {position,button});
                    ui.window().dispatch_event(WindowEvent::PointerReleased {position,button});
                    anyhow::ensure!(clicked_row.get() == 1, "wrong preview row");
                    ui.window().dispatch_event(WindowEvent::PointerExited);
                }
                if (101..=100 + guide::MAX_STEP).contains(&step) {
                    let focus = ui.global::<GuideFocus>();
                    let (x,y,w,h) = (focus.get_card_left(),focus.get_card_top(),focus.get_card_width(),focus.get_card_height());
                    let (tx,ty,tw,th) = (focus.get_left(),focus.get_top(),focus.get_target_width(),focus.get_target_height());
                    anyhow::ensure!(w > 0. && h > 0. && x >= 0. && y >= 0. && x+w <= pixels.width() as f32 + 1. && y+h <= pixels.height() as f32 + 1., "Guide {} leaves the window: ({x},{y},{w},{h})", step-100);
                    anyhow::ensure!(x+w <= tx || tx+tw <= x || y+h <= ty || ty+th <= y, "Guide {} covers its target: card=({x},{y},{w},{h}), target=({tx},{ty},{tw},{th})", step-100);
                }
                let mut file = File::create(directory.join(format!("{:02}-{}x{}-step{}{}.ppm", frame / 2, width as u32, height as u32, step + 1, if popup { "-help" } else { "" })))?;
                write!(file, "P6\n{} {}\n255\n", pixels.width(), pixels.height())?;
                let bytes: Vec<u8> = pixels.as_bytes().chunks_exact(4).flat_map(|pixel| pixel[..3].iter().copied()).collect();
                file.write_all(&bytes)?;
                Ok(())
            })();
            if let Err(error) = result {
                *capture_failure.borrow_mut() = Some(format!("{error:#}"));
                let _ = slint::quit_event_loop();
            }
        }
        frame += 1;
    });
    ui.run()?;
    if let Some(error) = failure.borrow_mut().take() { anyhow::bail!(error); }
    Ok(())
}

fn main() -> Result<()> {
    #[cfg(debug_assertions)]
    if let Some(directory) = std::env::var_os("TF2_TOOLKIT_UI_SNAPSHOTS") {
        return capture_ui_snapshots(PathBuf::from(directory));
    }
    install_panic_logger();
    if let Some(command) = std::env::args_os().nth(1) {
        if command == "--director" {
            let session = std::env::args_os().nth(2)
                .context("usage: tf2-demo-toolkit --director <director_session.json>")?;
            return tf2_mirv_director::run(PathBuf::from(session));
        }
        if command == "--plan-batch" {
            return output_plan::run(std::env::args_os().skip(2));
        }
        if command == "--plan-keyframes" {
            return keyframe_plan::run(std::env::args_os().skip(2));
        }
        if command == "--review-export" {
            let mut args = std::env::args_os().skip(2);
            let export = PathBuf::from(args.next().context("missing export folder")?);
            let output = PathBuf::from(args.next().context("missing new report path")?);
            anyhow::ensure!(args.next().is_none(), "usage: tf2-demo-toolkit --review-export <folder> <new.json>");
            return analyzer::review_export(&export, &output);
        }
        if command == "--analyze-export" {
            let mut args = std::env::args_os().skip(2);
            let export = PathBuf::from(args.next().context("missing export path")?);
            let high_velocity = match (args.next(), args.next()) {
                (None, None) => false,
                (Some(flag), None) if flag == "--high-velocity" => true,
                _ => anyhow::bail!("usage: tf2-demo-toolkit --analyze-export <folder> [--high-velocity]"),
            };
            analyzer::analyze_export_with_options(&export, None, high_velocity)?;
            return Ok(());
        }
    }

    if let Err(error) = paths::migrate() {
        rfd::MessageDialog::new()
            .set_title("TF2 Demo Toolkit data migration")
            .set_description(format!("Could not migrate existing app data:\n\n{error:#}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        return Err(error);
    }
    let recovered_recording_profile = recover_interrupted_profile()?;
    let ui = AppWindow::new()?;
    candidate_preview::bind_window(&ui);
    slint::set_xdg_app_id("com.dc1818.tf2-demo-toolkit")?;
    let settings = AppSettings::load();
    // Ensure first-run defaults and any normalized legacy values exist on
    // disk immediately. All later Recording Settings changes remain autosaved.
    let _ = settings.save();
    ui.set_export_directory(settings.output_directory.display().to_string().into());
    ui.set_group_parse_exports(settings.group_parse_exports);
    ui.set_show_tooltips(settings.show_tooltips);
    ui.set_item_schema(settings.item_schema.display().to_string().into());
    ui.set_tf2_path(settings.tf2_executable.display().to_string().into());
    ui.set_hlae_path(settings.hlae_executable.display().to_string().into());
    ui.set_ffmpeg_path(settings.ffmpeg_executable.display().to_string().into());
    ui.set_recording_directory(
        settings
            .recording_output_directory
            .display()
            .to_string()
            .into(),
    );
    ui.set_manual_hlae_launch_options(settings.manual_hlae_launch_options.clone().into());
    sync_batch_options(&ui, &settings);
    update_manual_launch_options_validation(&ui);
    ui.set_lead_seconds(settings.lead_seconds.min(60) as i32);
    ui.set_outro_seconds(settings.outro_seconds.min(60) as i32);
    ui.set_capture_fps(settings.capture_fps.to_string().into());
    ui.set_jpg_quality(settings.jpg_quality as i32);
    ui.set_recording_format(settings.recording_format.clone().into());
    ui.set_mp4_compatibility(settings.mp4_compatibility.clone().into());
    ui.set_mp4_video_codec(settings.mp4_video_codec.clone().into());
    ui.set_mp4_pixel_format(settings.mp4_pixel_format.clone().into());
    ui.set_mp4_h264_profile(settings.mp4_h264_profile.clone().into());
    ui.set_mp4_crf(settings.mp4_crf as i32);
    ui.set_mp4_encoder_preset(settings.mp4_encoder_preset.clone().into());
    ui.set_mp4_audio_codec(settings.mp4_audio_codec.clone().into());
    ui.set_mp4_audio_bitrate(settings.mp4_audio_bitrate_kbps.to_string().into());
    ui.set_avi_video_codec(settings.avi_video_codec.clone().into());
    ui.set_avi_pixel_format(settings.avi_pixel_format.clone().into());
    ui.set_dnxhr_profile(settings.dnxhr_profile.clone().into());
    ui.set_performance_profile("Medium".into());
    ui.set_resolution(settings.resolution.clone().into());
    ui.set_dx_level(settings.dx_level.clone().into());
    ui.set_skybox(settings.skybox.clone().into());
    ui.set_hud(settings.hud.clone().into());
    ui.set_viewmodels(settings.viewmodels.clone().into());
    ui.set_viewmodel_fov(settings.viewmodel_fov as i32);
    ui.set_maximum_graphics(settings.maximum_graphics);
    ui.set_motion_blur(settings.motion_blur);
    ui.set_disable_hit_sounds(settings.disable_hit_sounds);
    ui.set_disable_voice_chat(settings.disable_voice_chat);
    ui.set_minimal_hud(settings.minimal_hud);
    ui.set_disable_combat_text(settings.disable_combat_text);
    ui.set_disable_crosshair(settings.disable_crosshair);
    ui.set_disable_crosshair_switching(settings.disable_crosshair_switching);
    ui.set_hud_player_model(settings.hud_player_model);
    ui.set_disable_announcer(settings.disable_announcer_voices);
    ui.set_disable_applause(settings.disable_applause_sounds);
    ui.set_disable_domination(settings.disable_domination_sounds);
    ui.set_mirv_advance_time(settings.mirv_shortcuts.advance_time.clone().into());
    ui.set_mirv_toggle_hud(settings.mirv_shortcuts.toggle_hud.clone().into());
    ui.set_mirv_show_help(settings.mirv_shortcuts.show_help.clone().into());
    ui.set_mirv_back_one_second(settings.mirv_shortcuts.back_one_second.clone().into());
    ui.set_mirv_safe_restart(settings.mirv_shortcuts.safe_restart.clone().into());
    ui.set_mirv_next_kill_tick(settings.mirv_shortcuts.next_kill_tick.clone().into());
    ui.set_mirv_pause_resume(settings.mirv_shortcuts.pause_resume.clone().into());
    ui.set_mirv_enter_camera(settings.mirv_shortcuts.enter_camera.clone().into());
    ui.set_mirv_add_keyframe(settings.mirv_shortcuts.add_keyframe.clone().into());
    ui.set_mirv_play_campath(settings.mirv_shortcuts.play_campath.clone().into());
    ui.set_mirv_draw_campath(settings.mirv_shortcuts.draw_campath.clone().into());
    ui.set_mirv_start_recording(settings.mirv_shortcuts.start_recording.clone().into());
    ui.set_mirv_stop_recording(settings.mirv_shortcuts.stop_recording.clone().into());
    ui.set_mirv_print_keyframes(settings.mirv_shortcuts.print_keyframes.clone().into());
    ui.set_mirv_save_campath(settings.mirv_shortcuts.save_campath.clone().into());
    ui.set_mirv_load_campath(settings.mirv_shortcuts.load_campath.clone().into());
    ui.set_mirv_execute_director_action(
        settings.mirv_shortcuts.execute_director_action.clone().into(),
    );
    ui.set_mirv_overlay_panel_toggle(
        settings.mirv_shortcuts.overlay_panel_toggle.clone().into(),
    );
    ui.set_mirv_overlay_interaction_toggle(
        settings.mirv_shortcuts.overlay_interaction_toggle.clone().into(),
    );
    update_output_description(&ui);
    if recovered_recording_profile {
        ui.set_status_text("Recovered TF2 files from an interrupted recording session".into());
    }

    let state = Arc::new(Mutex::new(State {
        demos: Vec::new(),
        export_root: None,
        recording_reconciliation_revision: 0,
        candidates: Vec::new(),
        recorded: Vec::new(),
        visible: Vec::new(),
        selected: Vec::new(),
        candidate_filters: CandidateUiFilters::default(),
        settings,
        controller: None,
        recording_index: RecordingIndex::empty(),
        last_recording_session: None,
        recording_active: false,
        recovery_active: true,
    }));
    bind_file_callbacks(&ui, &state);
    bind_batch_callbacks(&ui, &state);
    motion::bind(&ui, state.clone());
    bind_candidate_callbacks(&ui, &state);
    bind_settings_callbacks(&ui, &state);
    bind_demo_file_drop(&ui, &state);
    guide_ui::bind(&ui, &state);
    director_guide_ui::bind(&ui);
    start_recording_recovery(&ui, &state);
    let _session_status_monitor = start_session_status_monitor(&ui);
    bind_page_window_size(&ui);
    center_window_on_startup(&ui);
    ui.window().on_close_requested(|| {
        match shutdown_active_recording() {
            Ok(_) => slint::CloseRequestResponse::HideWindow,
            Err(error) => {
                rfd::MessageDialog::new()
                    .set_title("TF2 Settings Could Not Be Restored")
                    .set_description(format!("Toolkit will stay open because it could not verify that your original TF2 settings are back in place. Recovery data was retained.\n\n{error:#}\n\nClose TF2 if it is still running, resolve the error, then close Toolkit again to retry."))
                    .set_level(rfd::MessageLevel::Error)
                    .show();
                slint::CloseRequestResponse::KeepWindowShown
            }
        }
    });
    let ui_result = ui.run();
    _session_status_monitor.store(false, std::sync::atomic::Ordering::Relaxed);
    // Also cover event-loop errors/programmatic exits, not just window closes.
    if let Err(error) = shutdown_active_recording() {
        rfd::MessageDialog::new()
            .set_title("TF2 Recording Restore Warning")
            .set_description(format!("TF2 recording files could not be fully restored. Your backups were retained.\n\n{error}"))
            .set_level(rfd::MessageLevel::Error)
            .show();
        return Err(error);
    }
    ui_result?;
    Ok(())
}

#[cfg(target_os = "windows")]
fn monitor_work_area(origin: (i32, i32), size: (u32, u32)) -> Option<(i32, i32, u32, u32)> {
    #[repr(C)]
    struct Point { x: i32, y: i32 }
    #[repr(C)]
    #[derive(Default)]
    struct Rect { left: i32, top: i32, right: i32, bottom: i32 }
    #[repr(C)]
    struct MonitorInfo { size: u32, bounds: Rect, work: Rect, flags: u32 }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn MonitorFromPoint(point: Point, flags: u32) -> *mut std::ffi::c_void;
        fn GetMonitorInfoW(monitor: *mut std::ffi::c_void, info: *mut MonitorInfo) -> i32;
    }

    let point = Point { x: origin.0 + (size.0 / 2) as i32, y: origin.1 + (size.1 / 2) as i32 };
    let mut info = MonitorInfo {
        size: std::mem::size_of::<MonitorInfo>() as u32,
        bounds: Rect::default(), work: Rect::default(), flags: 0,
    };
    // The point is inside the winit monitor, and info is a writable MONITORINFO.
    if unsafe { GetMonitorInfoW(MonitorFromPoint(point, 0), &mut info) } == 0 {
        return None;
    }
    let r = info.work;
    Some((r.left, r.top, (r.right - r.left) as u32, (r.bottom - r.top) as u32))
}

fn visible_window_origin(previous: i32, start: i32, available: u32, outer: u32) -> i32 {
    previous.clamp(start, start + available.saturating_sub(outer) as i32)
}

fn fit_window_to_page(ui: &AppWindow, initial: bool) {
    let _ = ui.window().with_winit_window(|window| {
        if window.is_maximized() || window.fullscreen().is_some() || ui.get_selected_page() == 4 { return; }
        let Some(monitor) = window.current_monitor()
            .or_else(|| window.available_monitors().next()) else { return };
        let origin = monitor.position();
        let size = monitor.size();
        let work = (origin.x, origin.y, size.width, size.height);
        #[cfg(target_os = "windows")]
        let work = monitor_work_area((origin.x, origin.y), (size.width, size.height)).unwrap_or(work);
        let (left, top, available_width, available_height) = work;
        let scale = window.scale_factor();
        let inner = window.inner_size();
        let outer = window.outer_size();
        let frame_width = outer.width.saturating_sub(inner.width);
        let frame_height = outer.height.saturating_sub(inner.height);
        let screen_width = f64::from(available_width) / scale;
        let screen_height = f64::from(available_height) / scale;
        let comfortable = screen_width >= 1600.0 && screen_height >= 900.0;
        let candidates = ui.get_selected_page() == 1;
        let requested_width: f64 = if candidates { 1480.0 } else if comfortable { 1320.0 } else { 1100.0 };
        let base_height = f64::from(ui.get_preferred_guided_height());
        let requested_height = if candidates { 860.0 } else if comfortable {
            108.0 + (base_height - 108.0) * 1.2
        } else { base_height };
        let width = requested_width.min(f64::from(available_width.saturating_sub(frame_width)) / scale);
        let height = requested_height.min(f64::from(available_height.saturating_sub(frame_height)) / scale);
        // Slint may update its page-specific minimum after requesting the size.
        // Keep the origin within the work area even when the minimum is larger.
        let requested = winit::dpi::LogicalSize::new(width.max(1.0), height.max(1.0)).to_physical::<u32>(scale);
        let previous = window.outer_position().ok();
        let applied = window.request_inner_size(requested).unwrap_or(requested);
        let outer_width = applied.width.saturating_add(frame_width);
        let outer_height = applied.height.saturating_add(frame_height);
        let center_x = left + (available_width.saturating_sub(outer_width) / 2) as i32;
        let center_y = top + (available_height.saturating_sub(outer_height) / 2) as i32;
        let anchor = previous.filter(|_| !initial)
            .unwrap_or(winit::dpi::PhysicalPosition::new(center_x, center_y));
        let position = winit::dpi::PhysicalPosition::new(
            visible_window_origin(anchor.x, left, available_width, outer_width),
            visible_window_origin(anchor.y, top, available_height, outer_height),
        );
        if previous != Some(position) {
            window.set_outer_position(position);
        }
    });
}

fn bind_page_window_size(ui: &AppWindow) {
    let weak = ui.as_weak();
    ui.on_page_layout_changed(move |_| {
        if let Some(ui) = weak.upgrade() { fit_window_to_page(&ui, false); }
    });
}

fn center_window_on_startup(ui: &AppWindow) {
    let weak = ui.as_weak();
    slint::Timer::single_shot(Duration::ZERO, move || {
        if let Some(ui) = weak.upgrade() { fit_window_to_page(&ui, true); }
    });
}

/// Report the exact native and logical client sizes in the header and use the
/// accordion when the narrow client area drops below the last height where the
/// normal settings layout can keep its action buttons visible. Converting with
/// winit's live scale factor makes the result independent of Windows display
/// scaling.
fn update_recording_layout_for_size(
    ui: &AppWindow,
    physical_width: u32,
    physical_height: u32,
    scale: f64,
) {
    let logical_width = (physical_width as f64 / scale).round() as u32;
    let logical_height = (physical_height as f64 / scale).round() as u32;
    // 900x680 is the final normal-layout size; one pixel below it switches to
    // the five-button accordion before Save Settings can be covered.
    let accordion = logical_width <= 940 && logical_height < 680;
    ui.set_minimal_recording_settings(accordion);
    ui.set_frame_debug(format!("WINDOW {} x {}", logical_width, logical_height).into());
}

fn start_recording_recovery(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    // Do not enumerate the Recording Sessions directory or load the recording
    // index on the UI thread. Slint's event loop must start immediately so the
    // window can paint, move, and close even when retained data is damaged.
    let settings = state.lock().settings.clone();
    let idle_status = ui.get_status_text().to_string();
    ui.set_status_text("Checking retained HLAE recording sessions in the background...".into());
    set_background_process(ui, "CHECKING RECORDING RECOVERY", true);
    let weak = ui.as_weak();
    let recovery_state = state.clone();
    thread::spawn(move || {
        let result = panic::catch_unwind(AssertUnwindSafe(|| {
            let report = recover_recording_sessions(&settings);
            let recording_index = RecordingIndex::load();
            let latest_session = latest_recording_session();
            (report, recording_index, latest_session)
        }));
        let (status, recording_index, latest_session) = match result {
            Ok((report, recording_index, latest_session)) => {
                let had_recovery_work = report.scanned_sessions > 0
                    || report.deferred_sessions > 0
                    || report.disabled_sessions > 0
                    || !report.errors.is_empty();
                let status = if had_recovery_work {
                    report.summary()
                } else {
                    idle_status
                };
                (status, recording_index, latest_session)
            }
            Err(payload) => (
                format!(
                    "Recording-session recovery stopped safely: {}",
                    panic_payload_message(payload.as_ref())
                ),
                RecordingIndex::empty(),
                None,
            ),
        };
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            {
                let mut current = recovery_state.lock();
                current.recovery_active = false;
                current.recording_index = recording_index;
                current.last_recording_session = latest_session;
            }
            recompute_recorded_status(&recovery_state);
            let filter = ui.get_filter_text().to_string();
            let score = ui.get_minimum_score();
            refresh_candidates(&ui, &recovery_state, &filter, score);
            ui.set_status_text(status.into());
            set_background_process(&ui, "READY", false);
        });
    });
}

// Process and recovery-file polling stays off the UI thread.
fn start_session_status_monitor(ui: &AppWindow) -> Arc<std::sync::atomic::AtomicBool> {
    let running = Arc::new(std::sync::atomic::AtomicBool::new(true));
    let worker_running = running.clone();
    let weak = ui.as_weak();
    thread::spawn(move || {
        let mut system = sysinfo::System::new();
        while worker_running.load(std::sync::atomic::Ordering::Relaxed) {
            let (config, activity, warning) = recording::session_status(&mut system);
            let weak = weak.clone();
            let running = worker_running.clone();
            if slint::invoke_from_event_loop(move || {
                if let Some(ui) = weak.upgrade() {
                    ui.set_config_status(config.into());
                    ui.set_session_activity(activity.into());
                    ui.set_config_status_warning(warning);
                } else { running.store(false, std::sync::atomic::Ordering::Relaxed); }
            }).is_err() { break; }
            thread::sleep(Duration::from_secs(1));
        }
    });
    running
}

fn set_background_process(ui: &AppWindow, status: &str, active: bool) {
    ui.set_background_process_status(status.into());
    ui.set_background_process_active(active);
    ui.set_recording_ready(!active);
}

fn recording_background_label(message: &str) -> String {
    let lower = message.to_ascii_lowercase();
    if lower.contains("consolidating recorded candidate") {
        message.to_ascii_uppercase()
    } else if lower.contains("consolidating completed") {
        "CONSOLIDATING COMPLETED RECORDINGS".into()
    } else if lower.contains("restoring") {
        "RESTORING TF2 FILES".into()
    } else if lower.contains("archiving") || lower.contains("finaliz") {
        "FINALIZING OUTPUTS".into()
    } else if lower.contains("hlae started") || lower.contains("recording") {
        "HLAE RECORDING ACTIVE".into()
    } else {
        "RECORDING WORK IN PROGRESS".into()
    }
}

fn bind_demo_file_drop(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let weak = ui.as_weak();
    let drop_state = state.clone();
    ui.window().on_winit_window_event(move |window, event| {
        if let Some(ui) = weak.upgrade() {
            match event {
                winit::event::WindowEvent::Resized(size) => {
                    update_recording_layout_for_size(
                        &ui,
                        size.width,
                        size.height,
                        f64::from(window.scale_factor()),
                    );
                }
                winit::event::WindowEvent::ScaleFactorChanged { scale_factor, .. } => {
                    let size = window.size();
                    update_recording_layout_for_size(
                        &ui,
                        size.width,
                        size.height,
                        *scale_factor,
                    );
                }
                _ => {}
            }
        }
        if matches!(event, winit::event::WindowEvent::CloseRequested) && drop_state.lock().recording_active {
            let choice = rfd::MessageDialog::new()
                .set_title("Recording Finalization Is Still Active")
                .set_description("TF2 recording, output finalization, or interrupted-session recovery is still running. Closing now can interrupt muxing or file transfers.\n\nYes: close TF2, restore and verify your original settings, then close Toolkit; unfinished captures remain recoverable\nNo: keep Toolkit open until finalization finishes")
                .set_buttons(rfd::MessageButtons::YesNo)
                .set_level(rfd::MessageLevel::Warning)
                .show();
            return if choice == rfd::MessageDialogResult::Yes {
                EventResult::Propagate
            } else {
                EventResult::PreventDefault
            };
        }
        match event {
            winit::event::WindowEvent::HoveredFile(path) => {
                if path.is_dir() || path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dem")) {
                    if let Some(ui) = weak.upgrade() { ui.set_demo_drop_active(true); }
                } else {
                    if let Some(ui) = weak.upgrade() { ui.set_demo_drop_active(false); }
                }
                return EventResult::PreventDefault;
            }
            winit::event::WindowEvent::HoveredFileCancelled => {
                if let Some(ui) = weak.upgrade() { ui.set_demo_drop_active(false); }
                return EventResult::PreventDefault;
            }
            _ => {}
        }
        let winit::event::WindowEvent::DroppedFile(path) = event else { return EventResult::Propagate };
        if let Some(ui) = weak.upgrade() {
            if ui.get_busy() || ui.get_importing_demos() { return EventResult::PreventDefault; }
        }
        if let Some(ui) = weak.upgrade() { ui.set_demo_drop_active(false); }
        if let Some(ui) = weak.upgrade() {
            if path.is_dir() {
                import_demo_folder(&ui, &drop_state, path.clone(), true);
            } else if path.is_file() && path.extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dem")) {
                let mut files = drop_state.lock().demos.clone();
                files.push(path.clone());
                apply_demo_selection(&ui, &drop_state, files);
            } else {
                ui.set_status_text("Drop TF2 .dem files or a folder containing demos.".into());
            }
        }
        EventResult::PreventDefault
    });
}

fn refresh_item_schema_validation(ui: &AppWindow) {
    let text = ui.get_item_schema().to_string();
    let result = item_schema::validate(Path::new(text.trim()));
    ui.set_item_schema_available(result.is_ok());
    ui.set_item_schema_message(if text.trim().is_empty() {
        "Not found automatically. You can continue without it.".into()
    } else {
        result.err().unwrap_or_else(|| "Valid TF2 item schema selected.".into()).into()
    });
}

fn commit_export_location(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let path = parse_exports::destination(Path::new(ui.get_export_directory().trim()), ui.get_group_parse_exports());
    ui.set_export_directory(path.display().to_string().into());
    let mut current = state.lock();
    current.settings.output_directory = path;
    current.settings.group_parse_exports = ui.get_group_parse_exports();
    if let Err(error) = current.settings.save() {
        ui.set_status_text(format!("Could not save export preferences: {error}").into());
    }
}

fn export_folder_dialog(path: &Path, title: &str) -> rfd::FileDialog {
    let mut dialog = rfd::FileDialog::new().set_title(title);
    if let Some(folder) = parse_exports::existing_picker_folder(path) {
        dialog = dialog.set_directory(folder);
    }
    dialog
}

fn bind_file_callbacks(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let weak = ui.as_weak();
    let options_state = state.clone();
    ui.on_toggle_tooltips(move |enabled| {
        let Some(ui) = weak.upgrade() else { return };
        ui.set_show_tooltips(enabled);
        let mut current = options_state.lock();
        current.settings.show_tooltips = enabled;
        ui.set_options_save_status(match current.settings.save() {
            Ok(()) => "Changes save automatically.".into(),
            Err(error) => format!("Could not save Options: {error}").into(),
        });
    });
    let weak = ui.as_weak();
    let output_state = state.clone();
    ui.on_commit_export_location(move || {
        if let Some(ui) = weak.upgrade() {
            commit_export_location(&ui, &output_state);
            update_batch_preflight(&ui, &output_state);
        }
    });
    let weak = ui.as_weak();
    let output_state = state.clone();
    ui.on_toggle_export_group(move |grouped| {
        if let Some(ui) = weak.upgrade() {
            let mut path = PathBuf::from(ui.get_export_directory().trim());
            if !grouped && parse_exports::is_group_folder(&path) { path.pop(); }
            ui.set_export_directory(path.display().to_string().into());
            ui.set_group_parse_exports(grouped);
            commit_export_location(&ui, &output_state);
            update_batch_preflight(&ui, &output_state);
        }
    });
    let weak = ui.as_weak();
    ui.on_show_export_help(move || {
        if let Some(ui) = weak.upgrade() {
            show_parse_help(&ui, "Previously Parsed Exports", "At your saved location, open Demo Toolkit Exports if enabled. Select a dated folder such as:\n\nDemoToolkit_Parse_20261015_143221\n\nSelect the folder containing frag_candidates.ndjson. For a batch, choose the top-level dated folder to load all demos. Older export names also work.".into());
            ui.set_help_dialog_compact(true);
        }
    });
    refresh_item_schema_validation(ui);
    let weak = ui.as_weak();
    ui.on_validate_item_schema(move || {
        if let Some(ui) = weak.upgrade() {
            refresh_item_schema_validation(&ui);
        }
    });
    let weak = ui.as_weak();
    let estimate_state = state.clone();
    ui.on_refresh_parse_estimate(move || {
        if let Some(ui) = weak.upgrade() {
            if !ui.get_busy() { update_batch_preflight(&ui, &estimate_state); }
        }
    });
    let weak = ui.as_weak();
    ui.on_show_parse_estimate_details(move || {
        if let Some(ui) = weak.upgrade() {
            show_parse_help(&ui, "Time and space estimate", ui.get_batch_estimate().to_string());
        }
    });
    let weak = ui.as_weak();
    let navigation_state = state.clone();
    ui.on_navigate_parse_step(move |step| {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() || ui.get_importing_demos() || !(0..=2).contains(&step) { return; }
        if step > 0 && ui.get_imported_demo_count() == 0 { return; }
        if step == 2 {
            commit_export_location(&ui, &navigation_state);
            update_batch_preflight(&ui, &navigation_state);
            if !ui.get_parse_options_ready() { return; }
        }
        ui.set_parse_started(false);
        ui.set_parse_step(step);
    });
    let weak = ui.as_weak();
    let demos_state = state.clone();
    ui.on_choose_demos(move || {
        let files = demo_file_dialog(&demos_state)
            .add_filter("TF2 demos", &["dem"])
            .pick_files()
            .unwrap_or_default();
        if files.is_empty() {
            return;
        }
        if let Some(ui) = weak.upgrade() {
            if let Some(folder) = files.first().and_then(|file| file.parent()) {
                remember_demo_directory(&demos_state, folder);
            }
            apply_demo_selection(&ui, &demos_state, files);
        }
    });
    let weak = ui.as_weak();
    let folder_state = state.clone();
    ui.on_choose_demo_folder(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() || ui.get_importing_demos() { return; }
        let Some(folder) = demo_file_dialog(&folder_state).pick_folder() else { return };
        import_demo_folder(&ui, &folder_state, folder, false);
    });
    let weak = ui.as_weak();
    let review_state = state.clone();
    ui.on_review_parse_options(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() || ui.get_importing_demos() || ui.get_imported_demo_count() == 0 { return; }
        if ui.get_export_directory().trim().is_empty() {
            ui.set_status_text("Choose an export location before continuing.".into());
            return;
        }
        update_batch_preflight(&ui, &review_state);
        ui.set_parse_step(2);
    });
    let weak = ui.as_weak();
    let output_state = state.clone();
    ui.on_choose_export_directory(move || {
        let Some(ui) = weak.upgrade() else { return };
        let current = PathBuf::from(ui.get_export_directory().to_string());
        let title = if ui.get_group_parse_exports() { "Choose location — Demo Toolkit Exports will be created inside" } else { "Choose location for DemoToolkit_Parse_ folders" };
        if let Some(path) = export_folder_dialog(&current, title).pick_folder() {
            ui.set_export_directory(path.display().to_string().into());
            commit_export_location(&ui, &output_state);
            update_batch_preflight(&ui, &output_state);
        }
    });
    let weak = ui.as_weak();
    ui.on_show_item_schema_help(move || {
        if let Some(ui) = weak.upgrade() {
            show_parse_help(&ui, "How to find the item schema", "1. In Steam, open Team Fortress 2 > Properties.\n2. Choose Installed Files > Browse.\n3. Look for tf/scripts/items/items_game.txt.\n4. Use Choose File to select it.\n\nIf it is not there, continue without it. The schema is optional.".into());
            ui.set_help_dialog_compact(true);
        }
    });
    let weak = ui.as_weak();
    ui.on_choose_item_schema(move || {
        if let Some(path) = rfd::FileDialog::new()
            .add_filter("TF2 item schema", &["txt"])
            .pick_file()
        {
            if let Some(ui) = weak.upgrade() {
                ui.set_item_schema(path.display().to_string().into());
            }
        }
    });
}

fn show_parse_help(ui: &AppWindow, title: &str, body: String) {
    ui.set_help_dialog_compact(false);
    ui.set_help_dialog_title(title.into());
    ui.set_help_dialog_body(body.into());
    ui.set_help_dialog_open(true);
}

fn demo_file_dialog(state: &Arc<Mutex<State>>) -> rfd::FileDialog {
    let remembered = state.lock().settings.last_demo_directory.clone();
    let defaults = if cfg!(target_os = "windows") {
        vec![PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common\Team Fortress 2\tf\demos"),
             PathBuf::from(r"C:\Program Files\Steam\steamapps\common\Team Fortress 2\tf\demos")]
    } else { Vec::new() };
    let mut dialog = rfd::FileDialog::new();
    if let Some(folder) = demo_picker_directory(&remembered, &defaults) {
        dialog = dialog.set_directory(folder);
    }
    dialog
}

fn demo_picker_directory(remembered: &Path, defaults: &[PathBuf]) -> Option<PathBuf> {
    std::iter::once(remembered).chain(defaults.iter().map(PathBuf::as_path))
        .find(|path| !path.as_os_str().is_empty() && path.is_dir()).map(Path::to_path_buf)
}

fn remember_demo_directory(state: &Arc<Mutex<State>>, folder: &Path) {
    if folder.is_dir() {
        let mut current = state.lock();
        current.settings.last_demo_directory = folder.to_path_buf();
        let _ = current.settings.save();
    }
}

fn import_demo_folder(ui: &AppWindow, state: &Arc<Mutex<State>>, folder: PathBuf, append: bool) {
    remember_demo_directory(state, &folder);
    ui.set_importing_demos(true);
    ui.set_status_text("Scanning folder for .dem files...".into());
    let weak = ui.as_weak();
    let state = state.clone();
    thread::spawn(move || {
        let result = collect_demo_folder(&folder);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            ui.set_importing_demos(false);
            match result {
                Ok(mut files) if !files.is_empty() => {
                    if append { files.extend(state.lock().demos.iter().cloned()); }
                    apply_demo_selection(&ui, &state, files);
                }
                Ok(_) => ui.set_status_text("No .dem files found in this folder or its subfolders. Choose another folder.".into()),
                Err(error) => ui.set_status_text(format!("Could not read demo folder: {error:#}").into()),
            }
        });
    });
}

fn collect_demo_folder(folder: &Path) -> Result<Vec<PathBuf>> {
    anyhow::ensure!(folder.is_dir(), "the selected folder is not available");
    let mut demos = Vec::new();
    for entry in walkdir::WalkDir::new(folder).follow_links(false) {
        let entry = entry.with_context(|| format!("could not scan {}", folder.display()))?;
        if entry.file_type().is_file()
            && entry.path().extension().is_some_and(|extension| extension.eq_ignore_ascii_case("dem"))
        {
            demos.push(entry.into_path());
        }
    }
    demos.sort();
    demos.dedup();
    Ok(demos)
}

fn apply_demo_selection(ui: &AppWindow, state: &Arc<Mutex<State>>, mut files: Vec<PathBuf>) {
    files.sort();
    files.dedup();
    let (tf2, schema) = {
        let mut current = state.lock();
        current.demos = files.clone();
        let tf2 = current.settings.tf2_executable.is_file()
            .then(|| current.settings.tf2_executable.clone())
            .or_else(|| discover_tf2_executable(&files));
        if let Some(path) = &tf2 { current.settings.tf2_executable = path.clone(); }
        let schema = item_schema::validate(&current.settings.item_schema).is_ok()
            .then(|| current.settings.item_schema.clone())
            .or_else(|| discover_item_schema(&files, tf2.as_deref()));
        if let Some(path) = &schema { current.settings.item_schema = path.clone(); }
        let _ = current.settings.save();
        (tf2, schema)
    };
    set_imported_demos(ui, &files);
    ui.set_performance_profile("Medium".into());
    ui.set_high_velocity(false);
    if let Some(path) = tf2 { ui.set_tf2_path(path.display().to_string().into()); }
    ui.set_item_schema(schema.map(|path| path.display().to_string()).unwrap_or_default().into());
    update_batch_preflight(ui, state);
    ui.set_status_text("".into());
}

fn set_imported_demos(ui: &AppWindow, demos: &[PathBuf]) {
    ui.set_parse_step(0);
    ui.set_parse_started(false);
    populate_demo_list(ui, demos);
}

fn populate_demo_list(ui: &AppWindow, demos: &[PathBuf]) {
    let names = demos
        .iter()
        .map(|path| {
            path.file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.display().to_string())
                .into()
        })
        .collect::<Vec<SharedString>>();
    ui.set_imported_demo_count(demos.len().min(i32::MAX as usize) as i32);
    ui.set_imported_demos(ModelRc::new(VecModel::from(names)));
}

// Preserve the completed log, export preference and result actions.
fn finish_parse_inputs(ui: &AppWindow) {
    populate_demo_list(ui, &[]);
    ui.set_parse_options_ready(false);
    ui.set_parse_time_left("Complete".into());
    ui.set_busy(false);
}

fn bind_batch_callbacks(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let weak = ui.as_weak();
    let state_for_start = state.clone();
    ui.on_start_batch(move || {
        let Some(ui) = weak.upgrade() else { return };
        if ui.get_busy() || ui.get_importing_demos() { return; }
        if ui.get_export_directory().trim().is_empty() {
            ui.set_status_text("Choose an export location before parsing.".into());
            return;
        }
        commit_export_location(&ui, &state_for_start);
        let demos = state_for_start.lock().demos.clone();
        if demos.is_empty() {
            ui.set_status_text("Choose one or more .dem files".into());
            return;
        }
        let output = PathBuf::from(ui.get_export_directory().to_string());
        let schema_text = ui.get_item_schema().to_string();
        let mut schema = (!schema_text.trim().is_empty()).then(|| PathBuf::from(schema_text.trim())).filter(|path| item_schema::validate(path).is_ok());
        refresh_item_schema_validation(&ui);
        if schema.is_none() {
            let tf2 = PathBuf::from(ui.get_tf2_path().to_string());
            schema = discover_item_schema(&demos, tf2.is_file().then_some(tf2.as_path()));
            if let Some(path) = &schema { ui.set_item_schema(path.display().to_string().into()); }
        }
        let performance_profile = PerformanceProfile::from_setting(&ui.get_performance_profile().to_string());
        let high_velocity = ui.get_high_velocity();
        let preflight = match batch::estimate_batch_preflight(&demos, &output, performance_profile) {
            Ok(estimate) => estimate,
            Err(error) => {
                ui.set_batch_estimate(format!("Pre-flight failed: {error}").into());
                ui.set_status_text(format!("Cannot start: {error}").into());
                return;
            }
        };
        ui.set_batch_estimate(preflight.summary().into());
        if !preflight.has_enough_space() {
            rfd::MessageDialog::new()
                .set_title("Insufficient Export Space")
                .set_description(preflight.summary())
                .set_level(rfd::MessageLevel::Error)
                .show();
            ui.set_status_text("Parsing blocked because the export drive does not have enough free space".into());
            return;
        }
        let confirmation = rfd::MessageDialog::new()
            .set_title("Parse and Analyze Pre-flight")
            .set_description(format!("{}\n\nSave in: {}\nA new DemoToolkit_Parse_<date>_<time> folder will be created.\n\nStart parsing and analysis now?", preflight.summary(), output.display()))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show();
        if confirmation != rfd::MessageDialogResult::Yes {
            ui.set_status_text("Parsing cancelled after pre-flight review".into());
            return;
        }
        let controller = BatchController::new();
        state_for_start.lock().controller = Some(controller.clone());
        ui.set_parse_step(2);
        ui.set_parse_started(true);
        ui.set_busy(true);
        ui.set_has_export(false);
        ui.set_selected_count(0);
        ui.set_preview_timeline(PreviewTimeline::default());
        ui.set_all_visible_selected(false);
        ui.set_selected_page(0);
        ui.set_progress_value(0.0);
        ui.set_parse_phase("Preparing demos".into());
        ui.set_parse_percent("Starting…".into());
        ui.set_parse_time_left("Estimating time remaining...".into());
        ui.set_log_text("".into());
        ui.set_status_text("Preparing Rust resource plan...".into());
        let weak_for_thread = weak.clone();
        let state_for_thread = state_for_start.clone();
        thread::spawn(move || {
            let progress_weak = weak_for_thread.clone();
            let sink: batch::ProgressSink = Arc::new(move |event| {
                let weak = progress_weak.clone();
                let _ = slint::invoke_from_event_loop(move || update_progress(&weak, event));
            });
            let failure_sink = sink.clone();
            let result = panic::catch_unwind(AssertUnwindSafe(|| {
                batch::run_batch(demos, output, schema, performance_profile, high_velocity, controller.clone(), sink)
            }));
            let result = match result {
                Ok(result) => result,
                Err(payload) => {
                    let message = panic_payload_message(payload.as_ref());
                    let log_path = crash_log_path();
                    failure_sink(ProgressEvent::Failed(format!(
                        "Analyzer crashed: {message}. Crash report: {}",
                        log_path.display(),
                    )));
                    Err(anyhow::anyhow!("analyzer crashed: {message}"))
                }
            };
            if let Err(error) = &result {
                if error.to_string() != "cancelled" && !error.to_string().starts_with("analyzer crashed:") {
                    failure_sink(ProgressEvent::Failed(error.to_string()));
                }
            }
            if let Ok(root) = result {
                match load_candidates(&root.join("frag_candidates.ndjson")) {
                    Ok(candidates) => {
                        let selected = vec![false; candidates.len()];
                        let recorded = {
                            let current = state_for_thread.lock();
                            candidates.iter().map(|c| current.recording_index.is_recorded_indexed(c)).collect::<Vec<_>>()
                        };
                        let state = state_for_thread.clone();
                        let weak = weak_for_thread.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                // Serialize the last cancel check and publication with UI input.
                                if controller.is_cancelled() {
                                    update_progress(&weak, ProgressEvent::Cancelled);
                                    return;
                                }
                                {
                                    let mut current = state.lock();
                                    current.export_root = Some(root.clone());
                                    current.recording_reconciliation_revision += 1;
                                    current.selected = selected;
                                    current.recorded = recorded;
                                    current.visible.clear();
                                    current.candidates = candidates;
                                    current.candidate_filters = CandidateUiFilters::default();
                                    current.demos.clear();
                                }
                                finish_parse_inputs(&ui);
                                // CandidateRow contains a nested Slint model for
                                // the styled tag groups, so rows must be created
                                // on the UI thread rather than moved through the
                                // Send-only event-loop closure.
                                refresh_candidates(&ui, &state, "", 0);
                                {
                                    let current = state.lock();
                                    sync_candidate_filter_controls(&ui, &current);
                                }
                                ui.set_has_export(true);
                                ui.set_selected_page(1);
                                guide_ui::results_loaded(&ui, &state);
                                reconcile_recorded_outputs(ui.as_weak(), state.clone(), root);
                            }
                        });
                    }
                    Err(error) => {
                        let weak = weak_for_thread.clone();
                        let _ = slint::invoke_from_event_loop(move || {
                            if let Some(ui) = weak.upgrade() {
                                ui.set_busy(false);
                                ui.set_parse_time_left("Could not load results".into());
                                ui.set_status_text(format!("Analysis completed but candidates could not be loaded: {error}").into());
                            }
                        });
                    }
                }
            }
        });
    });

    let state_for_cancel = state.clone();
    ui.on_cancel_batch(move || {
        if let Some(controller) = &state_for_cancel.lock().controller {
            controller.cancel();
        }
    });

    let weak = ui.as_weak();
    let state_for_load = state.clone();
    ui.on_load_export(move || {
        let Some(ui) = weak.upgrade() else { return };
        let location = PathBuf::from(ui.get_export_directory().to_string());
        let Some(root) = export_folder_dialog(&location, "Select a DemoToolkit_Parse_ folder (older exports also work)").pick_folder() else { return };
        let Some(path) = parse_exports::candidate_file(&root) else {
            show_parse_help(&ui, "Select the dated parse folder", "This folder does not contain frag_candidates.ndjson.\n\nOpen Demo Toolkit Exports, then select a DemoToolkit_Parse_<date>_<time> folder inside it. For older exports, select the folder containing frag_candidates.ndjson.\n\nIf you already selected a parse folder, its analysis may not have completed.".into());
            return;
        };
        if let Some(ui) = weak.upgrade() {
            ui.set_busy(true);
            ui.set_status_text("Loading parsed export: reading candidates…".into());
        }
        let weak_for_thread = weak.clone();
        let state_for_thread = state_for_load.clone();
        thread::spawn(move || {
            let result = load_candidates(&path).map_err(|error| error.to_string());
            if let Ok(candidates) = &result {
                let count = candidates.len();
                let weak = weak_for_thread.clone();
                let _ = slint::invoke_from_event_loop(move || {
                    if let Some(ui) = weak.upgrade() {
                        ui.set_status_text(format!("Loaded {count} candidates: preparing table and recorded status…").into());
                    }
                });
            }
            let result = result.map(|candidates| {
                let index = state_for_thread.lock().recording_index.clone();
                let recorded = candidates.iter().map(|candidate| index.is_recorded_indexed(candidate)).collect::<Vec<_>>();
                let selected = vec![false; candidates.len()];
                let filters = CandidateUiFilters::default();
                (candidates, recorded, selected, filters)
            });
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak_for_thread.upgrade() else { return };
                match result {
                    Ok((candidates, recorded, selected, filters)) => {
                        let count = candidates.len();
                        {
                            let mut state = state_for_thread.lock();
                            state.export_root = Some(root.clone());
                            state.recording_reconciliation_revision += 1;
                            state.selected = selected;
                            state.recorded = recorded;
                            state.visible.clear();
                            state.candidates = candidates;
                            state.candidate_filters = filters;
                        }
                        refresh_candidates(&ui, &state_for_thread, "", 0);
                        {
                            let current = state_for_thread.lock();
                            sync_candidate_filter_controls(&ui, &current);
                        }
                        ui.set_has_export(true);
                        ui.set_selected_page(1);
                        ui.set_busy(false);
                        guide_ui::results_loaded(&ui, &state_for_thread);
                        if reconcile_recorded_outputs(ui.as_weak(), state_for_thread.clone(), root) {
                            ui.set_status_text(format!("Loaded {count} candidates — checking saved recordings in the background").into());
                        } else {
                            ui.set_status_text(format!("Loaded {count} candidates").into());
                        }
                    }
                    Err(error) => {
                        ui.set_busy(false);
                        ui.set_status_text(format!("Could not load parsed export: {error}").into());
                    }
                }
            });
        });
    });

    let weak = ui.as_weak();
    let state_for_open = state.clone();
    ui.on_open_export(move || {
        if let Some(path) = state_for_open.lock().export_root.clone() {
            if let Err(error) = open_path(&path) {
                if let Some(ui) = weak.upgrade() {
                    ui.set_status_text(error.to_string().into());
                }
            }
        }
    });
}

fn bind_candidate_callbacks(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let weak = ui.as_weak();
    let state_for_filter = state.clone();
    ui.on_refresh_filter(move |filter, score| {
        if let Some(ui) = weak.upgrade() {
            refresh_candidates(&ui, &state_for_filter, &filter, score);
        }
    });
    let weak = ui.as_weak();
    let state_for_tags = state.clone();
    ui.on_set_tag_filter(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        state_for_tags.lock().candidate_filters.tag_query = query.to_string();
        refresh_candidates(&ui, &state_for_tags, "", ui.get_minimum_score());
    });
    let weak = ui.as_weak();
    let state_for_classes = state.clone();
    ui.on_toggle_class_filter(move |class| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut state = state_for_classes.lock();
            let class = class.to_string();
            if class.eq_ignore_ascii_case("all") {
                state.candidate_filters.classes.clear();
            } else if !state.candidate_filters.classes.remove(&class) {
                state.candidate_filters.classes.insert(class);
            }
            sync_candidate_filter_controls(&ui, &state);
        }
        refresh_candidates(&ui, &state_for_classes, "", ui.get_minimum_score());
    });
    let weak = ui.as_weak();
    let state_for_maps = state.clone();
    ui.on_toggle_map_filter(move |map| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut state = state_for_maps.lock();
            let map = map.to_string();
            if !state.candidate_filters.maps.remove(&map) {
                state.candidate_filters.maps.insert(map);
            }
            sync_candidate_filter_controls(&ui, &state);
        }
        refresh_candidates(&ui, &state_for_maps, "", ui.get_minimum_score());
    });
    let weak = ui.as_weak();
    let state_for_map_search = state.clone();
    ui.on_search_map_filters(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = state_for_map_search.lock();
        state.candidate_filters.map_search = query.to_string();
        sync_candidate_filter_controls(&ui, &state);
    });
    let weak = ui.as_weak();
    let state_for_servers = state.clone();
    ui.on_toggle_server_type_filter(move |server_type| {
        let Some(ui) = weak.upgrade() else { return };
        {
            let mut state = state_for_servers.lock();
            let server_type = server_type.to_string();
            if !state.candidate_filters.server_types.remove(&server_type) {
                state.candidate_filters.server_types.insert(server_type);
            }
            sync_candidate_filter_controls(&ui, &state);
        }
        refresh_candidates(&ui, &state_for_servers, "", ui.get_minimum_score());
    });
    let weak = ui.as_weak();
    let state_for_server_search = state.clone();
    ui.on_search_server_type_filters(move |query| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = state_for_server_search.lock();
        state.candidate_filters.server_type_search = query.to_string();
        sync_candidate_filter_controls(&ui, &state);
    });
    let weak = ui.as_weak();
    let state_for_recorded = state.clone();
    ui.on_set_recorded_filter(move |value| {
        let Some(ui) = weak.upgrade() else { return };
        state_for_recorded.lock().candidate_filters.recorded = match value.as_str() {
            "Yes" => Some(true),
            "No" => Some(false),
            _ => None,
        };
        refresh_candidates(&ui, &state_for_recorded, "", ui.get_minimum_score());
    });
    let weak = ui.as_weak();
    let state_for_drag = state.clone();
    ui.on_drag_select_candidates(move |start_index, target_index, selecting, additive| {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = state_for_drag.lock();
        if state.visible.is_empty() {
            return;
        }
        let last = state.visible.len().saturating_sub(1) as i32;
        let start = start_index.clamp(0, last);
        let target = target_index.clamp(0, last);
        let first_row = start.min(target) as usize;
        let last_row = start.max(target) as usize;
        if !additive {
            state.selected.fill(false);
        }
        let model = ui.get_candidate_rows();
        for visible_row in 0..state.visible.len() {
            if let Some(candidate_index) = state.visible.get(visible_row).copied() {
                let in_drag_range = (first_row..=last_row).contains(&visible_row);
                if in_drag_range {
                    state.selected[candidate_index] = selecting;
                }
                if let Some(mut row) = model.row_data(visible_row) {
                    let selected = state
                        .selected
                        .get(candidate_index)
                        .copied()
                        .unwrap_or(false);
                    if row.selected != selected {
                        row.selected = selected;
                        model.set_row_data(visible_row, row);
                    }
                }
            }
        }
        ui.set_selected_count(
            state
                .selected
                .iter()
                .filter(|selected| **selected)
                .count()
                .min(i32::MAX as usize) as i32,
        );
        ui.set_all_visible_selected(
            !state.visible.is_empty()
                && state
                    .visible
                    .iter()
                    .all(|index| state.selected.get(*index).copied().unwrap_or(false)),
        );
    });
    let weak = ui.as_weak();
    let selection_state = state.clone();
    ui.on_selection_changed(move || {
        if let Some(ui) = weak.upgrade() {
            update_recording_estimate(&ui, &selection_state);
        }
    });
    let weak = ui.as_weak();
    let state_for_all = state.clone();
    ui.on_select_all_visible(move || {
        let Some(ui) = weak.upgrade() else { return };
        let mut state = state_for_all.lock();
        let visible = state.visible.clone();
        let deselect = !visible.is_empty()
            && visible
                .iter()
                .all(|index| state.selected.get(*index).copied().unwrap_or(false));
        for candidate_index in &visible {
            state.selected[*candidate_index] = !deselect;
        }
        let selected_count = state
            .selected
            .iter()
            .filter(|selected| **selected)
            .count()
            .min(i32::MAX as usize) as i32;
        drop(state);
        let model = ui.get_candidate_rows();
        let mut rows = Vec::with_capacity(model.row_count());
        for row_index in 0..model.row_count() {
            if let Some(mut row) = model.row_data(row_index) {
                row.selected = !deselect;
                rows.push(row);
            }
        }
        ui.set_candidate_rows(ModelRc::new(VecModel::from(rows)));
        ui.set_selected_count(selected_count);
        ui.set_all_visible_selected(!deselect);
        update_recording_estimate(&ui, &state_for_all);
    });
    let weak = ui.as_weak();
    let state_for_preview = state.clone();
    ui.on_preview_row(move |row| {
        let Some(ui) = weak.upgrade() else { return };
        let (candidate, mut settings) = {
            let state = state_for_preview.lock();
            if state.recording_active || state.recovery_active || ui.get_busy() {
                ui.set_status_text("Wait for the current task to finish before previewing".into());
                return;
            }
            let Some(candidate) = candidate_preview::resolve(&state.candidates, &state.visible, row).cloned() else {
                ui.set_status_text("This candidate is no longer visible".into());
                return;
            };
            (candidate, state.settings.clone())
        };

        let entered_path = PathBuf::from(ui.get_tf2_path().to_string());
        if entered_path.is_file() {
            settings.tf2_executable = entered_path;
        }
        if !settings.tf2_executable.is_file() {
            settings.tf2_executable =
                discover_tf2_executable(&[PathBuf::from(&candidate.source_demo)])
                    .unwrap_or_default();
            if settings.tf2_executable.is_file() {
                ui.set_tf2_path(settings.tf2_executable.display().to_string().into());
            }
        }
        if !settings.tf2_executable.is_file() {
            let mut dialog =
                rfd::FileDialog::new().set_title("Select the Team Fortress 2 Executable");
            if cfg!(target_os = "windows") {
                dialog = dialog.add_filter("Team Fortress 2 executable", &["exe"]);
            }
            let Some(path) = dialog.pick_file() else {
                ui.set_status_text("TF2 preview cancelled; no executable was selected".into());
                return;
            };
            settings.tf2_executable = path.clone();
            ui.set_tf2_path(path.display().to_string().into());
            let mut state = state_for_preview.lock();
            state.settings.tf2_executable = path;
            let _ = state.settings.save();
        }

        settings.lead_seconds = ui.get_lead_seconds().clamp(0, 60) as u32;

        let result = preview_candidate(&candidate, &settings);
        ui.set_status_text(
            result
                .map(|tick| format!("TF2 preview launched at demo tick {tick}"))
                .unwrap_or_else(|error| error.to_string())
                .into(),
        );
    });

    let weak = ui.as_weak();
    let state_for_manual_hlae = state.clone();
    ui.on_launch_manual_hlae(move || {
        let Some(ui) = weak.upgrade() else { return };
        let (candidate, mut settings) = {
            let state = state_for_manual_hlae.lock();
            if state.recording_active || state.recovery_active {
                ui.set_status_text("Wait for the active recording or recovery process to finish".into());
                return;
            }
            let selected = selected_candidates(&state)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>();
            if selected.len() != 1 {
                ui.set_status_text("Select exactly one candidate for manual HLAE playback".into());
                return;
            }
            (selected[0].clone(), state.settings.clone())
        };
        sync_settings_from_ui(&ui, &mut settings);
        if !settings.tf2_executable.is_file() {
            settings.tf2_executable =
                discover_tf2_executable(&[PathBuf::from(&candidate.source_demo)])
                    .unwrap_or_default();
        }
        if !settings.hlae_executable.is_file() {
            settings.hlae_executable = discover_named_executable("HLAE.exe").unwrap_or_default();
        }
        if !settings.ffmpeg_executable.is_file() {
            settings.ffmpeg_executable = discover_named_executable(if cfg!(target_os = "windows") {
                "ffmpeg.exe"
            } else {
                "ffmpeg"
            })
            .unwrap_or_default();
        }
        for (kind, title, required) in [
            ("tf2", "Select the Team Fortress 2 Executable", true),
            ("hlae", "Select the HLAE Executable", true),
            (
                "ffmpeg",
                "Select the FFmpeg Executable",
                !settings.recording_format.contains("Image"),
            ),
        ] {
            let current = match kind {
                "tf2" => &settings.tf2_executable,
                "hlae" => &settings.hlae_executable,
                _ => &settings.ffmpeg_executable,
            };
            if !required || current.is_file() {
                continue;
            }
            let Some(path) = rfd::FileDialog::new().set_title(title).pick_file() else {
                ui.set_status_text(format!("Manual HLAE launch cancelled; {title} was not selected").into());
                return;
            };
            match kind {
                "tf2" => {
                    settings.tf2_executable = path.clone();
                    ui.set_tf2_path(path.display().to_string().into());
                }
                "hlae" => {
                    settings.hlae_executable = path.clone();
                    ui.set_hlae_path(path.display().to_string().into());
                }
                _ => {
                    settings.ffmpeg_executable = path.clone();
                    ui.set_ffmpeg_path(path.display().to_string().into());
                }
            }
        }
        {
            let mut state = state_for_manual_hlae.lock();
            state.settings = settings.clone();
            state.recording_active = true;
            let _ = state.settings.save();
        }
        set_background_process(&ui, "PREPARING MANUAL HLAE", true);
        let progress_weak = weak.clone();
        let progress_state = state_for_manual_hlae.clone();
        let progress: RecordingProgressSink = Arc::new(move |event| {
            let weak = progress_weak.clone();
            let state = progress_state.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match event {
                    RecordingProgress::Status(message) => {
                        set_background_process(&ui, "MANUAL HLAE ACTIVE", true);
                        ui.set_status_text(message.into());
                    }
                    RecordingProgress::ManualFinished { output_path, session, problem } => {
                        {
                            let mut current = state.lock();
                            current.recording_active = false;
                            current.last_recording_session = session.clone();
                        }
                        let status = match session {
                            Some(session) => format!("Manual HLAE session ended. Diagnostics: {}", session.display()),
                            None => format!("Manual HLAE closed; TF2 settings restored. Capture folder: {}", output_path.display()),
                        };
                        let status = problem.map(|problem| format!("{problem}. {status}")).unwrap_or(status);
                        ui.set_status_text(status.into());
                        set_background_process(&ui, "READY", false);
                    }
                    RecordingProgress::ClipStarted { .. }
                    | RecordingProgress::ClipCompleted { .. }
                    | RecordingProgress::Finished { .. } => {}
                }
            });
        });
        match launch_manual_hlae_candidate(&candidate, &settings, Some(progress)) {
            Ok(launch) => {
                state_for_manual_hlae.lock().last_recording_session = Some(launch.session.clone());
                ui.set_status_text(
                    format!(
                        "Manual HLAE is loading toward tick {}. Director appears after the demo is ready. Output: {}",
                        launch.target_tick,
                        launch.output_path.display()
                    )
                    .into(),
                );
            }
            Err(error) => {
                state_for_manual_hlae.lock().recording_active = false;
                set_background_process(&ui, "READY", false);
                let message = format!("Manual HLAE could not start:\n\n{error:#}");
                rfd::MessageDialog::new()
                    .set_title("Manual HLAE Launch Failed")
                    .set_description(&message)
                    .set_level(rfd::MessageLevel::Error)
                    .show();
                ui.set_status_text(message.into());
            }
        }
    });

    let weak = ui.as_weak();
    let state_for_record = state.clone();
    let stop_window = ui.as_weak();
    ui.on_stop_after_clip(move || {
        let Some(ui) = stop_window.upgrade() else { return };
        if !ui.get_batch_stoppable() { return; }
        match recording::request_batch_stop() {
            Ok(_) => {
                ui.set_stop_pending(true);
                ui.set_status_text("Stop requested. Waiting for the current clip to finish.".into());
            }
            Err(error) => ui.set_status_text(format!("Stop request failed: {error}").into()),
        }
    });
    ui.on_record_selected(move || {
        let Some(ui) = weak.upgrade() else { return };
        let recording_or_recovery_active = {
            let state = state_for_record.lock();
            state.recording_active || state.recovery_active
        };
        if recording_or_recovery_active {
            ui.set_status_text("Wait for the active recording or output-recovery process to finish before starting another batch".into());
            return;
        }
        let (selection, mut settings) = {
            let mut state = state_for_record.lock();
            let selection = state.recording_index.selection_snapshot(&state.candidates, &state.selected);
            state.recorded = selection.recorded.clone();
            (selection, state.settings.clone())
        };
        let recorded_count = selection.recorded_count();
        let mut selected = selection.candidates(false);
        // The visible REC flags and the prompt must use the same refreshed snapshot.
        refresh_candidates(&ui, &state_for_record, &ui.get_filter_text(), ui.get_minimum_score());
        if let Err(error) = output_plan::options(ui.get_batch_launch_options().as_str()) {
            ui.set_status_text(format!("Invalid batch options: {error}").into());
            ui.set_selected_page(2);
            ui.set_recording_settings_section(0);
            return;
        }
        let mut replace_existing = false;
        sync_settings_from_ui(&ui, &mut settings);
        if !settings.tf2_executable.is_file() {
            let demos = selected.iter().map(|candidate| PathBuf::from(&candidate.source_demo)).collect::<Vec<_>>();
            settings.tf2_executable = discover_tf2_executable(&demos).unwrap_or_default();
        }
        if !settings.hlae_executable.is_file() { settings.hlae_executable = discover_named_executable("HLAE.exe").unwrap_or_default(); }
        if !settings.ffmpeg_executable.is_file() { settings.ffmpeg_executable = discover_named_executable(if cfg!(target_os = "windows") { "ffmpeg.exe" } else { "ffmpeg" }).unwrap_or_default(); }
        for (kind, title, required) in [
            ("tf2", "Select the Team Fortress 2 Executable", true),
            ("hlae", "Select the HLAE Executable", true),
            ("ffmpeg", "Select the FFmpeg Executable", !settings.recording_format.contains("Image")),
        ] {
            let current = match kind { "tf2" => &settings.tf2_executable, "hlae" => &settings.hlae_executable, _ => &settings.ffmpeg_executable };
            if !required || current.is_file() { continue; }
            let Some(path) = rfd::FileDialog::new().set_title(title).pick_file() else {
                ui.set_status_text(format!("Recording cancelled; {title} was not selected").into());
                return;
            };
            match kind {
                "tf2" => { settings.tf2_executable = path.clone(); ui.set_tf2_path(path.display().to_string().into()); }
                "hlae" => { settings.hlae_executable = path.clone(); ui.set_hlae_path(path.display().to_string().into()); }
                _ => { settings.ffmpeg_executable = path.clone(); ui.set_ffmpeg_path(path.display().to_string().into()); }
            }
        }
        if recorded_count > 0 {
            let choice = rfd::MessageDialog::new()
                .set_title("Previously Recorded Candidates")
                .set_description(format!("{recorded_count} selected candidate(s) already have a matching recording.\n\nYes: record them again and replace the old output after each replacement finishes successfully\nNo: skip the previously recorded candidates and record only new selections\nCancel: do not start\n\nThe loaded candidates and their selections remain available after every batch."))
                .set_buttons(rfd::MessageButtons::YesNoCancel)
                .show();
            let (selection_changed, table_changed) = {
                let mut state = state_for_record.lock();
                state.recording_index = RecordingIndex::load();
                let current = state
                    .recording_index
                    .selection_snapshot(&state.candidates, &state.selected);
                let selection_changed = !selection.same_selected_recordings(&current);
                let table_changed = state.recorded != current.recorded;
                state.recorded = current.recorded;
                (selection_changed, table_changed)
            };
            if table_changed {
                refresh_candidates(&ui, &state_for_record, &ui.get_filter_text(), ui.get_minimum_score());
            }
            if selection_changed {
                ui.set_status_text("Recording cancelled".into());
                return;
            }
            match choice {
                rfd::MessageDialogResult::Yes => {
                    replace_existing = true;
                }
                rfd::MessageDialogResult::No => {
                    selected = selection.candidates(true);
                }
                _ => {
                    ui.set_status_text("Recording cancelled".into());
                    return;
                }
            }
        }
        if selected.is_empty() {
            ui.set_status_text("All selected candidates already have matching recordings".into());
            return;
        }
        let recording_preflight = match estimate_recording_space(&selected, &settings) {
            Ok(estimate) => estimate,
            Err(error) => {
                ui.set_recording_estimate(format!("Recording pre-flight failed: {error}").into());
                ui.set_status_text(format!("Recording blocked: {error}").into());
                return;
            }
        };
        ui.set_recording_estimate(recording_preflight.summary().into());
        if !recording_preflight.has_enough_space() {
            rfd::MessageDialog::new()
                .set_title("Insufficient Recording Space")
                .set_description(recording_preflight.summary())
                .set_level(rfd::MessageLevel::Error)
                .show();
            ui.set_status_text("Recording blocked because the output drive does not have enough free space".into());
            return;
        }
        let confirmation = rfd::MessageDialog::new()
            .set_title("HLAE Recording Pre-flight")
            .set_description(format!("{}\n\nStart the offline recording batch now?", recording_preflight.summary()))
            .set_buttons(rfd::MessageButtons::YesNo)
            .show();
        if confirmation != rfd::MessageDialogResult::Yes {
            ui.set_status_text("Recording cancelled after pre-flight review".into());
            return;
        }
        {
            let mut state = state_for_record.lock();
            state.settings = settings.clone();
            state.recording_active = true;
            let _ = state.settings.save();
        }
        set_background_process(&ui, "PREPARING HLAE RECORDING", true);
        let progress_weak = weak.clone();
        let progress_state = state_for_record.clone();
        let progress: RecordingProgressSink = Arc::new(move |event| {
            let weak = progress_weak.clone();
            let state = progress_state.clone();
            let _ = slint::invoke_from_event_loop(move || {
                let Some(ui) = weak.upgrade() else { return };
                match event {
                    RecordingProgress::Status(message) => {
                        let background = recording_background_label(&message);
                        set_background_process(&ui, &background, true);
                        ui.set_status_text(message.into());
                    }
                    RecordingProgress::ClipStarted { candidate_id, current, total } => {
                        let progress = format!("CANDIDATE {current} / {total}: {candidate_id}");
                        set_background_process(&ui, &progress, true);
                        ui.set_status_text(format!("Recording candidate {current} of {total}: {candidate_id}").into());
                    }
                    RecordingProgress::ClipCompleted { candidate_id, output_path } => {
                        set_background_process(&ui, "FINALIZING OUTPUTS", true);
                        state.lock().recording_index = RecordingIndex::load();
                        recompute_recorded_status(&state);
                        let filter = ui.get_filter_text().to_string();
                        let score = ui.get_minimum_score();
                        refresh_candidates(&ui, &state, &filter, score);
                        ui.set_status_text(format!("Recorded {candidate_id}: {}", output_path.display()).into());
                    }
                    RecordingProgress::Finished { completed, failed, session } => {
                        ui.set_batch_stoppable(false);
                        ui.set_stop_pending(false);
                        {
                            let mut current = state.lock();
                            current.recording_active = false;
                            current.recording_index = RecordingIndex::load();
                            current.last_recording_session = session.clone();
                        }
                        recompute_recorded_status(&state);
                        let filter = ui.get_filter_text().to_string();
                        let score = ui.get_minimum_score();
                        refresh_candidates(&ui, &state, &filter, score);
                        let status = match session {
                            Some(session) => format!("Recording finished: {completed} completed, {failed} failed. Logs: {}", session.display()),
                            None => format!("Recording finished: {completed} completed, {failed} failed. Temporary session data was cleaned up."),
                        };
                        ui.set_status_text(status.into());
                        set_background_process(&ui, "READY", false);
                    }
                    RecordingProgress::ManualFinished { output_path, session, problem } => {
                        {
                            let mut current = state.lock();
                            current.recording_active = false;
                            current.last_recording_session = session.clone();
                        }
                        let status = match session {
                            Some(session) => format!("Manual HLAE session ended. Diagnostics: {}", session.display()),
                            None => format!("Manual HLAE session closed and TF2 settings were restored. Capture folder: {}", output_path.display()),
                        };
                        let status = problem.map(|problem| format!("{problem}. {status}")).unwrap_or(status);
                        ui.set_status_text(status.into());
                        set_background_process(&ui, "READY", false);
                    }
                }
            });
        });
        match launch_hlae_batch(&selected, &settings, replace_existing, Some(progress)) {
            Ok(path) => {
                ui.set_batch_stoppable(true);
                state_for_record.lock().last_recording_session = Some(path.clone());
                ui.set_status_text(format!("Offline HLAE recording launched: {}", path.display()).into());
            }
            Err(error) => {
                state_for_record.lock().recording_active = false;
                set_background_process(&ui, "READY", false);
                let message = format!("HLAE recording could not start:\n\n{error:#}");
                rfd::MessageDialog::new()
                    .set_title("HLAE Launch Failed")
                    .set_description(&message)
                    .set_level(rfd::MessageLevel::Error)
                    .show();
                ui.set_status_text(message.into());
            }
        }
    });

    let weak = ui.as_weak();
    let details_state = state.clone();
    ui.on_view_selected_details(move || {
        let Some(ui) = weak.upgrade() else { return };
        let state = details_state.lock();
        let selected = selected_candidates(&state);
        if selected.len() != 1 {
            ui.set_status_text("Select exactly one candidate to view details".into());
            return;
        }
        let details = candidate_detail_text(selected[0]);
        ui.set_candidate_detail_player(details.player.into());
        ui.set_candidate_detail_player_meta(details.player_meta.into());
        ui.set_candidate_detail_has_player(details.has_player);
        ui.set_candidate_detail_map(details.map.into());
        ui.set_candidate_detail_map_meta(details.map_meta.into());
        ui.set_candidate_detail_has_map(details.has_map);
        ui.set_candidate_detail_demo(details.demo.into());
        ui.set_candidate_detail_demo_meta(details.demo_meta.into());
        ui.set_candidate_detail_has_demo(details.has_demo);
        ui.set_candidate_detail_score(details.score.into());
        ui.set_candidate_detail_score_meta(details.score_meta.into());
        ui.set_candidate_detail_summary(details.summary.into());
        ui.set_candidate_detail_has_summary(details.has_summary);
        ui.set_candidate_detail_kills(details.kills.into());
        ui.set_candidate_detail_has_kills(details.has_kills);
        ui.set_candidate_detail_score_breakdown(details.score_breakdown.into());
        ui.set_candidate_detail_has_score_breakdown(details.has_score_breakdown);
        ui.set_candidate_detail_tags(details.tags.into());
        ui.set_candidate_detail_has_tags(details.has_tags);
        ui.set_selected_page(4);
    });

    let weak = ui.as_weak();
    let logs_state = state.clone();
    ui.on_view_recording_logs(move || {
        let Some(ui) = weak.upgrade() else { return };
        let path = {
            let state = logs_state.lock();
            state
                .last_recording_session
                .clone()
                .filter(|path| path.is_dir())
                .or_else(latest_recording_session)
        };
        match path {
            Some(path) => match open_path(&path) {
                Ok(()) => ui.set_status_text(
                    format!("Opened HLAE recording logs: {}", path.display()).into(),
                ),
                Err(error) => ui.set_status_text(error.to_string().into()),
            },
            None => ui.set_status_text("No HLAE recording log session has been created yet".into()),
        }
    });

    let weak = ui.as_weak();
    let estimate_state = state.clone();
    ui.on_update_recording_estimate(move || {
        if let Some(ui) = weak.upgrade() {
            update_output_description(&ui);
            update_recording_estimate(&ui, &estimate_state);
        }
    });
}

fn bind_settings_callbacks(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let weak = ui.as_weak();
    let path_state = state.clone();
    ui.on_choose_setting_path(move |kind| {
        let kind = kind.to_string();
        let path = if kind == "recording-output" {
            rfd::FileDialog::new().pick_folder()
        } else {
            rfd::FileDialog::new().pick_file()
        };
        let Some(path) = path else { return };
        if let Some(ui) = weak.upgrade() {
            let value: SharedString = path.display().to_string().into();
            match kind.as_str() {
                "tf2" => ui.set_tf2_path(value),
                "hlae" => ui.set_hlae_path(value),
                "ffmpeg" => ui.set_ffmpeg_path(value),
                "recording-output" => ui.set_recording_directory(value),
                _ => {}
            }
            update_recording_estimate(&ui, &path_state);
        }
    });
    let weak = ui.as_weak();
    let autosave_state = state.clone();
    ui.on_recording_settings_changed(move || {
        let Some(ui) = weak.upgrade() else { return };
        persist_recording_settings(&ui, &autosave_state, false);
    });
}

fn update_progress(weak: &Weak<AppWindow>, event: ProgressEvent) {
    let Some(ui) = weak.upgrade() else { return };
    match event {
        ProgressEvent::Plan(plan) => {
            ui.set_resource_plan_text(format!(
                "{} performance | {} logical CPUs | parser jobs {} | analyzer threads {} / resident demos {} | live CPU target {:.0}% | available RAM {:.1} GB",
                plan.performance_profile.label(),
                plan.logical_processors,
                plan.parse_worker_ceiling,
                plan.analysis_worker_ceiling,
                plan.analysis_job_ceiling,
                plan.performance_profile.target_cpu_percent(),
                plan.available_memory_bytes as f64 / 1_073_741_824.0,
            ).into());
        }
        ProgressEvent::Log(line) => {
            let mut text = ui.get_log_text().to_string();
            if text.len() > 200_000 {
                let boundary = text.as_bytes()[100_000..].iter().position(|b| *b == b'\n').map_or(text.len(), |offset| offset + 100_001);
                text.drain(..boundary);
            }
            if !text.is_empty() && !text.ends_with('\n') { text.push('\n'); }
            text.push_str(&line);
            ui.set_log_text(text.into());
        }
        ProgressEvent::Phase {
            phase,
            completed,
            total,
            fraction,
            eta_seconds,
            active_workers,
            worker_limit,
        } => {
            let value = ui.get_progress_value().max(fraction.min(0.99));
            ui.set_progress_value(value);
            ui.set_parse_phase(if phase == 1 { "Parsing demos" } else { "Analyzing demos" }.into());
            ui.set_parse_percent(batch::progress::percent(value).into());
            let eta = eta_seconds
                .map(format_duration)
                .unwrap_or_else(|| "estimating…".into());
            ui.set_parse_time_left(if phase == 2 && completed >= total { "Finalizing results...".into() } else { format!("Estimated time left: {eta}").into() });
            ui.set_status_text(format!("Phase {phase} of 2  ·  {completed}/{total} demos finished  ·  {active_workers}/{worker_limit} workers active").into());
        }
        ProgressEvent::Complete {
            export_root,
            candidates,
        } => {
            // Keep inputs locked until the result loader finishes.
            ui.set_progress_value(1.0);
            ui.set_parse_percent("100%".into());
            ui.set_parse_time_left("Loading results...".into());
            ui.set_status_text(
                format!(
                    "Complete: {candidates} candidates — {}",
                    export_root.display()
                )
                .into(),
            );
        }
        ProgressEvent::Failed(error) => {
            ui.set_busy(false);
            ui.set_parse_percent("".into());
            ui.set_parse_time_left("Failed".into());
            ui.set_status_text(format!("Failed: {error}").into());
        }
        ProgressEvent::Cancelled => {
            ui.set_busy(false);
            ui.set_parse_percent("".into());
            ui.set_parse_time_left("Cancelled".into());
            ui.set_status_text("Cancelled; completed exports were retained".into());
        }
    }
}

fn refresh_candidates(
    ui: &AppWindow,
    state: &Arc<Mutex<State>>,
    _filter: &str,
    minimum_score: i32,
) {
    let state_ref = state;
    let mut state = state.lock();
    let (visible, rows) = build_candidate_rows(
        &state.candidates,
        &state.recorded,
        &state.selected,
        &state.candidate_filters,
        minimum_score,
    );
    state.visible = visible;
    ui.set_candidate_summary(
        format!(
            "{} of {} ranked candidates",
            rows.len(),
            state.candidates.len()
        )
        .into(),
    );
    ui.set_candidate_tags_width(candidate_tags_width(&rows));
    ui.set_candidate_rows(ModelRc::new(VecModel::from(rows)));
    ui.set_selected_count(
        state
            .selected
            .iter()
            .filter(|selected| **selected)
            .count()
            .min(i32::MAX as usize) as i32,
    );
    ui.set_all_visible_selected(
        !state.visible.is_empty()
            && state
                .visible
                .iter()
                .all(|index| state.selected.get(*index).copied().unwrap_or(false)),
    );
    drop(state);
    update_recording_estimate(ui, state_ref);
}

fn build_candidate_rows(
    candidates: &[Candidate],
    recorded: &[bool],
    selected: &[bool],
    filters: &CandidateUiFilters,
    minimum_score: i32,
) -> (Vec<usize>, Vec<CandidateRow>) {
    let mut visible = Vec::new();
    let mut rows = Vec::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let is_recorded = recorded.get(index).copied().unwrap_or(false);
        if candidate.overall_score < minimum_score as f64
            || !filters.matches(candidate, is_recorded)
        {
            continue;
        }
        visible.push(index);
        let primary = friendly_tag(&candidate.inferred_primary_tag());
        let tag_width = (primary.chars().count() * 6 + 12) as i32;
        rows.push(CandidateRow {
            rank: (index + 1) as i32,
            score: format!("{:.1}", candidate.overall_score).into(),
            kills: candidate.kill_count().to_string().into(),
            attacker: format!("#{}", candidate.attacker_user_id).into(),
            class_name: candidate.attacker_class.clone().into(),
            team: candidate.attacker_team.to_ascii_uppercase().into(),
            demo: Path::new(&candidate.source_demo)
                .file_name()
                .and_then(|name| name.to_str())
                .unwrap_or(&candidate.source_demo)
                .into(),
            map_name: candidate.map_name.clone().into(),
            mode: candidate_server_type(candidate).into(),
            demo_type: candidate.demo_context.capture_type.to_uppercase().into(),
            recorded: if is_recorded { "Recorded" } else { "" }.into(),
            ticks: candidate
                .point_of_kill_ticks
                .iter()
                .map(ToString::to_string)
                .collect::<Vec<_>>()
                .join(", ")
                .into(),
            tags: primary.into(),
            tag_width,
            selected: selected.get(index).copied().unwrap_or(false),
        });
    }
    (visible, rows)
}

fn selected_candidates(state: &State) -> Vec<&Candidate> {
    state
        .candidates
        .iter()
        .zip(&state.selected)
        .filter_map(|(candidate, selected)| selected.then_some(candidate))
        .collect()
}

fn load_candidates(path: &Path) -> Result<Vec<Candidate>> {
    BufReader::new(File::open(path).with_context(|| format!("missing {}", path.display()))?)
        .lines()
        .filter_map(|line| match line {
            Ok(line) if !line.trim().is_empty() => {
                Some(serde_json::from_str(&line).map_err(anyhow::Error::from))
            }
            Ok(_) => None,
            Err(error) => Some(Err(error.into())),
        })
        .collect()
}

struct RecordingReconciliationContext {
    export_root: PathBuf,
    output_root: PathBuf,
    revision: u64,
}

impl RecordingReconciliationContext {
    fn commit(&self, state: &mut State, discoveries: RecordingReconciliation) -> Option<usize> {
        if state.export_root.as_ref() != Some(&self.export_root)
            || state.settings.recording_output_directory != self.output_root
            || state.recording_reconciliation_revision != self.revision
        {
            return None;
        }
        Some(state.recording_index.commit_reconciliation(discoveries))
    }
}

fn reconcile_recorded_outputs(
    weak: Weak<AppWindow>,
    state: Arc<Mutex<State>>,
    export_root: PathBuf,
) -> bool {
    let (candidates, index, context) = {
        let state = state.lock();
        if state.export_root.as_ref() != Some(&export_root) {
            return false;
        }
        (
            state.candidates.clone(),
            state.recording_index.clone(),
            RecordingReconciliationContext {
                export_root,
                output_root: state.settings.recording_output_directory.clone(),
                revision: state.recording_reconciliation_revision,
            },
        )
    };
    if candidates.is_empty() || !context.output_root.is_dir() {
        return false;
    }
    thread::spawn(move || {
        let discoveries = index.scan_output_root(&candidates, &context.output_root);
        let _ = slint::invoke_from_event_loop(move || {
            let Some(ui) = weak.upgrade() else { return };
            let added = {
                let mut current = state.lock();
                let Some(added) = context.commit(&mut current, discoveries) else {
                    return;
                };
                let index = current.recording_index.clone();
                current.recorded = current
                    .candidates
                    .iter()
                    .map(|candidate| index.is_recorded_indexed(candidate))
                    .collect();
                added
            };
            let filter = ui.get_filter_text().to_string();
            let minimum_score = ui.get_minimum_score();
            refresh_candidates(&ui, &state, &filter, minimum_score);
            if added > 0 {
                ui.set_status_text(
                    format!("Loaded export — found {added} additional saved recording(s)").into(),
                );
            }
        });
    });
    true
}

fn format_duration(seconds: u64) -> String {
    let hours = seconds / 3600;
    let minutes = (seconds % 3600) / 60;
    let seconds = seconds % 60;
    if hours > 0 {
        format!("{hours}h {minutes:02}m")
    } else if minutes > 0 {
        format!("{minutes}m {seconds:02}s")
    } else {
        format!("{seconds}s")
    }
}

fn sync_settings_from_ui(ui: &AppWindow, settings: &mut AppSettings) {
    settings.tf2_executable = PathBuf::from(ui.get_tf2_path().to_string());
    settings.hlae_executable = PathBuf::from(ui.get_hlae_path().to_string());
    settings.ffmpeg_executable = PathBuf::from(ui.get_ffmpeg_path().to_string());
    settings.recording_output_directory = PathBuf::from(ui.get_recording_directory().to_string());
    settings.manual_hlae_launch_options = ui.get_manual_hlae_launch_options().to_string();
    let options = ui.get_batch_launch_options();
    if output_plan::options(options.as_str()).is_ok() {
        settings.batch_launch_options = options.to_string();
    }
    settings.batch_group_victims = ui.get_batch_grouping() == "Unique victims";
    settings.batch_short_names = ui.get_batch_naming() == "Short names + recording ID";
    settings.lead_seconds = ui.get_lead_seconds().clamp(0, 60) as u32;
    settings.outro_seconds = ui.get_outro_seconds().clamp(0, 60) as u32;
    settings.capture_fps = ui.get_capture_fps().parse().unwrap_or(120);
    settings.jpg_quality = ui.get_jpg_quality().clamp(1, 100) as u8;
    settings.recording_format = ui.get_recording_format().to_string();
    settings.mp4_compatibility = ui.get_mp4_compatibility().to_string();
    settings.mp4_video_codec = ui.get_mp4_video_codec().to_string();
    settings.mp4_pixel_format = ui.get_mp4_pixel_format().to_string();
    settings.mp4_h264_profile = ui.get_mp4_h264_profile().to_string();
    settings.mp4_crf = ui.get_mp4_crf().clamp(0, 35) as u8;
    settings.mp4_encoder_preset = ui.get_mp4_encoder_preset().to_string();
    settings.mp4_audio_codec = ui.get_mp4_audio_codec().to_string();
    settings.mp4_audio_bitrate_kbps = ui.get_mp4_audio_bitrate().parse().unwrap_or(192);
    settings.avi_video_codec = ui.get_avi_video_codec().to_string();
    settings.avi_pixel_format = ui.get_avi_pixel_format().to_string();
    settings.dnxhr_profile = ui.get_dnxhr_profile().to_string();
    settings.performance_profile = ui.get_performance_profile().to_string();
    settings.resolution = ui.get_resolution().to_string();
    settings.dx_level = ui.get_dx_level().to_string();
    settings.skybox = ui.get_skybox().to_string();
    settings.hud = ui.get_hud().to_string();
    settings.viewmodels = ui.get_viewmodels().to_string();
    settings.viewmodel_fov = ui.get_viewmodel_fov().clamp(1, 179) as u32;
    settings.maximum_graphics = ui.get_maximum_graphics();
    settings.motion_blur = ui.get_motion_blur();
    settings.disable_hit_sounds = ui.get_disable_hit_sounds();
    settings.disable_voice_chat = ui.get_disable_voice_chat();
    settings.minimal_hud = ui.get_minimal_hud();
    settings.disable_combat_text = ui.get_disable_combat_text();
    settings.disable_crosshair = ui.get_disable_crosshair();
    settings.disable_crosshair_switching = ui.get_disable_crosshair_switching();
    settings.hud_player_model = ui.get_hud_player_model();
    settings.disable_announcer_voices = ui.get_disable_announcer();
    settings.disable_applause_sounds = ui.get_disable_applause();
    settings.disable_domination_sounds = ui.get_disable_domination();
    settings.mirv_shortcuts.advance_time = ui.get_mirv_advance_time().to_string();
    settings.mirv_shortcuts.toggle_hud = ui.get_mirv_toggle_hud().to_string();
    settings.mirv_shortcuts.show_help = ui.get_mirv_show_help().to_string();
    settings.mirv_shortcuts.back_one_second = ui.get_mirv_back_one_second().to_string();
    settings.mirv_shortcuts.safe_restart = ui.get_mirv_safe_restart().to_string();
    settings.mirv_shortcuts.next_kill_tick = ui.get_mirv_next_kill_tick().to_string();
    settings.mirv_shortcuts.pause_resume = ui.get_mirv_pause_resume().to_string();
    settings.mirv_shortcuts.enter_camera = ui.get_mirv_enter_camera().to_string();
    settings.mirv_shortcuts.add_keyframe = ui.get_mirv_add_keyframe().to_string();
    settings.mirv_shortcuts.play_campath = ui.get_mirv_play_campath().to_string();
    settings.mirv_shortcuts.draw_campath = ui.get_mirv_draw_campath().to_string();
    settings.mirv_shortcuts.start_recording = ui.get_mirv_start_recording().to_string();
    settings.mirv_shortcuts.stop_recording = ui.get_mirv_stop_recording().to_string();
    settings.mirv_shortcuts.print_keyframes = ui.get_mirv_print_keyframes().to_string();
    settings.mirv_shortcuts.save_campath = ui.get_mirv_save_campath().to_string();
    settings.mirv_shortcuts.load_campath = ui.get_mirv_load_campath().to_string();
    settings.mirv_shortcuts.execute_director_action =
        ui.get_mirv_execute_director_action().to_string();
    settings.mirv_shortcuts.overlay_panel_toggle =
        ui.get_mirv_overlay_panel_toggle().to_string();
    settings.mirv_shortcuts.overlay_interaction_toggle =
        ui.get_mirv_overlay_interaction_toggle().to_string();
    settings.normalize_encoding_options();
    settings.normalize_recording_options();
}

fn apply_normalized_recording_settings(ui: &AppWindow, settings: &AppSettings) {
    ui.set_recording_settings_syncing(true);
    ui.set_mp4_h264_profile(settings.mp4_h264_profile.clone().into());
    ui.set_mp4_audio_bitrate(settings.mp4_audio_bitrate_kbps.to_string().into());
    ui.set_avi_video_codec(settings.avi_video_codec.clone().into());
    ui.set_avi_pixel_format(settings.avi_pixel_format.clone().into());
    ui.set_dnxhr_profile(settings.dnxhr_profile.clone().into());
    ui.set_dx_level(settings.dx_level.clone().into());
    ui.set_skybox(settings.skybox.clone().into());
    ui.set_hud(settings.hud.clone().into());
    ui.set_viewmodels(settings.viewmodels.clone().into());
    ui.set_manual_hlae_launch_options(settings.manual_hlae_launch_options.clone().into());
    sync_batch_options(ui, settings);
    update_manual_launch_options_validation(ui);
    ui.set_mirv_advance_time(settings.mirv_shortcuts.advance_time.clone().into());
    ui.set_mirv_toggle_hud(settings.mirv_shortcuts.toggle_hud.clone().into());
    ui.set_mirv_show_help(settings.mirv_shortcuts.show_help.clone().into());
    ui.set_mirv_back_one_second(settings.mirv_shortcuts.back_one_second.clone().into());
    ui.set_mirv_safe_restart(settings.mirv_shortcuts.safe_restart.clone().into());
    ui.set_mirv_next_kill_tick(settings.mirv_shortcuts.next_kill_tick.clone().into());
    ui.set_mirv_pause_resume(settings.mirv_shortcuts.pause_resume.clone().into());
    ui.set_mirv_enter_camera(settings.mirv_shortcuts.enter_camera.clone().into());
    ui.set_mirv_add_keyframe(settings.mirv_shortcuts.add_keyframe.clone().into());
    ui.set_mirv_play_campath(settings.mirv_shortcuts.play_campath.clone().into());
    ui.set_mirv_draw_campath(settings.mirv_shortcuts.draw_campath.clone().into());
    ui.set_mirv_start_recording(settings.mirv_shortcuts.start_recording.clone().into());
    ui.set_mirv_stop_recording(settings.mirv_shortcuts.stop_recording.clone().into());
    ui.set_mirv_print_keyframes(settings.mirv_shortcuts.print_keyframes.clone().into());
    ui.set_mirv_save_campath(settings.mirv_shortcuts.save_campath.clone().into());
    ui.set_mirv_load_campath(settings.mirv_shortcuts.load_campath.clone().into());
    ui.set_mirv_execute_director_action(
        settings.mirv_shortcuts.execute_director_action.clone().into(),
    );
    ui.set_mirv_overlay_panel_toggle(
        settings.mirv_shortcuts.overlay_panel_toggle.clone().into(),
    );
    ui.set_mirv_overlay_interaction_toggle(
        settings.mirv_shortcuts.overlay_interaction_toggle.clone().into(),
    );
    ui.set_recording_settings_syncing(false);
}

fn sync_batch_options(ui: &AppWindow, settings: &AppSettings) {
    ui.set_batch_launch_options(settings.batch_launch_options.clone().into());
    ui.set_batch_grouping(if settings.batch_group_victims { "Unique victims" } else { "Primary tag" }.into());
    ui.set_batch_naming(if settings.batch_short_names { "Short names + recording ID" } else { "Current names" }.into());
    ui.set_batch_example(format!("Example    {}", recording::batch_example(settings)).into());
}

fn update_manual_launch_options_validation(ui: &AppWindow) -> bool {
    let value = ui.get_manual_hlae_launch_options().to_string();
    match recording::validate_manual_launch_options(&value) {
        Ok(()) => {
            ui.set_manual_hlae_launch_options_valid(true);
            ui.set_manual_hlae_launch_options_status(
                if value.trim().is_empty() { "OPTIONAL" } else { "VALID" }.into(),
            );
            true
        }
        Err(error) => {
            ui.set_manual_hlae_launch_options_valid(false);
            ui.set_manual_hlae_launch_options_status("INVALID".into());
            ui.set_status_text(format!("Manual Launch Options: {error}").into());
            false
        }
    }
}

fn persist_recording_settings(ui: &AppWindow, state: &Arc<Mutex<State>>, report_manual_save: bool) {
    if let Err(error) = output_plan::options(ui.get_batch_launch_options().as_str()) {
        ui.set_batch_example(format!("Invalid batch options    {error}").into());
        ui.set_recording_save_status("INVALID BATCH OPTIONS".into());
        return;
    }
    if !update_manual_launch_options_validation(ui) {
        ui.set_recording_save_status("OPTIONS INVALID".into());
        return;
    }
    let (save_result, normalized) = {
        let mut state = state.lock();
        state.settings.output_directory = PathBuf::from(ui.get_export_directory().to_string());
        state.settings.group_parse_exports = ui.get_group_parse_exports();
        state.settings.item_schema = PathBuf::from(ui.get_item_schema().to_string());
        let previous_recording_directory = state.settings.recording_output_directory.clone();
        sync_settings_from_ui(ui, &mut state.settings);
        if state.settings.recording_output_directory != previous_recording_directory {
            state.recording_reconciliation_revision += 1;
        }
        (state.settings.save(), state.settings.clone())
    };

    apply_normalized_recording_settings(ui, &normalized);
    let save_generation = if ui.get_recording_save_generation() == i32::MAX {
        1
    } else {
        ui.get_recording_save_generation() + 1
    };
    ui.set_recording_save_generation(save_generation);
    match save_result {
        Ok(()) => {
            ui.set_recording_save_status("SETTINGS SAVED".into());
            let weak = ui.as_weak();
            slint::Timer::single_shot(Duration::from_secs(2), move || {
                if let Some(ui) = weak.upgrade() {
                    if ui.get_recording_save_generation() == save_generation
                        && ui.get_recording_save_status().to_string() == "SETTINGS SAVED"
                    {
                        ui.set_recording_save_status("".into());
                    }
                }
            });
            if report_manual_save {
                ui.set_status_text("Settings saved".into());
            }
        }
        Err(error) => {
            let message = format!("SETTINGS SAVE FAILED: {error}");
            ui.set_recording_save_status(message.clone().into());
            ui.set_status_text(message.into());
        }
    }
    update_output_description(ui);
    update_recording_estimate(ui, state);
}

fn update_batch_preflight(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    ui.set_parse_options_ready(false);
    let demos = state.lock().demos.clone();
    if demos.is_empty() {
        ui.set_batch_estimate("Pre-flight estimate: choose one or more demos.".into());
        ui.set_parse_estimate_overview("Choose demos to calculate time and space estimates.".into());
        return;
    }
    let export = ui.get_export_directory().to_string();
    if export.trim().is_empty() {
        ui.set_parse_estimate_overview("Choose an export location to calculate time and space estimates.".into());
        ui.set_parse_time_left("Choose an export location".into());
        return;
    }
    let output = PathBuf::from(export.trim());
    let profile = PerformanceProfile::from_setting(&ui.get_performance_profile().to_string());
    match batch::estimate_batch_preflight(&demos, &output, profile) {
        Ok(estimate) => {
            ui.set_parse_options_ready(estimate.has_enough_space());
            ui.set_batch_estimate(estimate.summary().into());
            ui.set_parse_estimate_overview(estimate.overview().into());
            ui.set_parse_time_left(format!("Estimated total: {}", format_duration(estimate.estimated_parse_seconds.saturating_add(estimate.estimated_analysis_seconds))).into());
        },
        Err(error) => {
            ui.set_parse_time_left("Time estimate unavailable".into());
            ui.set_parse_estimate_overview(format!("Estimate unavailable: {error}").into());
            ui.set_batch_estimate(format!("Pre-flight estimate unavailable: {error}").into())
        }
    }
}

fn update_output_description(ui: &AppWindow) {
    let format = ui.get_recording_format().to_string();
    let description = if format == "JPG Image Sequence" {
        "JPG Image Sequence → Image Sequences/<candidate>/Frames/frame00000.jpg… plus Audio/ (quality 100 is highest; 90 is default)."
    } else if format == "TGA Image Sequence" {
        "TGA Image Sequence → Image Sequences/<candidate>/Frames/frame00000.tga… plus Audio/."
    } else if format == "AVI - Raw" {
        "AVI → Videos/<candidate>.avi using the selected advanced Raw, FFV1, or HuffYUV codec with PCM audio."
    } else if format == "MOV - DNxHR" {
        "DNxHR → Videos/<candidate>.mov using the selected LB/SQ/HQ/HQX/444 editing profile with PCM audio."
    } else if format == "MP4 - Standard"
        && ui.get_mp4_compatibility().to_string() == "DaVinci Resolve / Universal"
    {
        "MP4 Standard (default) → H.264 High / yuv420p with AAC for DaVinci Resolve and common editors."
    } else {
        "MP4 → Videos/<candidate>.mp4 with verified audio muxing (requires HLAE and FFmpeg)."
    };
    ui.set_recording_output_description(description.into());
}

fn update_recording_estimate(ui: &AppWindow, state: &Arc<Mutex<State>>) {
    let (candidates, mut settings, index) = {
        let state = state.lock();
        let current = if ui.get_selected_count() == 1 {
            state.visible.iter().find(|&&i| state.selected.get(i) == Some(&true))
                .copied()
        } else { None };
        ui.set_preview_timeline(current.and_then(|i| state.candidates.get(i)).map(candidate_preview::timeline).unwrap_or_default());
        (
            selected_candidates(&state)
                .into_iter()
                .cloned()
                .collect::<Vec<_>>(),
            state.settings.clone(),
            current.map_or(-1, |i| i as i32),
        )
    };
    ui.invoke_load_motion(index);
    if candidates.is_empty() {
        ui.set_recording_estimate("Recording pre-flight: select one or more candidates.".into());
        return;
    }
    sync_settings_from_ui(ui, &mut settings);
    match estimate_recording_space(&candidates, &settings) {
        Ok(estimate) => ui.set_recording_estimate(estimate.summary().into()),
        Err(error) => {
            ui.set_recording_estimate(format!("Recording pre-flight unavailable: {error}").into())
        }
    }
}

fn recompute_recorded_status(state: &Arc<Mutex<State>>) {
    let mut state = state.lock();
    let index = state.recording_index.clone();
    state.recorded = state
        .candidates
        .iter()
        .map(|candidate| index.is_recorded_indexed(candidate))
        .collect();
}

fn discover_named_executable(name: &str) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|directory| directory.join(name)));
    }
    if let Ok(executable) = std::env::current_exe() {
        if let Some(directory) = executable.parent() {
            candidates.extend([
                directory.join(name),
                directory.join("HLAE").join(name),
                directory.join("ffmpeg/bin").join(name),
            ]);
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn discover_tf2_executable(demos: &[PathBuf]) -> Option<PathBuf> {
    let mut candidates = Vec::new();
    for demo in demos {
        for root in demo.ancestors() {
            candidates.extend([
                root.join("tf_win64.exe"),
                root.join("tf.exe"),
                root.join("win64/tf_win64.exe"),
                root.join("tf/win64/tf_win64.exe"),
                root.join("tf/tf.exe"),
            ]);
        }
    }
    for variable in [
        "ProgramFiles(x86)",
        "ProgramFiles",
        "STEAM_COMPAT_CLIENT_INSTALL_PATH",
    ] {
        if let Some(root) = std::env::var_os(variable).map(PathBuf::from) {
            for steam in [root.join("Steam"), root] {
                let game = steam.join("steamapps/common/Team Fortress 2");
                candidates.extend([
                    game.join("tf_win64.exe"),
                    game.join("tf/win64/tf_win64.exe"),
                    game.join("tf.exe"),
                    game.join("tf/tf.exe"),
                ]);
            }
        }
    }
    if let Some(home) = dirs::home_dir() {
        for steam in [
            home.join(".steam/steam"),
            home.join(".local/share/Steam"),
            home.join("Library/Application Support/Steam"),
        ] {
            let game = steam.join("steamapps/common/Team Fortress 2");
            candidates.extend([
                game.join("tf_win64.exe"),
                game.join("tf/win64/tf_win64.exe"),
                game.join("tf_linux64"),
                game.join("tf_osx"),
            ]);
        }
    }
    candidates.into_iter().find(|path| path.is_file())
}

fn discover_item_schema(demos: &[PathBuf], tf2: Option<&Path>) -> Option<PathBuf> {
    let mut roots = demos
        .iter()
        .flat_map(|demo| demo.ancestors().map(Path::to_path_buf))
        .collect::<Vec<_>>();
    if let Some(tf2) = tf2 {
        roots.extend(tf2.ancestors().map(Path::to_path_buf));
    }
    roots
        .into_iter()
        .flat_map(|root| {
            [
                root.join("scripts/items/items_game.txt"),
                root.join("tf/scripts/items/items_game.txt"),
            ]
        })
        .find(|path| item_schema::validate(path).is_ok())
}

fn open_path(path: &Path) -> Result<()> {
    #[cfg(target_os = "windows")]
    Command::new("explorer.exe").arg(path).spawn()?;
    #[cfg(target_os = "macos")]
    Command::new("open").arg(path).spawn()?;
    #[cfg(all(unix, not(target_os = "macos")))]
    Command::new("xdg-open").arg(path).spawn()?;
    Ok(())
}

#[cfg(test)]
mod detail_tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn page_growth_keeps_the_window_in_the_monitor_work_area() {
        assert_eq!(visible_window_origin(320, 0, 1040, 890), 150);
        assert_eq!(visible_window_origin(50, 0, 1040, 890), 50);
        assert_eq!(visible_window_origin(-130, -1920, 1920, 1500), -1500);
        assert_eq!(visible_window_origin(-40, 40, 700, 800), 40);
    }

    #[test]
    fn compact_class_summary_preserves_every_selected_name() {
        let mut classes = BTreeSet::new();
        assert_eq!(class_summary(&classes), "All classes");
        classes.insert("Demoman".to_string());
        assert_eq!(class_summary(&classes), "Demoman");
        classes.extend(["Scout","Soldier","Pyro","Heavy","Engineer","Medic","Sniper","Spy"].map(String::from));
        assert_eq!(class_summary(&classes), "Demoman, Engineer, Heavy, Medic, Pyro, Scout, Sniper, Soldier, Spy");
    }

    #[test]
    fn obsolete_reconciliation_context_cannot_write_discovered_recordings() {
        let root = std::env::temp_dir().join(format!(
            "obsolete-recording-context-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let export = root.join("export");
        let media = root.join("media");
        let videos = media.join("Videos/Other");
        fs::create_dir_all(&videos).unwrap();
        fs::write(videos.join("001_fixture_t100-200.mp4"), b"clip fixture").unwrap();
        let demo = root.join("demo.dem");
        fs::write(&demo, b"demo fixture").unwrap();
        let candidate = Candidate {
            source_demo: demo.to_string_lossy().into_owned(),
            candidate_id: "fixture".into(),
            clip_start_tick: 100,
            clip_end_tick: 200,
            ..Candidate::default()
        };
        let index_path = root.join("index.ndjson");
        let mut state = State {
            demos: Vec::new(),
            export_root: Some(export.clone()),
            recording_reconciliation_revision: 1,
            candidates: vec![candidate],
            recorded: vec![false],
            visible: vec![0],
            selected: vec![false],
            candidate_filters: CandidateUiFilters::default(),
            settings: AppSettings {
                recording_output_directory: media.clone(),
                ..AppSettings::default()
            },
            controller: None,
            recording_index: RecordingIndex::load_from_path(&index_path, 100_000, 100),
            last_recording_session: None,
            recording_active: false,
            recovery_active: false,
        };
        let context = RecordingReconciliationContext {
            export_root: export.clone(),
            output_root: media.clone(),
            revision: 1,
        };
        let changes = state.recording_index.scan_output_root(&state.candidates, &media);
        state.export_root = Some(root.join("another export"));
        assert_eq!(context.commit(&mut state, changes), None);
        state.export_root = Some(export);

        let changes = state.recording_index.scan_output_root(&state.candidates, &media);
        state.settings.recording_output_directory = root.join("another media folder");
        assert_eq!(context.commit(&mut state, changes), None);
        state.settings.recording_output_directory = media.clone();

        let changes = state.recording_index.scan_output_root(&state.candidates, &media);
        state.recording_reconciliation_revision += 1;
        assert_eq!(context.commit(&mut state, changes), None);
        assert!(!index_path.exists());

        let changes = state.recording_index.scan_output_root(&state.candidates, &media);
        let context = RecordingReconciliationContext {
            revision: state.recording_reconciliation_revision,
            ..context
        };
        assert_eq!(context.commit(&mut state, changes), Some(1));
        assert!(index_path.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn demo_picker_prefers_remembered_directory_then_existing_default() {
        let root = std::env::temp_dir().join(format!("demo-picker-{}", std::process::id()));
        let saved = root.join("saved");
        let default = root.join("default");
        fs::create_dir_all(&saved).unwrap();
        fs::create_dir_all(&default).unwrap();
        assert_eq!(demo_picker_directory(&saved, &[default.clone()]), Some(saved.clone()));
        assert_eq!(demo_picker_directory(&root.join("missing"), &[default.clone()]), Some(default.clone()));
        assert_eq!(demo_picker_directory(Path::new(""), &[default]), Some(root.join("default")));
        assert_eq!(demo_picker_directory(&root.join("missing"), &[]), None);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn demo_folder_scan_handles_nested_files_case_and_empty_folders() {
        let folder = std::env::temp_dir().join(format!("toolkit-demo-scan-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
        fs::create_dir_all(folder.join("nested/empty")).unwrap();
        fs::write(folder.join("first.dem"), []).unwrap();
        fs::write(folder.join("nested/second.DEM"), []).unwrap();
        fs::write(folder.join("nested/ignore.txt"), []).unwrap();
        let files = collect_demo_folder(&folder).unwrap();
        assert_eq!(files, vec![folder.join("first.dem"), folder.join("nested/second.DEM")]);
        assert!(collect_demo_folder(&folder.join("nested/empty")).unwrap().is_empty());
        assert!(collect_demo_folder(&folder.join("missing")).is_err());
        fs::remove_dir_all(folder).unwrap();
    }

    #[test]
    fn comma_tag_filters_require_every_phrase_and_preserve_other_filters() {
        let candidate = Candidate {
            tags: vec!["confirmed_airshot".into(), "medic-pick".into()],
            map_name: "cp_process".into(),
            ..Candidate::default()
        };
        let mut filters = CandidateUiFilters {
            tag_query: " AIRSHOT, Medic   Pick, ,".into(),
            ..CandidateUiFilters::default()
        };
        assert!(filters.matches(&candidate, false));
        filters.tag_query = "airshot, backstab".into();
        assert!(!filters.matches(&candidate, false));
        filters.tag_query = "airshot, medic pick".into();
        filters.maps.insert("cp_badlands".into());
        assert!(!filters.matches(&candidate, false));
        filters.maps.clear();
        filters.recorded = Some(true);
        assert!(!filters.matches(&candidate, false));
        assert!(filters.matches(&candidate, true));
    }

    #[test]
    fn tag_search_handles_empty_queries_and_legacy_keywords() {
        let tags = vec!["confirmed_airshot".into(), "medic_pick".into()];
        for query in ["", "  ", ", ,", "AIRSHOT medic", "confirmed-airshot, medic_pick"] {
            assert!(matches_tag_query(&tags, query), "{query:?}");
        }
        // A comma-delimited phrase cannot straddle separate tags.
        assert!(!matches_tag_query(&tags, "airshot medic, pick"));
        assert!(!matches_tag_query(&[], "airshot,"));
        assert!(matches_tag_query(&[], ", ,"));
    }

    #[test]
    fn kill_details_name_the_source_demo_victims_and_tick_tag_groups() {
        let candidate = Candidate {
            source_demo: "C:/TF2/demos/example_match.dem".into(),
            map_name: "koth_product_final".into(),
            attacker_user_id: 42,
            attacker_class: "demoman".into(),
            attacker_team: "blu".into(),
            tags: vec!["confirmed_airshot".into(), "multi_kill".into()],
            tick_tags: vec![crate::models::TickTagGroup {
                demo_tick: 4_200,
                server_ticks: vec![8_400],
                tags: vec!["confirmed_airshot".into()],
            }],
            sequence_tags: vec!["multi_kill".into()],
            kills: vec![json!({
                "demo_tick": 4200,
                "victim_user_id": 9,
                "victim_name": "Victim",
                "victim_class": "soldier",
                "weapon": "grenadelauncher"
            })],
            metrics: json!({"kills":1}),
            ..Candidate::default()
        };

        let details = candidate_detail_text(&candidate);
        assert!(details.has_demo);
        assert_eq!(details.demo, "example_match.dem");
        assert!(details.has_kills);
        assert!(details.kills.contains("Victim (Soldier)"));
        assert!(details.tags.contains("Tick 4200"));
        assert!(details.tags.contains("Airshot"));
        assert!(!details.tags.to_lowercase().contains("confirmed airshot"));
        assert!(details.tags.contains("Whole candidate"));
    }

    #[test]
    fn non_kill_details_do_not_render_empty_kill_or_player_sections() {
        let candidate = Candidate {
            source_demo: "C:/TF2/demos/marker.dem".into(),
            bookmark_comment: "watch this setup".into(),
            ..Candidate::default()
        };
        let details = candidate_detail_text(&candidate);
        assert!(details.has_demo);
        assert!(!details.has_player);
        assert!(!details.has_kills);
        assert!(!details.has_score_breakdown);
        assert!(!details.has_tags);
        assert!(details.summary.contains("watch this setup"));
    }
}
