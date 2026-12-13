use serde::Serialize;
use std::collections::BTreeMap;
use tf_demo_parser::demo::{
    data::game_state::{Player, PlayerState},
    gamevent::GameEvent,
    message::Message,
    packet::Packet,
    parser::analyser::{Class, Team},
    vector::Vector,
};

pub type Point = [f64; 3];
pub type Slot = u32;
pub type Tick = u32;
pub type Sequence = u64;
pub type Lifetime = (Slot, u32, Sequence);

pub fn coordinates(point: Vector) -> Option<Point> {
    let components = [point.x.into(), point.y.into(), point.z.into()];
    components
        .iter()
        .all(|value: &f64| value.is_finite())
        .then_some(components)
}

pub fn horizontal(a: Point, b: Point) -> f64 {
    (a[0] - b[0]).hypot(a[1] - b[1])
}

fn distance(a: Point, b: Point) -> f64 {
    horizontal(a, b).hypot(a[2] - b[2])
}

pub fn handle_parts(value: i64) -> Option<(Slot, u32)> {
    (0 < value && value < (1 << 21) - 1)
        .then_some(((value as u32) & 2047, (value as u32) >> 11))
        .filter(|(_, serial)| *serial != 0)
}

#[derive(Clone)]
pub struct PlayerSample {
    pub slot: Slot,
    pub user: Option<u16>,
    pub team: Team,
    pub class: Class,
    pub alive: bool,
    pub visible: bool,
    pub ground: Option<bool>,
    pub position: Option<Point>,
    pub weapons: [i64; 3],
}

impl From<&Player> for PlayerSample {
    fn from(player: &Player) -> Self {
        Self {
            slot: player.entity.into(),
            user: player.info.as_ref().map(|info| info.user_id.into()),
            team: player.team,
            class: player.class,
            alive: player.state == PlayerState::Alive,
            visible: player.in_pvs,
            ground: player.flags_known.then_some(player.flags & 1 != 0),
            position: coordinates(player.position),
            weapons: player.weapons.map(|weapon| weapon.0),
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum OutcomeKind {
    Heal,
    Damage,
    Kill,
}

#[derive(Clone, Copy)]
pub struct Outcome {
    pub kind: OutcomeKind,
    pub shooter: u16,
    pub target: u16,
    pub index: usize,
    pub inflictor: Option<(Slot, Slot)>,
}

#[derive(Clone, Copy)]
struct Impact {
    index: usize,
    shooter: Slot,
    target: Slot,
    variant: u16,
}

#[derive(Default)]
pub struct PacketEvents {
    pub outcomes: Vec<Outcome>,
    impacts: Vec<Impact>,
    pub other_arrow_impacts: u64,
}

impl PacketEvents {
    pub fn read(packet: &Packet<'_>) -> Self {
        let messages = match packet {
            Packet::Message(packet) | Packet::Signon(packet) => &packet.messages,
            _ => return Self::default(),
        };
        let mut events = Self::default();
        for (index, message) in messages
            .iter()
            .filter(|m| !matches!(m, Message::TempEntities(_)))
            .enumerate()
        {
            if let Message::GameEvent(message) = message {
                events.inspect(index, &message.event);
            }
        }
        // A lethal hurt and its named death describe one contact.
        let kills: Vec<_> = events
            .outcomes
            .iter()
            .filter(|row| row.kind == OutcomeKind::Kill)
            .map(|row| (row.shooter, row.target))
            .collect();
        events.outcomes.retain(|row| {
            row.kind != OutcomeKind::Damage || !kills.contains(&(row.shooter, row.target))
        });
        events
    }

    fn inspect(&mut self, index: usize, event: &GameEvent) {
        let outcome = match event {
            GameEvent::CrossbowHeal(heal) => Outcome {
                kind: OutcomeKind::Heal,
                shooter: heal.healer.into(),
                target: heal.target.into(),
                index,
                inflictor: None,
            },
            // The player_hurt weapon id for the Crossbow is 73 in the tested demos.
            GameEvent::PlayerHurt(hurt) if hurt.weapon_id == 73 && hurt.damage_amount > 0 => {
                Outcome {
                    kind: OutcomeKind::Damage,
                    shooter: hurt.attacker,
                    target: hurt.user_id,
                    index,
                    inflictor: None,
                }
            }
            GameEvent::PlayerDeath(death)
                if [death.weapon.as_ref(), death.weapon_log_class_name.as_ref()]
                    .iter()
                    .any(|name| {
                        matches!(
                            *name,
                            "crossbow" | "crusaders_crossbow" | "festive_crossbow"
                        )
                    }) =>
            {
                Outcome {
                    kind: OutcomeKind::Kill,
                    shooter: death.attacker,
                    target: death.user_id,
                    index,
                    inflictor: Some((death.inflictor_ent_index, death.victim_ent_index)),
                }
            }
            GameEvent::ArrowImpact(impact) => {
                // These two variants represent healing bolts in the demos under test.
                if matches!(impact.projectile_type, 11 | 23) {
                    self.impacts.push(Impact {
                        index,
                        shooter: impact.shooter.into(),
                        target: impact.attached_entity.into(),
                        variant: impact.projectile_type,
                    });
                } else {
                    self.other_arrow_impacts += 1;
                }
                return;
            }
            _ => return,
        };
        self.outcomes.push(outcome);
    }
}

#[derive(Clone, Copy, Serialize)]
pub struct Firing {
    pub last_fire_time: f64,
    pub clip_before: i64,
    pub clip_after: i64,
}

#[derive(Clone, Copy)]
pub struct FlightSample {
    pub tick: Tick,
    pub position: Point,
}

#[derive(Default, Clone)]
pub struct Trajectory {
    pub first: Option<FlightSample>,
    pub previous: Option<FlightSample>,
    pub last: Option<FlightSample>,
}

impl Trajectory {
    /// Return false for a repeated or backwards position clock.
    pub fn observe(&mut self, tick: Tick, position: Point) -> bool {
        let sample = FlightSample { tick, position };
        self.first.get_or_insert(sample);
        self.previous = self.last.replace(sample);
        self.previous.map_or(true, |previous| previous.tick < tick)
    }

    fn approach(&self, targets: &[Point], tick: Tick, interval: f64) -> bool {
        let (Some(before), Some(last)) = (self.previous, self.last) else {
            return false;
        };
        let (Some(gap @ (1 | 2)), Some(delay @ (0..=2))) = (
            last.tick.checked_sub(before.tick),
            tick.checked_sub(last.tick),
        ) else {
            return false;
        };
        let velocity = std::array::from_fn(|i| {
            (last.position[i] - before.position[i]) / f64::from(gap) / interval
        });
        if !(1800.0..=3000.0).contains(&distance(velocity, [0.0; 3])) {
            return false;
        }
        let end = std::array::from_fn(|i| {
            last.position[i] + velocity[i] * f64::from(delay + 1) * interval
        });
        targets
            .iter()
            .any(|target| crosses_box(last.position, end, *target))
    }
}

pub fn crosses_box(start: Point, end: Point, target: Point) -> bool {
    // This tolerates network quantization and target movement between snapshots.
    // It does not reconstruct the target's animated hitboxes.
    let minimum = [target[0] - 32.0, target[1] - 32.0, target[2] - 8.0];
    let maximum = [target[0] + 32.0, target[1] + 32.0, target[2] + 90.0];
    let (mut near, mut far) = (0.0f64, 1.0f64);
    for i in 0..3 {
        let delta = end[i] - start[i];
        if delta == 0.0 {
            if !(minimum[i]..=maximum[i]).contains(&start[i]) {
                return false;
            }
        } else {
            let a = (minimum[i] - start[i]) / delta;
            let b = (maximum[i] - start[i]) / delta;
            near = near.max(a.min(b));
            far = far.min(a.max(b));
            if near > far {
                return false;
            }
        }
    }
    true
}

#[derive(Clone)]
pub struct Bolt {
    pub lifetime: Lifetime,
    pub enter_tick: Tick,
    pub enter_demo_tick: Tick,
    pub owner_handle: Option<i64>,
    pub launcher_handle: Option<i64>,
    pub original_launcher_handle: Option<i64>,
    pub team: Team,
    pub variant: Option<u16>,
    pub initial_speed: Option<Point>,
    pub reentered: bool,
    pub visible: bool,
    pub altered: bool,
    pub owner_user: Option<u16>,
    pub owner_verified: bool,
    pub launcher_verified: bool,
    pub launch_geometry: bool,
    pub firing: Option<Firing>,
    pub inherited: Vec<&'static str>,
    pub trajectory: Trajectory,
}

impl Bolt {
    pub fn supports_launch(&self) -> bool {
        !self.reentered
            && !self.altered
            && self.owner_verified
            && self.launcher_verified
            && self.launch_geometry
            && self
                .initial_speed
                .is_some_and(|velocity| (2100.0..=2800.0).contains(&distance(velocity, [0.0; 3])))
            && self.trajectory.previous.is_some()
            && self
                .trajectory
                .first
                .is_some_and(|first| first.tick == self.enter_tick)
    }

    fn same_contact(&self, shooter: &PlayerSample) -> bool {
        self.owner_verified
            && !self.altered
            && self.team == shooter.team
            && self.owner_user == shooter.user
            && self
                .owner_handle
                .and_then(handle_parts)
                .is_some_and(|(slot, _)| slot == shooter.slot)
    }
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Exit {
    Leave,
    Delete,
    Remove,
}

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Linked,
    UnknownPlayerIdentity,
    UnknownOrMismatchedTeam,
    ChangedTargetIdentity,
    MissingTargetPosition,
    MismatchedVictimSlot,
    UnknownOrAmbiguousInflictor,
    UnknownOrMismatchedBoltOwner,
    UnknownOrAmbiguousArrowImpact,
    DuplicatePairOutcome,
    NoBoltOnImpactPath,
    AmbiguousBoltOnImpactPath,
    ImpactLinkWithIncompleteFlight,
    MultipleOutcomesForBoltLifetime,
}

#[derive(Clone, Copy, Serialize)]
#[serde(rename_all = "snake_case")]
enum Mode {
    DeathInflictor,
    ArrowImpactAndExit,
}

#[derive(Serialize)]
pub struct FlightEvidence {
    mode: Mode,
    pub bolt_slot: Slot,
    pub serial: u32,
    pub first_observed_packet: Sequence,
    first_observed_demo_tick: Tick,
    exit_action: Option<Exit>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    baseline_fields: Vec<&'static str>,
    firing: Option<Firing>,
    launch_verified: bool,
    geometry_verified: bool,
    last_sample_delay: Option<Tick>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_travel_units: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    observed_horizontal_travel_units: Option<f64>,
    first_position: Option<Point>,
    last_position: Option<Point>,
}

impl FlightEvidence {
    pub fn lifetime(&self) -> Lifetime {
        (self.bolt_slot, self.serial, self.first_observed_packet)
    }

    fn new(bolt: &Bolt, exit_action: Option<Exit>, mode: Mode, tick: Tick, geometry: bool) -> Self {
        let launch_verified = bolt.supports_launch();
        let first = bolt.trajectory.first.map(|sample| sample.position);
        let last = bolt.trajectory.last.map(|sample| sample.position);
        let distances = first.zip(last).filter(|_| launch_verified && geometry);
        let (bolt_slot, serial, first_observed_packet) = bolt.lifetime;
        Self {
            mode,
            bolt_slot,
            serial,
            first_observed_packet,
            first_observed_demo_tick: bolt.enter_demo_tick,
            exit_action,
            baseline_fields: bolt.inherited.clone(),
            firing: bolt.firing,
            launch_verified,
            geometry_verified: geometry,
            last_sample_delay: bolt
                .trajectory
                .last
                .and_then(|last| tick.checked_sub(last.tick)),
            observed_travel_units: distances.map(|(a, b)| (distance(a, b) * 10.0).round() / 10.0),
            observed_horizontal_travel_units: distances
                .map(|(a, b)| (horizontal(a, b) * 10.0).round() / 10.0),
            first_position: first,
            last_position: last,
        }
    }
}

#[derive(Serialize)]
pub struct TargetEvidence {
    class: Class,
    slot: Slot,
    on_ground_pre: Option<bool>,
    on_ground_after: Option<bool>,
    on_ground_agreement: Option<bool>,
}

#[derive(Serialize)]
pub struct Finding {
    pub kind: OutcomeKind,
    pub status: Status,
    pub demo_tick: Tick,
    pub server_tick: Tick,
    pub packet_sequence: Sequence,
    pub event_index: usize,
    pub shooter_user: u16,
    pub target_user: u16,
    pub arrow_impact_indexes: Vec<usize>,
    pub target: Option<TargetEvidence>,
    pub flight: Option<FlightEvidence>,
}

#[derive(Clone, Copy)]
pub struct PacketClock {
    pub sequence: Sequence,
    pub demo_tick: Tick,
    pub server_tick: Tick,
    pub interval: f64,
}

fn visible_player(players: &[PlayerSample], user: u16) -> Option<&PlayerSample> {
    let mut matching = players
        .iter()
        .filter(|player| player.visible && player.user == Some(user));
    let player = matching.next()?;
    matching.next().is_none().then_some(player)
}

pub struct JoinPacket<'a> {
    pub clock: PacketClock,
    pub events: &'a PacketEvents,
    pub before: &'a [PlayerSample],
    pub after: &'a [PlayerSample],
    pub direct: &'a [Bolt],
    pub exits: &'a [(Exit, Bolt)],
}

impl JoinPacket<'_> {
    pub fn find(&self, outcome: &Outcome) -> Finding {
        let mut finding = Finding {
            kind: outcome.kind,
            status: Status::UnknownPlayerIdentity,
            demo_tick: self.clock.demo_tick,
            server_tick: self.clock.server_tick,
            packet_sequence: self.clock.sequence,
            event_index: outcome.index,
            shooter_user: outcome.shooter,
            target_user: outcome.target,
            arrow_impact_indexes: Vec::new(),
            target: None,
            flight: None,
        };
        if let Err(status) = self.join(outcome, &mut finding) {
            finding.status = status;
        }
        finding
    }

    fn join(&self, outcome: &Outcome, finding: &mut Finding) -> Result<(), Status> {
        let locate =
            |user| visible_player(self.before, user).or_else(|| visible_player(self.after, user));
        let shooter = locate(outcome.shooter).ok_or(Status::UnknownPlayerIdentity)?;
        let target = locate(outcome.target).ok_or(Status::UnknownPlayerIdentity)?;
        let friendly = shooter.team == target.team;
        if !shooter.team.is_player()
            || !target.team.is_player()
            || friendly != (outcome.kind == OutcomeKind::Heal)
        {
            return Err(Status::UnknownOrMismatchedTeam);
        }
        let after = self.after.iter().find(|player| player.slot == target.slot);
        if after.is_some_and(|player| player.user != target.user) {
            return Err(Status::ChangedTargetIdentity);
        }
        let positions: Vec<_> = std::iter::once(target.position)
            .chain(after.map(|player| player.position))
            .flatten()
            .collect();
        if positions.is_empty() {
            return Err(Status::MissingTargetPosition);
        }
        let pre_ground =
            visible_player(self.before, outcome.target).and_then(|player| player.ground);
        let after_ground = after.and_then(|player| player.ground);
        finding.target = Some(TargetEvidence {
            class: target.class,
            slot: target.slot,
            on_ground_pre: pre_ground,
            on_ground_after: after_ground,
            on_ground_agreement: pre_ground.filter(|ground| Some(*ground) == after_ground),
        });
        let impacts: Vec<_> = self
            .events
            .impacts
            .iter()
            .filter(|impact| {
                impact.shooter == shooter.slot
                    && impact.target == target.slot
                    && impact.index > outcome.index
            })
            .collect();
        finding.arrow_impact_indexes = impacts.iter().map(|impact| impact.index).collect();
        let on_path = |bolt: &Bolt| {
            bolt.trajectory
                .approach(&positions, self.clock.server_tick, self.clock.interval)
        };
        let (action, bolt, mode, geometry) = if let Some((inflictor, victim)) = outcome.inflictor {
            if victim != target.slot {
                return Err(Status::MismatchedVictimSlot);
            }
            let direct = self.direct.iter().map(|bolt| (None, bolt));
            let exits = self
                .exits
                .iter()
                .map(|(action, bolt)| (Some(*action), bolt));
            let candidates: BTreeMap<_, _> = direct
                .chain(exits)
                .filter(|(_, bolt)| bolt.lifetime.0 == inflictor)
                .map(|(action, bolt)| (bolt.lifetime, (action, bolt)))
                .collect();
            if candidates.len() != 1 {
                return Err(Status::UnknownOrAmbiguousInflictor);
            }
            let (action, bolt) = candidates
                .into_values()
                .next()
                .ok_or(Status::UnknownOrAmbiguousInflictor)?;
            if !bolt.same_contact(shooter) {
                return Err(Status::UnknownOrMismatchedBoltOwner);
            }
            (action, bolt, Mode::DeathInflictor, on_path(bolt))
        } else {
            let [impact] = impacts.as_slice() else {
                return Err(Status::UnknownOrAmbiguousArrowImpact);
            };
            if self
                .events
                .outcomes
                .iter()
                .filter(|row| {
                    (row.kind, row.shooter, row.target)
                        == (outcome.kind, outcome.shooter, outcome.target)
                })
                .count()
                != 1
            {
                return Err(Status::DuplicatePairOutcome);
            }
            let mut candidates = self.exits.iter().filter(|(_, bolt)| {
                bolt.same_contact(shooter)
                    && bolt
                        .variant
                        .map_or(true, |variant| variant == impact.variant)
                    && on_path(bolt)
            });
            let (action, bolt) = candidates.next().ok_or(Status::NoBoltOnImpactPath)?;
            if candidates.next().is_some() {
                return Err(Status::AmbiguousBoltOnImpactPath);
            }
            (Some(*action), bolt, Mode::ArrowImpactAndExit, true)
        };
        let flight = FlightEvidence::new(bolt, action, mode, self.clock.server_tick, geometry);
        finding.status = if flight.launch_verified && flight.geometry_verified {
            Status::Linked
        } else {
            Status::ImpactLinkWithIncompleteFlight
        };
        finding.flight = Some(flight);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample(slot: Slot, user: u16, team: Team, position: Point) -> PlayerSample {
        PlayerSample {
            slot,
            user: Some(user),
            team,
            class: Class::Scout,
            alive: true,
            visible: true,
            ground: Some(true),
            position: Some(position),
            weapons: [0; 3],
        }
    }

    fn bolt() -> Bolt {
        let mut trajectory = Trajectory::default();
        assert!(trajectory.observe(85803, [-185.0, -437.0, 524.0]));
        assert!(trajectory.observe(85804, [-207.0, -409.0, 527.0]));
        Bolt {
            lifetime: (469, 586, 1091),
            enter_tick: 85803,
            enter_demo_tick: 1092,
            owner_handle: Some(727060),
            launcher_handle: Some(457226),
            original_launcher_handle: Some(457226),
            team: Team::Blue,
            variant: Some(23),
            initial_speed: Some([-1498.0, 1863.0, 214.0]),
            reentered: false,
            visible: false,
            altered: false,
            owner_user: Some(29),
            owner_verified: true,
            launcher_verified: true,
            launch_geometry: true,
            firing: None,
            inherited: Vec::new(),
            trajectory,
        }
    }

    fn fixture() -> (PacketEvents, [PlayerSample; 2]) {
        let events = PacketEvents {
            outcomes: vec![Outcome {
                kind: OutcomeKind::Heal,
                shooter: 29,
                target: 38,
                index: 3,
                inflictor: None,
            }],
            impacts: vec![Impact {
                index: 4,
                shooter: 20,
                target: 3,
                variant: 23,
            }],
            ..Default::default()
        };
        let players = [
            sample(20, 29, Team::Blue, [33.5, -715.5, 421.5]),
            sample(3, 38, Team::Blue, [-247.75, -355.5, 491.4558]),
        ];
        (events, players)
    }

    fn find(
        events: &PacketEvents,
        before: &[PlayerSample],
        after: &[PlayerSample],
        direct: &[Bolt],
        exits: &[(Exit, Bolt)],
    ) -> Finding {
        JoinPacket {
            clock: PacketClock {
                sequence: 1093,
                demo_tick: 1094,
                server_tick: 85805,
                interval: 0.015,
            },
            events,
            before,
            after,
            direct,
            exits,
        }
        .find(&events.outcomes[0])
    }

    #[test]
    fn unique_exact_impact_matches_the_owner_and_trajectory() {
        let (events, players) = fixture();
        let finding = find(&events, &players, &players, &[], &[(Exit::Leave, bolt())]);
        assert!(matches!(finding.status, Status::Linked));
        assert_eq!(finding.arrow_impact_indexes, [4]);
        let flight = finding.flight.unwrap();
        assert_eq!(flight.lifetime(), (469, 586, 1091));
        assert_eq!(flight.observed_travel_units, Some(35.7));
    }

    #[test]
    fn a_leave_without_the_exact_impact_cue_is_insufficient() {
        let (mut events, players) = fixture();
        let exits = [(Exit::Leave, bolt())];
        events.impacts[0].target = 4;
        assert!(matches!(
            find(&events, &players, &players, &[], &exits).status,
            Status::UnknownOrAmbiguousArrowImpact
        ));
        events.impacts.clear();
        assert!(matches!(
            find(&events, &players, &players, &[], &exits).status,
            Status::UnknownOrAmbiguousArrowImpact
        ));
    }

    #[test]
    fn simultaneous_compatible_bolts_are_ambiguous() {
        let (events, players) = fixture();
        let mut other = bolt();
        other.lifetime.0 += 1;
        assert!(matches!(
            find(
                &events,
                &players,
                &players,
                &[],
                &[(Exit::Leave, bolt()), (Exit::Leave, other)]
            )
            .status,
            Status::AmbiguousBoltOnImpactPath
        ));
    }

    #[test]
    fn target_visibility_does_not_override_exact_owner_and_team_evidence() {
        let (events, mut players) = fixture();
        let mut other = bolt();
        other.owner_user = Some(7);
        assert!(matches!(
            find(&events, &players, &players, &[], &[(Exit::Leave, other)]).status,
            Status::NoBoltOnImpactPath
        ));
        players[1].team = Team::Red;
        assert!(matches!(
            find(&events, &players, &players, &[], &[(Exit::Leave, bolt())]).status,
            Status::UnknownOrMismatchedTeam
        ));
    }

    #[test]
    fn named_death_requires_its_direct_projectile_slot() {
        let (mut events, mut players) = fixture();
        events.outcomes[0].kind = OutcomeKind::Kill;
        events.outcomes[0].inflictor = Some((469, 3));
        events.impacts.clear();
        players[1].team = Team::Red;
        let finding = find(&events, &players, &players, &[bolt()], &[]);
        assert!(matches!(finding.status, Status::Linked));
        assert!(matches!(finding.flight.unwrap().mode, Mode::DeathInflictor));
        events.outcomes[0].inflictor = Some((470, 3));
        assert!(matches!(
            find(&events, &players, &players, &[bolt()], &[]).status,
            Status::UnknownOrAmbiguousInflictor
        ));
    }

    #[test]
    fn stale_positions_and_reentered_lifetimes_withhold_flight() {
        let (events, players) = fixture();
        let mut reentered = bolt();
        reentered.reentered = true;
        assert!(matches!(
            find(
                &events,
                &players,
                &players,
                &[],
                &[(Exit::Leave, reentered)]
            )
            .status,
            Status::ImpactLinkWithIncompleteFlight
        ));
        let bolt = bolt();
        assert!(!bolt
            .trajectory
            .approach(&[players[1].position.unwrap()], 85808, 0.015));
        assert!(!crosses_box(
            [0.0, 0.0, 0.0],
            [50.0, 0.0, 0.0],
            [50.0, 35.0, 10.0]
        ));
        assert_ne!(handle_parts(727060), handle_parts(729108));
    }

    #[test]
    fn a_ground_state_transition_remains_unknown() {
        let (events, before) = fixture();
        let mut after = before.clone();
        after[1].ground = Some(false);
        let finding = find(&events, &before, &after, &[], &[(Exit::Leave, bolt())]);
        assert!(matches!(finding.status, Status::Linked));
        let target = finding.target.unwrap();
        assert_eq!(target.on_ground_pre, Some(true));
        assert_eq!(target.on_ground_after, Some(false));
        assert_eq!(target.on_ground_agreement, None);
    }
}
