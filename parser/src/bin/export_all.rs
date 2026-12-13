#[path = "export_all/sticky_evidence.rs"]
mod sticky_evidence;

use bitbuffer::BitRead;
use main_error::MainError;
use serde::Serialize;
use serde_json::json;
use std::collections::{BTreeMap, BTreeSet};
use std::env;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::PathBuf;
use tf_demo_parser::demo::header::Header;
use tf_demo_parser::demo::message::Message;
use tf_demo_parser::demo::packet::Packet;
use tf_demo_parser::demo::data::game_state::{GameState, Player, PlayerClassData, PlayerCondition, Projectile};
use tf_demo_parser::demo::parser::gamestateanalyser::GameStateAnalyser;
use tf_demo_parser::demo::parser::handler::BorrowMessageHandler;
use tf_demo_parser::demo::parser::{DemoHandler, RawPacketStream};
use tf_demo_parser::demo::sendprop::{SendPropIdentifier, SendPropValue};
use tf_demo_parser::Demo;

#[derive(Debug, Clone, Serialize, PartialEq)]
struct PlayerStateSample {
    entity_id: u32,
    user_id: Option<u16>,
    name: Option<String>,
    steam_id: Option<String>,
    team: String,
    class: String,
    position: [f32; 3],
    velocity: [f32; 3],
    flags: Option<u32>,
    on_ground: Option<bool>,
    scoped: bool,
    shield_charging: bool,
    blast_jumping: bool,
    kritz_boosted: bool,
    invulnerable: Option<bool>,
    invulnerability_wearing_off: Option<bool>,
    uber_bullet_resist: Option<bool>,
    uber_blast_resist: Option<bool>,
    uber_fire_resist: Option<bool>,
    health: u16,
    max_health: u16,
    life_state: String,
    in_pvs: bool,
    weapon_handles: [i64; 3],
    medic_charge: Option<u8>,
    medigun: Option<String>,
    damage_blocked_total: Option<u32>,
    medigun_target: Option<MedigunTargetSample>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct MedigunTargetSample {
    entity_id: Option<u32>,
}

impl PlayerStateSample {
    fn from_player(player: &Player) -> Self {
        let (medic_charge, medigun) = match &player.class_data {
            PlayerClassData::Medic { charge, medigun, .. } => {
                (Some(*charge), Some(format!("{medigun:?}").to_ascii_lowercase()))
            }
            _ => (None, None),
        };
        Self {
            entity_id: u32::from(player.entity),
            user_id: player.info.as_ref().map(|info| u16::from(info.user_id)),
            name: player.info.as_ref().map(|info| info.name.clone()),
            steam_id: player.info.as_ref().map(|info| info.steam_id.clone()).filter(|value| !value.is_empty()),
            team: player.team.to_string(),
            class: player.class.to_string(),
            position: player.position.into(),
            velocity: player.velocity.into(),
            flags: player.flags_known.then_some(player.flags),
            on_ground: player.flags_known.then_some(player.flags & 1 != 0),
            scoped: player.has_condition(PlayerCondition::Zoomed),
            shield_charging: player.has_condition(PlayerCondition::ShieldCharge),
            blast_jumping: player.has_condition(PlayerCondition::BlastJumping),
            kritz_boosted: player.has_condition(PlayerCondition::CritBoosted),
            invulnerable: player.observed_protection_condition(PlayerCondition::Invulnerable),
            invulnerability_wearing_off: player.observed_protection_condition(PlayerCondition::InvulnerableWearingOff),
            uber_bullet_resist: player.observed_protection_condition(PlayerCondition::MedigunUberBulletResist),
            uber_blast_resist: player.observed_protection_condition(PlayerCondition::MedigunUberBlastResist),
            uber_fire_resist: player.observed_protection_condition(PlayerCondition::MedigunUberFireResist),
            health: player.health,
            max_health: player.max_health,
            life_state: format!("{:?}", player.state).to_ascii_lowercase(),
            in_pvs: player.in_pvs,
            weapon_handles: [
                player.weapons[0].0,
                player.weapons[1].0,
                player.weapons[2].0,
            ],
            medic_charge,
            medigun,
            damage_blocked_total: player.observed_damage_blocked_total(),
            medigun_target: player.observed_medigun_target().map(|target| MedigunTargetSample {
                entity_id: target.map(u32::from),
            }),
        }
    }
}

#[derive(Debug, Clone, Serialize, PartialEq)]
struct ProjectileStateSample {
    entity_id: u32,
    team: String,
    projectile_type: String,
    position: [f32; 3],
    initial_velocity: [f32; 3],
    launcher_handle: i64,
    critical: bool,
}

#[derive(Debug, Clone, Serialize)]
struct DemoBookmark {
    tick: u32,
    server_tick: Option<u32>,
    comment: String,
    command: String,
    source: String,
}

impl ProjectileStateSample {
    fn from_projectile(projectile: &Projectile) -> Self {
        Self {
            entity_id: u32::from(projectile.id),
            team: projectile.team.to_string(),
            projectile_type: format!("{:?}", projectile.ty).to_ascii_lowercase(),
            position: projectile.position.into(),
            initial_velocity: projectile.initial_speed.into(),
            launcher_handle: projectile.launcher.0,
            critical: projectile.critical,
        }
    }
}

#[derive(Default)]
struct StateDeltaWriter {
    players: BTreeMap<u32, PlayerStateSample>,
    projectiles: BTreeMap<u32, ProjectileStateSample>,
    sample_count: u64,
    line: Vec<u8>,
    offset: u64,
    // Compact seek table for candidate graphs. Each entry is (demo tick, byte offset).
    offsets: Vec<u8>,
}

impl StateDeltaWriter {
    fn write(
        &mut self,
        state: &GameState,
        demo_tick: u32,
        server_tick: Option<u32>,
        packet_sequence: u64,
        out: &mut BufWriter<File>,
    ) -> Result<(), MainError> {
        let players: BTreeMap<u32, PlayerStateSample> = state
            .players
            .iter()
            .map(|player| {
                let sample = PlayerStateSample::from_player(player);
                (sample.entity_id, sample)
            })
            .collect();
        let projectiles: BTreeMap<u32, ProjectileStateSample> = state
            .projectiles
            .iter()
            .map(|(_, projectile)| {
                let sample = ProjectileStateSample::from_projectile(projectile);
                (sample.entity_id, sample)
            })
            .collect();
        let changed_players: Vec<&PlayerStateSample> = players
            .iter()
            .filter_map(|(id, sample)| (self.players.get(id) != Some(sample)).then_some(sample))
            .collect();
        let changed_projectiles: Vec<&ProjectileStateSample> = projectiles
            .iter()
            .filter_map(|(id, sample)| (self.projectiles.get(id) != Some(sample)).then_some(sample))
            .collect();
        let removed_players: Vec<u32> = self
            .players
            .keys()
            .filter(|id| !players.contains_key(id))
            .copied()
            .collect();
        let removed_projectiles: Vec<u32> = self
            .projectiles
            .keys()
            .filter(|id| !projectiles.contains_key(id))
            .copied()
            .collect();

        if changed_players.is_empty()
            && changed_projectiles.is_empty()
            && removed_players.is_empty()
            && removed_projectiles.is_empty()
        {
            return Ok(());
        }

        self.line.clear();
        serde_json::to_writer(
            &mut self.line,
            &json!({
                "demo_tick": demo_tick,
                "server_tick": server_tick,
                "tick_namespace": if server_tick.is_some() { "server" } else { "demo" },
                "packet_sequence": packet_sequence,
                "players": changed_players,
                "removed_players": removed_players,
                "projectiles": changed_projectiles,
                "removed_projectiles": removed_projectiles,
            }),
        )?;
        self.line.push(b'\n');
        out.write_all(&self.line)?;
        if packet_sequence > 0 {
            self.offsets.extend_from_slice(&demo_tick.to_le_bytes());
            self.offsets.extend_from_slice(&self.offset.to_le_bytes());
        }
        self.offset += self.line.len() as u64;
        self.players = players;
        self.projectiles = projectiles;
        self.sample_count += 1;
        Ok(())
    }
}

fn write_game_events(
    packet: &Packet<'_>,
    packet_sequence: u64,
    server_tick: Option<u32>,
    optional_temp_entities: bool,
    out: &mut BufWriter<File>,
) -> Result<(), MainError> {
    let messages = match packet {
        Packet::Signon(message_packet) | Packet::Message(message_packet) => &message_packet.messages,
        _ => return Ok(()),
    };

    // The opt-in adds temporary entities to raw packets without changing the
    // event indexes used by a standard export.
    let original_messages = messages.iter().filter(|message| {
        !optional_temp_entities || !matches!(message, Message::TempEntities(_))
    });
    for (event_index_in_packet, message) in original_messages.enumerate() {
        if let Message::GameEvent(game_event) = message {
            serde_json::to_writer(
                &mut *out,
                &json!({
                    "tick": packet.tick(),
                    "demo_tick": packet.tick(),
                    "server_tick": server_tick,
                    "tick_namespace": if server_tick.is_some() { "server" } else { "demo" },
                    "packet_sequence": packet_sequence,
                    "event_index_in_packet": event_index_in_packet,
                    "event_type": game_event.event_type.as_str(),
                    "event": &game_event.event,
                }),
            )?;
            out.write_all(b"\n")?;
        }
    }
    Ok(())
}

fn write_rocket_explosions(packet: &Packet<'_>, state: &tf_demo_parser::ParserState, sequence: u64, out: &mut BufWriter<File>) -> Result<(), MainError> {
    let messages = match packet {
        Packet::Signon(p) | Packet::Message(p) => &p.messages,
        _ => return Ok(()),
    };
    let explosions = messages.iter().filter_map(|message| match message {
        Message::TempEntities(temp) => Some(&temp.events),
        _ => None,
    });
    if explosions.clone().any(Vec::is_empty) {
        return Ok(());
    }
    // Read only unambiguous packets. Multiple records can share delta state
    // or belong to different rockets from the same tick.
    let mut contacts = explosions.flatten().filter(|event| {
        state.server_classes.get(usize::from(event.class_id))
            .is_some_and(|class| class.id == event.class_id && class.data_table.as_str() == "DT_TETFExplosion")
    });
    let Some(contact) = contacts.next() else { return Ok(()) };
    if contacts.next().is_some() || contact.fire_delay != 0.0 {
        return Ok(());
    }
    let prop = |name| {
        let id = SendPropIdentifier::new("DT_TETFExplosion", name);
        contact.props.iter().find(|prop| prop.identifier == id).map(|prop| &prop.value)
    };
    let integer = |name| match prop(name) {
        Some(SendPropValue::Integer(value)) => Some(*value),
        _ => None,
    };
    let coordinate = |name| match prop(name) {
        Some(SendPropValue::Float(value)) if value.is_finite() => Some(*value),
        _ => None,
    };
    let (Some(x), Some(y), Some(z), Some(weapon_id), Some(weapon_def_index)) = (
        coordinate("m_vecOrigin[0]"), coordinate("m_vecOrigin[1]"), coordinate("m_vecOrigin[2]"),
        integer("m_iWeaponID"), integer("m_nDefID"),
    ) else { return Ok(()) };
    let contact_entity = match prop("entindex") {
        None => 0, // The first explosion record uses a zero delta baseline.
        Some(SendPropValue::Integer(value)) => *value,
        _ => return Ok(()),
    };
    serde_json::to_writer(&mut *out, &json!({
        "packet_sequence": sequence,
        "weapon_id": weapon_id,
        "weapon_def_index": weapon_def_index,
        "contact_entity": contact_entity,
        "position": [x, y, z],
    }))?;
    out.write_all(b"\n")?;
    Ok(())
}

fn packet_server_tick(packet: &Packet<'_>) -> Option<u32> {
    let messages = match packet {
        Packet::Signon(message_packet) | Packet::Message(message_packet) => &message_packet.messages,
        _ => return None,
    };
    messages.iter().rev().find_map(|message| match message {
        Message::NetTick(net_tick) => Some(u32::from(net_tick.tick)),
        _ => None,
    })
}

fn capture_metadata(header: &Header, usercmd_packet_count: u64, server_info_stv: Option<bool>) -> serde_json::Value {
    let nick = header.nick.trim();
    let normalized_nick = nick.to_ascii_lowercase();
    if server_info_stv == Some(true) {
        json!({
            "classification": "stv",
            "confidence": "high",
            "evidence": ["The decoded server-info message identifies this client as SourceTV."],
            "header_nick": nick,
            "usercmd_packet_count": usercmd_packet_count,
            "server_info_stv": true,
        })
    } else if normalized_nick.contains("sourcetv") || normalized_nick.contains("source tv") {
        json!({
            "classification": "stv",
            "confidence": "high",
            "evidence": ["Demo header nickname identifies a SourceTV recorder."],
            "header_nick": nick,
            "usercmd_packet_count": usercmd_packet_count,
            "server_info_stv": server_info_stv,
        })
    } else if usercmd_packet_count > 0 {
        json!({
            "classification": "pov",
            "confidence": "medium",
            "evidence": ["Demo contains dem_usercmd packets, which record a client player's input."],
            "header_nick": nick,
            "usercmd_packet_count": usercmd_packet_count,
            "server_info_stv": server_info_stv,
        })
    } else {
        json!({
            "classification": "unknown",
            "confidence": "low",
            "evidence": ["Header is not explicitly SourceTV and no dem_usercmd packets were found."],
            "header_nick": nick,
            "usercmd_packet_count": usercmd_packet_count,
            "server_info_stv": server_info_stv,
        })
    }
}

fn packet_server_info_stv(packet: &Packet<'_>) -> Option<bool> {
    let messages = match packet {
        Packet::Signon(message_packet) | Packet::Message(message_packet) => &message_packet.messages,
        _ => return None,
    };
    messages.iter().find_map(|message| match message {
        Message::ServerInfo(server_info) => Some(server_info.stv),
        _ => None,
    })
}

fn bookmark_from_command(
    command: &str,
    demo_tick: u32,
    server_tick: Option<u32>,
    source: &str,
) -> Option<DemoBookmark> {
    let trimmed = command.trim().trim_matches('\0').trim();
    let lower = trimmed.to_ascii_lowercase();
    let prefixes = ["ds_mark", "demo_mark", "demomark", "demo_bookmark"];
    let mut comment = prefixes.iter().find_map(|prefix| {
        (lower == *prefix || lower.starts_with(&format!("{prefix} ")))
            .then(|| trimmed[prefix.len()..].trim())
    });
    if comment.is_none() {
        for marker in ["#demobookmark", "#demo_bookmark", "demo bookmark:"] {
            if let Some(index) = lower.find(marker) {
                comment = Some(trimmed[index + marker.len()..].trim_start_matches([' ', ':', '=']).trim());
                break;
            }
        }
    }
    let comment = comment?
        .trim_matches('"')
        .trim_matches('\'')
        .trim()
        .to_owned();
    Some(DemoBookmark {
        tick: demo_tick,
        server_tick,
        comment,
        command: trimmed.to_owned(),
        source: source.to_owned(),
    })
}

fn packet_bookmarks(packet: &Packet<'_>, server_tick: Option<u32>) -> Vec<DemoBookmark> {
    let demo_tick = u32::from(packet.tick());
    let mut result = Vec::new();
    if let Packet::ConsoleCmd(console) = packet {
        if let Some(bookmark) = bookmark_from_command(&console.command, demo_tick, server_tick, "console_command") {
            result.push(bookmark);
        }
    }
    let messages = match packet {
        Packet::Signon(message_packet) | Packet::Message(message_packet) => Some(&message_packet.messages),
        _ => None,
    };
    if let Some(messages) = messages {
        for message in messages {
            if let Message::StringCmd(string_command) = message {
                if let Some(bookmark) = bookmark_from_command(&string_command.command, demo_tick, server_tick, "string_command") {
                    result.push(bookmark);
                }
            }
        }
    }
    result
}

fn packet_mode_signals(packet: &Packet<'_>) -> Vec<String> {
    let mut signals = Vec::new();
    if let Packet::ConsoleCmd(console) = packet { consider_mode_signal(&mut signals, "console", &console.command); }
    let messages = match packet {
        Packet::Signon(message_packet) | Packet::Message(message_packet) => Some(&message_packet.messages),
        _ => None,
    };
    if let Some(messages) = messages {
        for message in messages {
            match message {
                Message::StringCmd(command) => consider_mode_signal(&mut signals, "stringcmd", &command.command),
                Message::SetConVar(values) => for value in &values.vars {
                    let combined = format!("{}={}", value.key, value.value);
                    consider_mode_signal(&mut signals, "cvar", &combined);
                },
                Message::ServerInfo(info) => {
                    signals.push(format!("server_name:{}", info.server_name));
                    signals.push(format!("server_max_players:{}", info.max_player_count));
                }
                _ => {}
            }
        }
    }
    signals
}

fn consider_mode_signal(signals: &mut Vec<String>, source: &str, command: &str) {
    let lower = command.to_ascii_lowercase();
    if ["rgl", "mp_tournament", "tf_tournament", "whitelist", "highlander", "etf2l", "ugc", "ozfortress", "readyup"]
        .iter().any(|token| lower.contains(token)) {
        signals.push(format!("{source}:{command}"));
    }
}

fn usage(program: &str) {
    eprintln!(
        "Usage:\n  {program} <input.dem> <output_directory> [--high-velocity] [--sticky-evidence]\n\n\
         Example:\n  {program} \"C:\\Demos\\match.dem\" \"C:\\Demos\\match_export\""
    );
}

fn main() -> Result<(), MainError> {
    let mut args = env::args();
    let program = args.next().unwrap_or_else(|| "export_all".to_string());

    let Some(input_arg) = args.next() else {
        usage(&program);
        std::process::exit(2);
    };
    let Some(output_arg) = args.next() else {
        usage(&program);
        std::process::exit(2);
    };
    let mut high_velocity = false;
    let mut sticky_evidence = false;
    for option in args {
        match option.as_str() {
            "--high-velocity" if !high_velocity => high_velocity = true,
            "--sticky-evidence" if !sticky_evidence => sticky_evidence = true,
            _ => {
                usage(&program);
                std::process::exit(2);
            }
        }
    }

    let input_path = PathBuf::from(input_arg);
    let output_dir = PathBuf::from(output_arg);

    if !input_path.is_file() {
        return Err(std::io::Error::new(
            std::io::ErrorKind::NotFound,
            format!("Demo file not found: {}", input_path.display()),
        )
        .into());
    }

    fs::create_dir_all(&output_dir)?;

    let bytes = fs::read(&input_path)?;
    let demo = Demo::new(&bytes);
    let mut stream = demo.get_stream();

    // The header is outside the normal packet stream.
    let header = Header::read(&mut stream)?;

    let header_file = File::create(output_dir.join("header.json"))?;
    serde_json::to_writer_pretty(BufWriter::new(header_file), &header)?;

    // DemoHandler::default() configures the parser to decode all supported
    // message types while maintaining send-table, baseline, string-table,
    // event-definition, and entity-class state for subsequent packets.
    // POV demos may omit player_connect events. Keep the decoded userinfo
    // roster so header.nick can still be resolved to a user ID.
    let mut handler = DemoHandler::with_analyser(GameStateAnalyser::new());
    handler.handle_header(&header);
    handler.state_handler.optional_temp_entities = high_velocity || sticky_evidence;

    let mut packet_stream = RawPacketStream::new(stream);
    let mut packets_out = BufWriter::with_capacity(256 * 1024, File::create(output_dir.join("packets.ndjson"))?);
    let mut index_out = BufWriter::with_capacity(256 * 1024, File::create(output_dir.join("packet_index.ndjson"))?);
    let mut events_out = BufWriter::new(File::create(output_dir.join("events.ndjson"))?);
    let mut states_out = BufWriter::with_capacity(256 * 1024, File::create(output_dir.join("state_samples.ndjson"))?);
    let mut explosions_out = BufWriter::new(File::create(output_dir.join("rocket_explosions.ndjson"))?);
    let evidence_partial = output_dir.join("sticky_evidence.ndjson.partial");
    let mut evidence = if sticky_evidence {
        Some((
            sticky_evidence::StickyEvidence::default(),
            BufWriter::new(File::create(&evidence_partial)?),
        ))
    } else {
        None
    };
    // The GUI drains this pipe throughout the run. Standalone exports keep
    // their usual console output. A closed pipe also stops an orphaned worker.
    let report_progress = env::var_os("TF2_TOOLKIT_PROGRESS").is_some();
    let interval = std::time::Duration::from_millis(if report_progress { 250 } else { 2000 });
    let started = std::time::Instant::now();
    let mut last_report = started;
    let mut state_delta_writer = StateDeltaWriter::default();
    let mut packet_count: u64 = 0;
    let mut usercmd_packet_count: u64 = 0;
    let mut server_info_stv: Option<bool> = None;
    let mut bookmarks = Vec::<DemoBookmark>::new();
    let mut mode_signals = BTreeSet::<String>::new();

    loop {
        // RawPacketStream positions are bit positions in the original demo stream.
        let start_bit = packet_stream.pos();

        let Some(packet) = packet_stream.next(&handler.state_handler)? else {
            break;
        };
        write_rocket_explosions(&packet, &handler.state_handler, packet_count, &mut explosions_out)?;

        let end_bit = packet_stream.pos();
        if packet_count % 64 == 0 && (packet_count == 0 || last_report.elapsed() >= interval) {
            if report_progress {
                let mut pipe = std::io::stdout().lock();
                writeln!(pipe, "demo_bytes {}", end_bit / 8)?;
                pipe.flush()?;
            } else if packet_count == 0 {
                eprintln!("Parsing {}", input_path.display());
            } else {
                let fraction = (end_bit as f64 / (8.0 * bytes.len() as f64)).clamp(0.000001, 0.999);
                let left = started.elapsed().as_secs_f64() * (1.0 - fraction) / fraction;
                eprintln!("Parsing {:.1}% · {packet_count} packets · about {:.0}s left", fraction * 100.0, left.ceil());
            }
            last_report = std::time::Instant::now();
        }
        let tick = packet.tick();
        let packet_server_tick = packet_server_tick(&packet).or_else(|| {
            let current = u32::from(handler.server_tick);
            if current == 0 { None } else { Some(current) }
        });
        let packet_type = packet.packet_type().as_lowercase_str();
        // The handler ignores UserCmd. Keep the raw packet and its index but
        // skip rebuilding and comparing every player for unchanged POV input.
        let user_command = matches!(&packet, Packet::UserCmd(_));
        if user_command {
            usercmd_packet_count += 1;
        }
        if let Some(stv) = packet_server_info_stv(&packet) {
            server_info_stv = Some(server_info_stv.unwrap_or(false) || stv);
        }
        bookmarks.extend(packet_bookmarks(&packet, packet_server_tick));
        mode_signals.extend(packet_mode_signals(&packet));

        // Write the complete decoded packet as one independent JSON line.
        // This streams to disk and does not keep the full match in memory.
        serde_json::to_writer(&mut packets_out, &packet)?;
        packets_out.write_all(b"\n")?;

        // Write a small seek/index record separately.
        serde_json::to_writer(
            &mut index_out,
            &json!({
                "sequence": packet_count,
                "tick": tick,
                "packet_type": packet_type,
                "start_bit": start_bit,
                "end_bit": end_bit,
                "encoded_bit_length": end_bit.saturating_sub(start_bit)
            }),
        )?;
        index_out.write_all(b"\n")?;

        // A compact event stream avoids repeated scans through deeply nested raw
        // packets during highlight analysis. packets.ndjson stays authoritative
        // for later position, projectile, and airshot reconstruction.
        write_game_events(&packet, packet_count, packet_server_tick, high_velocity || sticky_evidence, &mut events_out)?;

        // Apply this packet to parser state so later delta-compressed packets,
        // baselines, event definitions, and string-table updates decode correctly.
        if let Some((evidence, output)) = &mut evidence {
            evidence.start_packet();
            let mut result = Ok(());
            let position = sticky_evidence::PacketPosition {
                packet_sequence: packet_count,
                demo_tick: u32::from(tick),
                server_tick: packet_server_tick,
            };
            handler.handle_packet_with_observer(packet, |index, message, parser, analyser| {
                if result.is_ok() {
                    result = evidence.observe(position, index, message, parser, analyser.borrow_output(parser), output);
                }
            })?;
            result?;
        } else {
            handler.handle_packet(packet)?;
        }
        if !user_command {
            state_delta_writer.write(
                handler.borrow_output(),
                u32::from(tick),
                packet_server_tick,
                packet_count,
                &mut states_out,
            )?;
        }

        packet_count += 1;
    }

    packets_out.flush()?;
    index_out.flush()?;
    events_out.flush()?;
    states_out.flush()?;
    drop(states_out);
    // Bind the optional index to this particular state stream. Readers can
    // always rebuild it from NDJSON if an export was copied or edited.
    let state_path = output_dir.join("state_samples.ndjson");
    let state_time = state_path.metadata()?.modified()?.duration_since(std::time::UNIX_EPOCH)?.as_nanos();
    let mut index = BufWriter::new(File::create(output_dir.join("state_samples.idx"))?);
    index.write_all(b"TF2IDX01")?;
    index.write_all(&state_delta_writer.offset.to_le_bytes())?;
    index.write_all(&state_time.to_le_bytes())?;
    index.write_all(&state_delta_writer.offsets)?;
    index.flush()?;
    explosions_out.flush()?;
    if let Some((_, mut output)) = evidence {
        output.flush()?;
        drop(output);
        fs::rename(&evidence_partial, output_dir.join(sticky_evidence::FILE))?;
    }
    let match_state = handler.into_output();
    let players: BTreeMap<u16, _> = match_state
        .players
        .iter()
        .filter_map(|player| {
            player
                .info
                .as_ref()
                .map(|info| (u16::from(info.user_id), info))
        })
        .collect();
    let players_file = File::create(output_dir.join("players.json"))?;
    serde_json::to_writer_pretty(BufWriter::new(players_file), &players)?;
    let bookmarks_file = File::create(output_dir.join("bookmarks.json"))?;
    serde_json::to_writer_pretty(
        BufWriter::new(bookmarks_file),
        &json!({
            "format": "tf2-frag-demo-bookmarks",
            "format_version": 1,
            "bookmarks": bookmarks,
        }),
    )?;
    let mut manifest = json!({
        "format": "tf-demo-parser-decoded-packet-stream",
        "format_version": 1,
        "source_demo": input_path.to_string_lossy(),
        "packet_count": packet_count,
        "server_tick_interval": match_state.interval_per_tick,
        "state_sample_count": state_delta_writer.sample_count,
        "demo_capture": capture_metadata(&header, usercmd_packet_count, server_info_stv),
        "mode_signals": mode_signals,
        "parser_reported_incomplete": packet_stream.incomplete,
        "files": {
            "header": "header.json",
            "packets": "packets.ndjson",
            "packet_index": "packet_index.ndjson",
            "events": "events.ndjson",
            "state_samples": "state_samples.ndjson",
            "state_index": "state_samples.idx",
            "rocket_explosions": "rocket_explosions.ndjson",
            "players": "players.json",
            "bookmarks": "bookmarks.json",
            "frag_candidates": "frag_candidates.ndjson",
            "frag_summary": "frag_summary.json"
        },
        "notes": [
            "packets.ndjson contains one complete parser-decoded top-level demo packet per line",
            "packet_index.ndjson contains packet order, tick, type, and original stream bit ranges",
            "events.ndjson contains normalized decoded game events for highlight analysis",
            "state_samples.ndjson contains parser-reconstructed player and projectile state deltas",
            "bookmarks.json contains every supported bookmark command embedded in the demo",
            "frag_candidates.ndjson and frag_summary.json are written by the Rust analyzer after parsing",
            "keep the original .dem file as the bit-exact source archive"
        ]
    });
    if sticky_evidence {
        manifest["files"]["sticky_evidence"] = json!(sticky_evidence::FILE);
        manifest["sticky_evidence_format_version"] = json!(sticky_evidence::FORMAT_VERSION);
    }

    let manifest_file = File::create(output_dir.join("manifest.json"))?;
    serde_json::to_writer_pretty(BufWriter::new(manifest_file), &manifest)?;

    if packet_stream.incomplete {
        eprintln!(
            "Export finished, but the parser reported that the demo ended with incomplete data."
        );
    }

    if !report_progress { eprintln!("Parsing 100% · {packet_count} packets saved"); }
    println!(
        "Exported {packet_count} packets to {}",
        output_dir.display()
    );

    Ok(())
}

#[cfg(test)]
mod protection_export_tests {
    use super::*;

    #[test]
    fn unknown_protection_serializes_as_null_without_changing_legacy_fields() {
        let player = Player::default();
        let value = serde_json::to_value(PlayerStateSample::from_player(&player)).unwrap();
        for field in ["invulnerable", "invulnerability_wearing_off", "uber_bullet_resist",
                      "uber_blast_resist", "uber_fire_resist"] {
            assert!(value.get(field).unwrap().is_null(), "{field}");
        }
        assert_eq!(value["damage_blocked_total"], serde_json::Value::Null);
        assert_eq!(value["medigun_target"], serde_json::Value::Null);
        assert_eq!(value["scoped"], false);
        assert_eq!(value["blast_jumping"], false);
        assert_eq!(value["kritz_boosted"], false);
    }

    #[test]
    fn legacy_reader_can_ignore_optional_fields() {
        #[derive(serde::Deserialize)]
        struct LegacyReader { health: u16, scoped: bool }
        let value = serde_json::to_value(PlayerStateSample::from_player(&Player::default())).unwrap();
        let legacy: LegacyReader = serde_json::from_value(value).unwrap();
        assert_eq!(legacy.health, 0);
        assert!(!legacy.scoped);
    }
}
