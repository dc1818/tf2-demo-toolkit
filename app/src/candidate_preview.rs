use super::*;

pub(super) fn resolve<'a>(
    candidates: &'a [Candidate],
    visible: &[usize],
    row: i32,
) -> Option<&'a Candidate> {
    candidates.get(*visible.get(usize::try_from(row).ok()?)?)
}

fn cue(candidate: &Candidate, tick: i64) -> PreviewCue {
    // Only match the demo clock. The server clock may have a different origin.
    let kills: Vec<_> = candidate.kills.iter()
        .filter(|k| k["demo_tick"].as_i64() == Some(tick)).collect();
    let mut victims = Vec::new();
    let mut weapons = Vec::new();
    for kill in &kills {
        let victim = nonempty_json_string(&kill["victim_class"])
            .or_else(|| nonempty_json_string(&kill["state_evidence"]["victim"]["class"]))
            .map(humanize_identifier)
            .or_else(|| nonempty_json_string(&kill["victim_name"]).map(str::to_owned))
            .unwrap_or_else(|| "Unknown".into());
        victims.push(victim);
        let weapon = humanize_weapon(kill["weapon"].as_str().unwrap_or_default());
        if !weapons.contains(&weapon) {
            weapons.push(weapon);
        }
    }
    let mut labels = Vec::new();
    for tag in candidate.tick_tags.iter().filter(|g| g.demo_tick == tick).flat_map(|g| &g.tags) {
        let mut label = friendly_tag(tag);
        if let Some(first) = label.get_mut(..1) { first.make_ascii_uppercase(); }
        if !label.is_empty() && !labels.contains(&label) { labels.push(label); }
    }
    let bookmark = candidate.bookmark_tick == Some(tick);
    let player = kills.iter()
        .map(|k| &k["state_evidence"]["attacker"])
        .find(|p| {
            p["user_id"].as_i64() == Some(candidate.attacker_user_id)
                && candidate.attacker_user_id > 0
                && p["in_pvs"].as_bool() != Some(false)
        });
    let speed = player
        .and_then(|p| p["velocity"].as_array())
        .and_then(|v| {
            let [x, y, z] = v.as_slice() else { return None };
            Some(x.as_f64()?.hypot(y.as_f64()?).hypot(z.as_f64()?))
        })
        .filter(|v| v.is_finite());
    PreviewCue {
        tick: tick as i32,
        frag: !kills.is_empty(),
        victim_label: if kills.is_empty() { "Event" } else if kills.len() > 1 { "Victims" } else { "Victim" }.into(),
        victim: if kills.is_empty() {
            if bookmark { "Bookmark".into() } else { labels.first().cloned().unwrap_or_else(|| "Marked cue".into()) }
        } else { victims.join(" · ") }.into(),
        weapon_label: if kills.is_empty() { if bookmark { "Comment" } else { "Player class" } }
            else if weapons.len() > 1 { "Weapons" } else { "Weapon" }.into(),
        weapon: if kills.is_empty() {
            if bookmark { candidate.bookmark_comment.clone() } else { humanize_identifier(&candidate.attacker_class) }
        } else { weapons.join(" · ") }.into(),
        tags: labels.join(" · ").into(),
        speed: speed
            .map(|v| format!("{v:.0} units/s"))
            .unwrap_or_default()
            .into(),
        hp: player
            .and_then(|p| p["health"].as_u64())
            .map(|hp| format!("{hp} HP"))
            .unwrap_or_default()
            .into(),
    }
}

pub(super) fn bind_window(ui: &AppWindow) {
    ui.on_timeline_bounds(|first, last, lead, tail| {
        let (start, end) = recording::padded_window(
            first as i64,
            last as i64,
            lead.clamp(0, 60) as u32,
            tail.clamp(0, 60) as u32,
        );
        bounds(first, last, start as i32, end as i32)
    });
}

// Show the actual padding, including clamped starts and the minimum capture window.
fn padding_label(ticks: i32) -> String {
    let seconds = (ticks as f64 * 0.015).round() as i32;
    if (seconds as f64 / 0.015).round() as i32 == ticks {
        if seconds == 1 { "1 second".into() } else { format!("{seconds} seconds") }
    } else if ticks == 1 { "1 tick".into() } else { format!("{ticks} ticks") }
}

// Keep some context outside the recording so changes to padding move the red marks.
pub(super) fn bounds(first: i32, last: i32, start: i32, end: i32) -> ClipBounds {
    ClipBounds {
        start,
        end,
        duration: format!("{:.2} seconds", (end - start) as f64 * 0.015).into(),
        before: padding_label(first - start).into(),
        after: padding_label(end - last).into(),
        view_start: start
            .saturating_sub(67)
            .min(first.saturating_sub(533))
            .max(0),
        view_end: end.saturating_add(67).max(last.saturating_add(333)),
    }
}

fn tag_row(label: String, tick: Option<i64>, tags: &[&str], primary: &str) -> PanelTagRow {
    // Keep the original order. The primary tag can be in the middle of a later frag.
    let mut row = PanelTagRow {
        label: label.into(),
        tick: tick.map(|n| n.to_string()).unwrap_or_default().into(),
        ..Default::default()
    };
    let mut before = String::new();
    let mut after = String::new();
    for (index, &tag) in tags.iter().enumerate() {
        let text = if row.primary.is_empty() { &mut before } else { &mut after };
        if index > 0 {
            text.push_str("  ·  ");
        }
        let mut name = friendly_tag(tag);
        if let Some(first) = name.get_mut(..1) {
            first.make_ascii_uppercase();
        }
        if tag == primary && row.primary.is_empty() {
            row.primary = name.into();
        } else {
            text.push_str(&name);
        }
    }
    row.before = before.into();
    row.after = after.into();
    row
}

fn panel_tags(c: &Candidate, primary: &str) -> Vec<PanelTagRow> {
    let mut rows = Vec::new();
    let mut shown = BTreeSet::new();
    let kind = if c.kills.is_empty() { "Cue" } else { "Frag" };
    for (index, group) in c.tick_tags.iter().enumerate() {
        let tags: Vec<_> = group.tags.iter().map(String::as_str)
            .filter(|tag| !tag.trim().is_empty()).collect();
        if tags.is_empty() { continue; }
        shown.extend(tags.iter().copied());
        rows.push(tag_row(format!("{kind} {}", index + 1), Some(group.demo_tick), &tags, primary));
    }
    // Old exports can have ungrouped tags. Keep them at candidate level without
    // inventing a tick, in the same order as the export.
    let candidate_tags: Vec<_> = c.sequence_tags.iter().chain(&c.tags).map(String::as_str)
        .filter(|tag| !tag.trim().is_empty() && shown.insert(*tag)).collect();
    if !candidate_tags.is_empty() {
        rows.push(tag_row("Candidate".into(), None, &candidate_tags, primary));
    }
    rows
}

pub(super) fn timeline(c: &Candidate) -> PreviewTimeline {
    let mut ticks = c.point_of_kill_ticks.clone();
    ticks.retain(|t| (0..=i32::MAX as i64 - 4000).contains(t));
    // Keep recording order. Consecutive frags in the same frame share a marker.
    ticks.dedup();
    let name = Path::new(&c.source_demo)
        .file_name()
        .unwrap_or_default()
        .to_string_lossy();
    let title = [c.attacker_class.as_str(), c.attacker_team.as_str()]
        .into_iter()
        .filter(|s| !s.is_empty())
        .collect::<Vec<_>>()
        .join(" / ");
    let primary = c.inferred_primary_tag();
    PreviewTimeline {
        selection_key: format!("{}\n{}\n{:?}", c.source_demo, c.candidate_id, ticks).into(),
        headline: friendly_tag(&primary).to_uppercase().into(),
        score: format!("{:.0}", c.overall_score).into(),
        detail: format!("{} · {} · User {}", c.map_name, title, c.attacker_user_id).into(),
        tags: ModelRc::new(VecModel::from(panel_tags(c, &primary))),
        min_gap: ticks.windows(2)
            .map(|w| (w[1] - w[0]).abs() as i32)
            .min()
            .unwrap_or(i32::MAX),
        title: title.to_uppercase().into(),
        demo: if c.attacker_user_id > 0 {
            format!("{name}   •   User {}", c.attacker_user_id)
        } else {
            name.to_string()
        }
        .into(),
        cues: ModelRc::new(VecModel::from(
            ticks.into_iter().map(|t| cue(c, t)).collect::<Vec<_>>(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn table_has_one_tag_and_panel_has_all_groups_and_ungrouped_tags() {
        let c = Candidate {
            kills: vec![json!({"demo_tick":91})],
            tags: ["confirmed_airshot", "medic_pick", "multi_kill", "bookmark"].map(String::from).to_vec(),
            tick_tags: vec![crate::models::TickTagGroup {
                demo_tick: 91,
                server_ticks: vec![99],
                tags: vec!["confirmed_airshot".into(), "medic_pick".into()],
            }],
            sequence_tags: vec!["multi_kill".into()],
            ..Default::default()
        };
        let (_, rows) = build_candidate_rows(std::slice::from_ref(&c), &[], &[], &CandidateUiFilters::default(), 0);
        assert_eq!(rows[0].tags.as_str(), "Airshot");
        let groups = timeline(&c).tags;
        assert_eq!(groups.row_count(), 2);
        let frag = groups.row_data(0).unwrap();
        assert_eq!(frag.label.as_str(), "Frag 1");
        assert_eq!(frag.tick.as_str(), "91");
        assert_eq!(frag.primary.as_str(), "Airshot");
        assert_eq!(frag.after.as_str(), "  ·  Medic pick");
        let whole = groups.row_data(1).unwrap();
        assert_eq!(whole.label.as_str(), "Candidate");
        assert_eq!(whole.before.as_str(), "Multi-kill  ·  Bookmark");
        assert!(whole.tick.is_empty());
    }

    #[test]
    fn repeated_primary_is_highlighted_in_place_and_legacy_tags_stay_unscoped() {
        let row = tag_row("Frag 2".into(), Some(38015), &["medic_pick", "pipe", "projectile_kill"], "pipe");
        assert_eq!(row.before.as_str(), "Medic pick  ·  ");
        assert_eq!(row.primary.as_str(), "Pipe");
        assert_eq!(row.after.as_str(), "  ·  Projectile kill");
        let c = Candidate { tags: vec!["pipe".into(), "pipe".into()], ..Default::default() };
        let rows = panel_tags(&c, "pipe");
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].label.as_str(), "Candidate");
        assert_eq!(rows[0].primary.as_str(), "Pipe");
        assert!(rows[0].after.is_empty());
    }

    #[test]
    fn filtered_rows_do_not_use_selection_or_unfiltered_rank() {
        let cs = [10, 20, 30].map(|id| Candidate {
            attacker_user_id: id,
            ..Default::default()
        });
        assert_eq!(resolve(&cs, &[2, 0], 0).unwrap().attacker_user_id, 30);
        assert_eq!(resolve(&cs, &[2, 0], 1).unwrap().attacker_user_id, 10);
        assert!(resolve(&cs, &[2, 0], -1).is_none());
        assert!(resolve(&cs, &[2, 0], 2).is_none());
        assert!(resolve(&cs, &[5], 0).is_none());
    }

    #[test]
    fn tick_details_only_use_matched_kills_and_tick_tags() {
        let c = Candidate {
            kills: vec![
                json!({"demo_tick":21,"victim_class":"sniper","weapon":"iron_bomber"}),
                json!({"demo_tick":21,"victim_class":"medic","weapon":"iron_bomber"}),
                json!({"demo_tick":22,"server_tick":21,"victim_class":"scout","weapon":"other"}),
            ],
            tick_tags: vec![crate::models::TickTagGroup {
                demo_tick:21, server_ticks:vec![501], tags:vec!["medic_pick".into(),"pipe".into()],
            }],
            sequence_tags: vec!["multi_kill".into()],
            bookmark_tick: Some(24),
            bookmark_comment: "Review here".into(),
            ..Default::default()
        };
        let item = cue(&c, 21);
        assert_eq!(item.victim.as_str(), "Sniper · Medic");
        assert_eq!(item.weapon.as_str(), "Iron Bomber");
        assert_eq!(item.tags.as_str(), "Medic pick · Pipe");
        assert!(cue(&c, 22).tags.is_empty());
        let bookmark = cue(&c, 24);
        assert!(!bookmark.frag);
        assert_eq!(bookmark.weapon.as_str(), "Review here");
        assert_eq!(bookmark.victim.as_str(), "Bookmark");
    }

    #[test]
    fn details_show_actual_capture_limits() {
        let span = bounds(37954, 38015, 37621, 38215);
        assert_eq!(span.before.as_str(), "5 seconds");
        assert_eq!(span.after.as_str(), "3 seconds");
        assert_eq!(span.duration.as_str(), "8.91 seconds");
        assert_eq!(bounds(12, 18, 0, 18).before.as_str(), "12 ticks");
        assert_eq!(bounds(21, 21, 19, 23).after.as_str(), "2 ticks");
    }

    #[test]
    fn navigation_preserves_the_final_cue_in_recording_order() {
        let c = Candidate {
            point_of_kill_ticks: vec![3210, 3375, 3375, 3307],
            ..Default::default()
        };
        let cues = timeline(&c).cues;
        assert_eq!(cues.row_data(cues.row_count() - 1).unwrap().tick, 3307);
    }

    #[test]
    fn timeline_uses_distinct_demo_ticks_and_matching_player_only() {
        let c = Candidate {
            attacker_user_id: 17,
            point_of_kill_ticks: vec![100, 100, 110, 130],
            kills: vec![
                json!({"demo_tick":100,"state_evidence":{"attacker":{"user_id":17,"velocity":[3,4,0],"health":51}}}),
                json!({"demo_tick":110,"state_evidence":{"attacker":{"user_id":7,"velocity":[1,1,1],"health":99}}}),
            ],
            ..Default::default()
        };
        let info = timeline(&c);
        assert_eq!(info.min_gap, 10);
        let points = info.cues;
        assert_eq!(points.row_count(), 3);
        assert_eq!(points.row_data(0).unwrap().speed, "5 units/s");
        assert_eq!(points.row_data(0).unwrap().hp, "51 HP");
        assert!(points.row_data(1).unwrap().hp.is_empty());
        assert!(points.row_data(2).unwrap().speed.is_empty());
        assert_eq!(timeline(&Candidate::default()).cues.row_count(), 0);
    }
}
