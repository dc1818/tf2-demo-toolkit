use super::model::*;
use bitbuffer::BitRead;
use serde::Serialize;
use std::{
    cell::RefCell,
    collections::{BTreeMap, HashMap, HashSet},
    error::Error,
    fs,
    path::Path,
};
use tf_demo_parser::{
    demo::{
        data::{game_state::GameState, DemoTick},
        header::Header,
        message::{Message, MessageType, PacketEntitiesMessage, PacketEntity, UpdateType},
        packet::{
            datatable::{ParseSendTable, ServerClass},
            message::MessagePacketMeta,
            stringtable::StringTableEntry,
            Packet,
        },
        parser::{
            gamestateanalyser::GameStateAnalyser, handler::BorrowMessageHandler, DemoHandler,
            MessageHandler, ParserState, RawPacketStream,
        },
        sendprop::SendPropIdentifier,
        vector::Vector,
    },
    Demo,
};

const POSITION: SendPropIdentifier = SendPropIdentifier::new("DT_TFBaseRocket", "m_vecOrigin");
const OWNER: SendPropIdentifier = SendPropIdentifier::new("DT_BaseEntity", "m_hOwnerEntity");
const TEAM: SendPropIdentifier = SendPropIdentifier::new("DT_BaseEntity", "m_iTeamNum");
const LAUNCHER: SendPropIdentifier = SendPropIdentifier::new("DT_TFBaseRocket", "m_hLauncher");
const ORIGINAL: SendPropIdentifier =
    SendPropIdentifier::new("DT_BaseProjectile", "m_hOriginalLauncher");
const SPEED: SendPropIdentifier = SendPropIdentifier::new("DT_TFBaseRocket", "m_vInitialVelocity");
const DEFLECTED: SendPropIdentifier = SendPropIdentifier::new("DT_TFBaseRocket", "m_iDeflected");
const VARIANT: SendPropIdentifier =
    SendPropIdentifier::new("DT_TFProjectile_Arrow", "m_iProjectileType");
const CLIP: SendPropIdentifier = SendPropIdentifier::new("DT_LocalWeaponData", "m_iClip1");
const FIRE_TIME: SendPropIdentifier =
    SendPropIdentifier::new("DT_LocalTFWeaponData", "m_flLastFireTime");

#[derive(Clone, Copy, PartialEq, Eq)]
enum EntityKind {
    Player,
    Crossbow,
    Bolt,
    Other,
}

impl EntityKind {
    fn read(entity: &PacketEntity, parser: &ParserState) -> Self {
        match parser
            .server_classes
            .get(usize::from(entity.server_class))
            .map(|class| class.name.as_str())
        {
            Some("CTFPlayer") => Self::Player,
            Some("CTFCrossbow") => Self::Crossbow,
            Some("CTFProjectile_HealingBolt") => Self::Bolt,
            _ => Self::Other,
        }
    }
}

#[derive(Default)]
struct WeaponState {
    clip: Option<i64>,
    fire_time: Option<f64>,
}

impl WeaponState {
    fn observe(&mut self, entity: &PacketEntity, clock: Option<(Tick, f64)>) -> Option<Firing> {
        let clip = entity.get_own_prop_value_by_identifier::<i64>(CLIP);
        let fire = entity
            .get_own_prop_value_by_identifier::<f32>(FIRE_TIME)
            .map(f64::from);
        let result = if let (
            UpdateType::Delta,
            Some((tick, interval)),
            Some(before),
            Some(after),
            Some(shot),
        ) = (entity.update_type, clock, self.clip, clip, fire)
        {
            (shot > 0.0
                && self.fire_time.map_or(true, |previous| previous < shot)
                && before.checked_sub(1) == Some(after)
                && (shot - f64::from(tick) * interval).abs() <= 8.0 * interval)
                .then_some(Firing {
                    last_fire_time: shot,
                    clip_before: before,
                    clip_after: after,
                })
        } else {
            None
        };
        self.clip = clip.or(self.clip);
        self.fire_time = fire.or(self.fire_time);
        result
    }
}

#[derive(Default, Serialize)]
pub struct ExitCounts {
    total: u64,
    with_validated_launch: u64,
    without_linked_outcome: u64,
}

#[derive(Default, Serialize)]
pub struct RawCounts {
    bolt_enters: u64,
    other_projectile_arrow_impacts: u64,
    exits: BTreeMap<Exit, ExitCounts>,
}

#[derive(Serialize)]
pub struct Report {
    format: &'static str,
    format_version: u8,
    source_demo: String,
    server_tick_interval: f64,
    raw: RawCounts,
    impact_counts: BTreeMap<OutcomeKind, BTreeMap<Status, u64>>,
    events: Vec<Finding>,
}

#[derive(Default)]
struct Tracker {
    sequence: Sequence,
    demo_tick: Tick,
    server_tick: Option<Tick>,
    interval: Option<f64>,
    changed_interval: bool,
    source_tv: bool,
    contains_user_commands: bool,
    entities: HashMap<Slot, (u32, EntityKind)>,
    weapons: HashMap<Slot, WeaponState>,
    bolts: HashMap<Slot, Bolt>,
    seen: HashSet<(Slot, u32)>,
    spawned: Vec<Lifetime>,
    before: Vec<PlayerSample>,
    prior_inflictors: Vec<Bolt>,
    exits: Vec<(Exit, Bolt)>,
    firing: HashMap<Slot, Firing>,
    mapped_exits: HashMap<Lifetime, Exit>,
    raw: RawCounts,
    findings: Vec<Finding>,
}

impl Tracker {
    fn begin(
        &mut self,
        sequence: Sequence,
        demo_tick: Tick,
        events: &PacketEvents,
        state: &GameState,
    ) {
        self.sequence = sequence;
        self.demo_tick = demo_tick;
        self.spawned.clear();
        self.exits.clear();
        self.firing.clear();
        self.prior_inflictors.clear();
        self.before.clear();
        self.raw.other_projectile_arrow_impacts += events.other_arrow_impacts;

        if !events.outcomes.is_empty() {
            self.before
                .extend(state.players.iter().map(PlayerSample::from));
            for (slot, _) in events.outcomes.iter().filter_map(|event| event.inflictor) {
                if let Some(bolt) = self.bolts.get(&slot).filter(|bolt| bolt.visible) {
                    self.prior_inflictors.push(bolt.clone());
                }
            }
        }
    }

    fn visit(&mut self, message: &Message, parser: &ParserState) {
        match message {
            Message::NetTick(tick) => self.server_tick = Some(tick.tick.into()),
            Message::ServerInfo(info) => {
                self.source_tv |= info.stv;
                let interval = f64::from(info.interval_per_tick);
                if self.interval.is_some_and(|previous| previous != interval) {
                    self.changed_interval = true;
                }
                self.interval = Some(interval);
            }
            Message::PacketEntities(update) => self.entities(update, parser),
            _ => {}
        }
    }

    fn end_bolt(&mut self, slot: Slot, action: Exit) {
        if let Some(bolt) = self.bolts.get_mut(&slot).filter(|bolt| bolt.visible) {
            bolt.visible = false;
            self.exits.push((action, bolt.clone()));
        }
        self.weapons.remove(&slot);
        self.firing.remove(&slot);
        if action != Exit::Leave {
            self.bolts.remove(&slot);
            self.entities.remove(&slot);
        }
    }

    fn entities(&mut self, update: &PacketEntitiesMessage, parser: &ParserState) {
        for entity in &update.entities {
            let slot = entity.entity_index.into();
            match entity.update_type {
                UpdateType::Leave => {
                    self.end_bolt(slot, Exit::Leave);
                    continue;
                }
                UpdateType::Delete => {
                    self.end_bolt(slot, Exit::Delete);
                    continue;
                }
                _ => {}
            }
            let kind = EntityKind::read(entity, parser);
            let entering = entity.update_type == UpdateType::Enter;
            if entering {
                self.weapons.remove(&slot);
                self.firing.remove(&slot);
                self.entities.remove(&slot);
                if matches!(kind, EntityKind::Player | EntityKind::Crossbow) {
                    self.entities.insert(slot, (entity.serial_number, kind));
                }
                if kind != EntityKind::Bolt {
                    self.bolts.remove(&slot);
                }
            }
            if kind == EntityKind::Crossbow {
                let weapon = self.weapons.entry(slot).or_default();
                if let Some(firing) = weapon.observe(entity, self.server_tick.zip(self.interval)) {
                    self.firing.insert(slot, firing);
                }
            }
            let Some(tick) = self
                .server_tick
                .filter(|_| kind == EntityKind::Bolt && entity.in_pvs)
            else {
                continue;
            };
            if entering {
                let serial = entity.serial_number;
                let bolt = new_bolt(
                    entity,
                    parser,
                    (slot, serial, self.sequence),
                    tick,
                    self.demo_tick,
                    !self.seen.insert((slot, serial)),
                );
                self.spawned.push(bolt.lifetime);
                self.bolts.insert(slot, bolt);
                self.raw.bolt_enters += 1;
            }
            if let Some(bolt) = self.bolts.get_mut(&slot) {
                observe_bolt(bolt, entity, tick);
            }
        }
        for slot in &update.removed_entities {
            self.end_bolt((*slot).into(), Exit::Remove);
        }
    }

    fn finish_packet(&mut self, events: &PacketEvents, state: &GameState) {
        if self.spawned.is_empty() && self.exits.is_empty() && events.outcomes.is_empty() {
            return;
        }
        let after: Vec<_> = state.players.iter().map(PlayerSample::from).collect();
        let mut launcher_counts = HashMap::new();
        for lifetime in &self.spawned {
            if let Some(bolt) = self
                .bolts
                .get(&lifetime.0)
                .filter(|bolt| bolt.lifetime == *lifetime)
            {
                *launcher_counts.entry(bolt.launcher_handle).or_insert(0) += 1;
            }
        }
        for lifetime in &self.spawned {
            let Some(bolt) = self
                .bolts
                .get_mut(&lifetime.0)
                .filter(|bolt| bolt.lifetime == *lifetime)
            else {
                continue;
            };
            capture_owner(bolt, &after, &self.entities);
            if bolt.launcher_verified && launcher_counts.get(&bolt.launcher_handle) == Some(&1) {
                bolt.firing = bolt
                    .launcher_handle
                    .and_then(handle_parts)
                    .and_then(|(slot, _)| self.firing.get(&slot).copied());
            }
        }
        for (action, bolt) in &self.exits {
            self.mapped_exits.entry(bolt.lifetime).or_insert(*action);
            let counters = self.raw.exits.entry(*action).or_default();
            counters.total += 1;
            counters.with_validated_launch += u64::from(bolt.supports_launch());
        }
        let Some((server_tick, interval)) = self
            .server_tick
            .zip(self.interval)
            .filter(|(tick, interval)| *tick > 0 && (0.001..0.1).contains(interval))
        else {
            return;
        };
        if events.outcomes.is_empty() {
            return;
        }
        for (slot, _) in events.outcomes.iter().filter_map(|event| event.inflictor) {
            if let Some(bolt) = self.bolts.get(&slot).filter(|bolt| bolt.visible) {
                self.prior_inflictors.push(bolt.clone());
            }
        }
        let packet = JoinPacket {
            clock: PacketClock {
                sequence: self.sequence,
                demo_tick: self.demo_tick,
                server_tick,
                interval,
            },
            events,
            before: &self.before,
            after: &after,
            direct: &self.prior_inflictors,
            exits: &self.exits,
        };
        self.findings
            .extend(events.outcomes.iter().map(|outcome| packet.find(outcome)));
    }

    fn report(mut self, path: &Path, header: &Header) -> Result<Report, Box<dyn Error>> {
        let nickname = header.nick.to_ascii_lowercase();
        let header_source_tv = nickname.contains("sourcetv") || nickname.contains("source tv");
        if !(self.source_tv || (header_source_tv && !self.contains_user_commands)) {
            return Err("expected a SourceTV demo with an identifiable recorder".into());
        }
        let Some(interval) = self
            .interval
            .filter(|interval| (0.001..0.1).contains(interval))
        else {
            return Err("the SourceTV demo has no supported server tick interval".into());
        };
        if self.changed_interval {
            return Err("the SourceTV demo changed server tick interval during replay".into());
        }
        let mut links = HashMap::new();
        for finding in &self.findings {
            if finding.status == Status::Linked {
                if let Some(flight) = &finding.flight {
                    *links.entry(flight.lifetime()).or_insert(0) += 1;
                }
            }
        }
        for (key, action) in self.mapped_exits {
            if links.get(&key) != Some(&1) {
                self.raw
                    .exits
                    .entry(action)
                    .or_default()
                    .without_linked_outcome += 1;
            }
        }
        let mut impact_counts = BTreeMap::new();
        for finding in &mut self.findings {
            if finding.status == Status::Linked
                && finding
                    .flight
                    .as_ref()
                    .and_then(|flight| links.get(&flight.lifetime()))
                    != Some(&1)
            {
                finding.status = Status::MultipleOutcomesForBoltLifetime;
            }
            *impact_counts
                .entry(finding.kind)
                .or_insert_with(BTreeMap::new)
                .entry(finding.status)
                .or_insert(0) += 1;
        }
        Ok(Report {
            format: "tf2-crossbow-flight-evidence",
            format_version: 1,
            source_demo: path.display().to_string(),
            server_tick_interval: interval,
            raw: self.raw,
            impact_counts,
            events: self.findings,
        })
    }
}

fn new_bolt(
    entity: &PacketEntity,
    parser: &ParserState,
    lifetime: Lifetime,
    tick: Tick,
    demo_tick: Tick,
    reentered: bool,
) -> Bolt {
    let mut bolt = Bolt {
        lifetime,
        enter_tick: tick,
        enter_demo_tick: demo_tick,
        owner_handle: None,
        launcher_handle: None,
        original_launcher_handle: None,
        team: Default::default(),
        variant: None,
        initial_speed: None,
        reentered,
        visible: true,
        altered: false,
        owner_user: None,
        owner_verified: false,
        launcher_verified: false,
        launch_geometry: false,
        firing: None,
        inherited: Vec::new(),
        trajectory: Trajectory::default(),
    };
    // Enter deltas take precedence over class or instance baseline fields.
    for prop in entity.props(parser) {
        let integer = i64::try_from(&prop.value).ok();
        let name = match prop.identifier {
            OWNER => {
                bolt.owner_handle = integer;
                "owner"
            }
            LAUNCHER => {
                bolt.launcher_handle = integer;
                "launcher"
            }
            ORIGINAL => {
                bolt.original_launcher_handle = integer;
                "original_launcher"
            }
            TEAM => {
                bolt.team = integer
                    .map(tf_demo_parser::demo::parser::analyser::Team::new)
                    .unwrap_or_default();
                "team"
            }
            VARIANT => {
                bolt.variant = integer.and_then(|value| value.try_into().ok());
                "projectile_type"
            }
            DEFLECTED => {
                bolt.altered |= integer.is_some_and(|value| value != 0);
                "deflected"
            }
            SPEED => {
                // Geometry needs an observed initial velocity, not a baseline default.
                if let Some(raw) = entity.get_own_prop_value_by_identifier::<Vector>(SPEED) {
                    bolt.initial_speed = coordinates(raw);
                }
                continue;
            }
            _ => continue,
        };
        if integer.is_some()
            && !entity
                .props
                .iter()
                .any(|raw| raw.identifier == prop.identifier)
        {
            bolt.inherited.push(name);
        }
    }
    bolt
}

fn observe_bolt(bolt: &mut Bolt, entity: &PacketEntity, tick: Tick) {
    use tf_demo_parser::demo::parser::analyser::Team;
    for (property, expected) in [
        (OWNER, bolt.owner_handle),
        (LAUNCHER, bolt.launcher_handle),
        (ORIGINAL, bolt.original_launcher_handle),
    ] {
        if let Some(value) = entity.get_own_prop_value_by_identifier::<i64>(property) {
            bolt.altered |= Some(value) != expected;
        }
    }
    if let Some(value) = entity.get_own_prop_value_by_identifier::<i64>(TEAM) {
        bolt.altered |= Team::new(value) != bolt.team;
    }
    if let Some(value) = entity.get_own_prop_value_by_identifier::<i64>(DEFLECTED) {
        bolt.altered |= value != 0;
    }
    if let Some(origin) = entity
        .get_own_prop_value_by_identifier::<Vector>(POSITION)
        .and_then(coordinates)
    {
        bolt.altered |= !bolt.trajectory.observe(tick, origin);
    }
}

fn capture_owner(
    bolt: &mut Bolt,
    players: &[PlayerSample],
    entities: &HashMap<Slot, (u32, EntityKind)>,
) {
    let Some((owner_slot, owner_serial)) = bolt.owner_handle.and_then(handle_parts) else {
        return;
    };
    let Some((weapon_slot, weapon_serial)) = bolt.launcher_handle.and_then(handle_parts) else {
        return;
    };
    let Some(player) = players
        .iter()
        .find(|player| player.slot == owner_slot && player.visible && player.alive)
    else {
        return;
    };
    bolt.owner_user = player.user;
    bolt.owner_verified = entities.get(&owner_slot) == Some(&(owner_serial, EntityKind::Player));
    bolt.launcher_verified = entities.get(&weapon_slot)
        == Some(&(weapon_serial, EntityKind::Crossbow))
        && bolt
            .launcher_handle
            .is_some_and(|handle| player.weapons.contains(&handle))
        && bolt.launcher_handle == bolt.original_launcher_handle;
    if let Some((first, shooter)) = bolt.trajectory.first.zip(player.position) {
        bolt.launch_geometry = horizontal(first.position, shooter) <= 96.0
            && (-16.0..=105.0).contains(&(first.position[2] - shooter[2]))
            && player.team == bolt.team;
    }
}

// Reuse the exporter's player reconstruction. Only the probe observes the
// baseline-resolved network messages before the parser updates its baselines.
struct ProbeAnalyser<'a> {
    state: GameStateAnalyser,
    tracker: &'a RefCell<Tracker>,
}

impl MessageHandler for ProbeAnalyser<'_> {
    type Output = GameState;

    fn does_handle(kind: MessageType) -> bool {
        kind == MessageType::NetTick || GameStateAnalyser::does_handle(kind)
    }

    fn handle_header(&mut self, header: &Header) {
        self.state.handle_header(header);
    }

    fn handle_message(&mut self, message: &Message, tick: DemoTick, parser: &ParserState) {
        self.tracker.borrow_mut().visit(message, parser);
        self.state.handle_message(message, tick, parser);
    }

    fn handle_packet_meta(
        &mut self,
        tick: DemoTick,
        meta: &MessagePacketMeta,
        parser: &ParserState,
    ) {
        self.state.handle_packet_meta(tick, meta, parser);
    }

    fn handle_data_tables(
        &mut self,
        tables: &[ParseSendTable],
        classes: &[ServerClass],
        parser: &ParserState,
    ) {
        self.state.handle_data_tables(tables, classes, parser);
    }

    fn handle_string_entry(
        &mut self,
        table: &str,
        index: usize,
        entry: &StringTableEntry,
        parser: &ParserState,
    ) {
        self.state.handle_string_entry(table, index, entry, parser);
    }

    fn into_output(self, parser: &ParserState) -> Self::Output {
        self.state.into_output(parser)
    }
}

impl BorrowMessageHandler for ProbeAnalyser<'_> {
    fn borrow_output(&self, parser: &ParserState) -> &Self::Output {
        self.state.borrow_output(parser)
    }
}

pub fn probe(path: &Path) -> Result<Report, Box<dyn Error>> {
    let bytes = fs::read(path)?;
    let demo = Demo::new(&bytes);
    let mut stream = demo.get_stream();
    let header = Header::read(&mut stream)?;
    let tracker = RefCell::new(Tracker::default());
    let mut handler = DemoHandler::with_analyser(ProbeAnalyser {
        state: GameStateAnalyser::new(),
        tracker: &tracker,
    });
    handler.handle_header(&header);
    handler.state_handler.optional_temp_entities = true;
    let mut packets = RawPacketStream::new(stream);
    let mut sequence = 0;
    while let Some(packet) = packets.next(&handler.state_handler)? {
        let events = PacketEvents::read(&packet);
        {
            let mut tracker = tracker.borrow_mut();
            tracker.contains_user_commands |= matches!(packet, Packet::UserCmd(_));
            tracker.begin(
                sequence,
                packet.tick().into(),
                &events,
                handler.borrow_output(),
            );
        }
        handler.handle_packet(packet)?;
        tracker
            .borrow_mut()
            .finish_packet(&events, handler.borrow_output());
        sequence += 1;
    }
    if packets.incomplete {
        return Err("the SourceTV demo ended before its stop packet".into());
    }
    drop(handler);
    tracker.into_inner().report(path, &header)
}
