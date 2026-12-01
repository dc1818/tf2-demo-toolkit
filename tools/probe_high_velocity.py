"""Offline A01 audit for chosen death events in a Demo Toolkit export."""

from __future__ import annotations

import argparse
from collections import defaultdict, deque
from dataclasses import asdict, dataclass, replace
import json
import math
from pathlib import Path

try:
    import ujson as decoder
except ImportError:
    decoder = json

Vector = tuple[float, float, float]
USER_BOUNDARIES = {
    "player_spawn", "player_death", "player_teleported", "player_team",
    "player_changeclass", "player_connect", "player_disconnect",
}
ROUND_BOUNDARIES = {"teamplay_round_start", "teamplay_round_active", "teamplay_round_win"}
AXIS_NAMES = {f"m_vecVelocity[{axis}]": axis for axis in range(3)}
ORIGIN_TABLES = {"DT_TFLocalPlayerExclusive", "DT_TFNonLocalPlayerExclusive"}
ORIGIN_NAMES = {"m_vecOrigin": 0, "m_vecOrigin[2]": 1}


@dataclass(frozen=True)
class Axis:
    tick: int
    packet: int
    value: float


@dataclass(frozen=True)
class Origin:
    tick: int
    packet: int
    value: tuple[float, ...]


@dataclass(frozen=True)
class Sample:
    tick: int
    packet: int
    entity: int
    segment_packet: int
    position: Vector
    axes: tuple[Axis | None, Axis | None, Axis | None] = (None, None, None)
    origins: tuple[Origin | None, Origin | None] = (None, None)


@dataclass(frozen=True)
class Window:
    status: str
    offset_ticks: int = 0
    minimum_speed: float | None = None
    maximum_speed: float | None = None
    comparisons: int = 0
    agreements: int = 0
    conflicts: int = 0
    retained_comparisons: int = 0
    untimed_steps: int = 0
    lookback_boundary_ticks: int | None = None


def read_rows(path: Path):
    with path.open("rb") as source:
        for line in source:
            if line.strip():
                yield decoder.loads(line)


def vector(value) -> Vector | None:
    if not isinstance(value, list) or len(value) != 3:
        return None
    if not all(isinstance(component, (int, float)) and math.isfinite(component) for component in value):
        return None
    return tuple(value)


def chosen_deaths(export: Path, keys: set[tuple[int, int]]):
    actions = []
    deaths = {}
    for row in read_rows(export / "events.ndjson"):
        kind = row["event_type"]
        key = (row["packet_sequence"], row["event_index_in_packet"])
        if kind in USER_BOUNDARIES or kind in ROUND_BOUNDARIES or key in keys:
            actions.append(row)
        if key not in keys:
            continue
        event = row["event"]
        if (
            kind != "player_death"
            or row.get("tick_namespace") != "server"
            or type(row.get("server_tick")) is not int
            or event["attacker"] <= 0
            or event["user_id"] <= 0
            or event["attacker"] == event["user_id"]
        ):
            raise ValueError(f"target {key} is not a credited death with a server tick")
        if key in deaths:
            raise ValueError(f"duplicate target death {key}")
        deaths[key] = row
    if keys != deaths.keys():
        raise ValueError(f"missing target deaths: {sorted(keys - deaths.keys())}")
    actions.sort(key=lambda row: (row["packet_sequence"], row["event_index_in_packet"]))
    return actions, deaths


def position_history(export: Path, actions, deaths):
    tracked_users = {row["event"]["attacker"] for row in deaths.values()}
    histories = defaultdict(lambda: deque(maxlen=48))
    latest = {}
    entity_users = {}
    snapshots = {}
    action_index = 0

    def reset(user):
        histories.pop(user, None)
        latest.pop(user, None)

    def apply_actions(up_to_packet):
        nonlocal action_index
        boundary_users = set()
        while action_index < len(actions) and actions[action_index]["packet_sequence"] <= up_to_packet:
            event = actions[action_index]
            action_index += 1
            key = (event["packet_sequence"], event["event_index_in_packet"])
            # The state export describes a packet after applying its messages.
            if key in deaths:
                user = event["event"]["attacker"]
                snapshots[key] = [
                    sample for sample in histories.get(user, ())
                    if sample.tick < event["server_tick"]
                ]
            if event["event_type"] in ROUND_BOUNDARIES:
                histories.clear()
                latest.clear()
                if key[0] == up_to_packet:
                    boundary_users.update(tracked_users)
            else:
                user = event["event"].get("user_id")
                reset(user)
                if key[0] == up_to_packet and user in tracked_users:
                    boundary_users.add(user)
        return boundary_users

    previous_packet = -1
    for row in read_rows(export / "state_samples.ndjson"):
        packet = row["packet_sequence"]
        if packet <= previous_packet:
            raise ValueError("state samples are out of packet order")
        previous_packet = packet
        boundary_users = apply_actions(packet)
        if len(snapshots) == len(deaths):
            break
        for entity in row["removed_players"]:
            reset(entity_users.pop(entity, None))
        tick = row.get("server_tick")
        for player in row["players"]:
            entity, user = player["entity_id"], player["user_id"]
            old_user = entity_users.get(entity)
            if old_user is not None and old_user != user:
                reset(old_user)
            entity_users[entity] = user
            # Packet-final state can retain coordinates from messages before
            # a lifecycle event in this packet. Wait for fresh observations.
            if user not in tracked_users or user in boundary_users:
                continue
            position = vector(player.get("position"))
            if (
                type(tick) is not int or row.get("tick_namespace") != "server"
                or not player.get("in_pvs") or player.get("life_state") != "alive"
                or player.get("health", 0) <= 0 or position is None
            ):
                reset(user)
                continue
            previous = latest.get(user)
            if previous and (previous.entity != entity or not 0 <= tick - previous.tick <= 6):
                reset(user)
                previous = None
            segment = previous.segment_packet if previous else packet
            sample = Sample(tick, packet, entity, segment, position)
            latest[user] = sample
            if previous is None or previous.position != position:
                if histories[user] and histories[user][-1].tick == tick:
                    histories[user].pop()
                histories[user].append(sample)
    if len(snapshots) < len(deaths):
        apply_actions(max(key[0] for key in deaths))
    return snapshots


def with_velocity(export: Path, histories):
    targets = defaultdict(set)
    for samples in histories.values():
        for sample in samples:
            targets[sample.packet].add(sample.entity)
    if not targets:
        return histories

    relevant_entities = set().union(*targets.values())
    observations = defaultdict(dict)
    origins = defaultdict(dict)
    raw_boundary = defaultdict(int)

    def reset_entity(entity: int, packet: int):
        observations.pop(entity, None)
        origins.pop(entity, None)
        raw_boundary[entity] = packet
    joined = {}
    player_class = None
    velocity_fields, origin_fields = {}, {}
    current_tick = None
    last_packet = max(targets)
    for packet, row in enumerate(read_rows(export / "packets.ndjson")):
        if packet > last_packet:
            break
        if row["type"] == "DataTables":
            player_class = next((entry["id"] for entry in row["server_classes"] if entry["name"] == "CTFPlayer"), None)
            velocity_fields = {
                field["identifier"]: AXIS_NAMES[field["name"]]
                for table in row["tables"] if table["name"] == "DT_LocalPlayerExclusive"
                for field in table["props"] if field["name"] in AXIS_NAMES
            }
            origin_fields = {
                field["identifier"]: ORIGIN_NAMES[field["name"]]
                for table in row["tables"] if table["name"] in ORIGIN_TABLES
                for field in table["props"] if field["name"] in ORIGIN_NAMES
            }
            for entity in relevant_entities:
                reset_entity(entity, packet)
        messages = row.get("messages", ())
        tick = next((message["tick"] for message in messages if message["type"] == "NetTick"), current_tick)
        if tick is not None and current_tick is not None and tick < current_tick:
            for entity in relevant_entities:
                reset_entity(entity, packet)
        current_tick = tick
        for message in messages:
            if message["type"] != "PacketEntities":
                continue
            for entity in message["entities"]:
                index = entity["entity_index"]
                if index not in relevant_entities:
                    continue
                if entity["server_class"] != player_class or not entity["in_pvs"] or entity["update_type"] != 0:
                    reset_entity(index, packet)
                if entity["server_class"] != player_class or not entity["in_pvs"] or current_tick is None:
                    continue
                # PacketEntity.props is the explicit wire delta. Never read the
                # reconstructed entry baseline, which may contain unseen axes.
                for prop in entity["props"]:
                    axis = velocity_fields.get(prop["identifier"])
                    part = origin_fields.get(prop["identifier"])
                    value = prop["value"]
                    if axis is not None and isinstance(value, (int, float)) and math.isfinite(value):
                        observations[index][axis] = Axis(current_tick, packet, value)
                    if part is not None:
                        if part == 0 and isinstance(value, dict):
                            coords = (value.get("x"), value.get("y"))
                        elif part == 1:
                            coords = (value,)
                        else:
                            continue
                        if all(isinstance(v, (int, float)) and math.isfinite(v) for v in coords):
                            origins[index][part] = Origin(current_tick, packet, coords)
            for index in message.get("removed_entities", ()):
                if index in relevant_entities:
                    reset_entity(index, packet)
        for entity in targets.get(packet, ()):
            joined[packet, entity] = (
                current_tick, raw_boundary[entity], observations[entity].copy(), origins[entity].copy(),
            )
    if player_class is None:
        raise ValueError("the packet stream has no CTFPlayer data table")

    results = {}
    for key, samples in histories.items():
        results[key] = []
        for sample in samples:
            tick, boundary, fields, parts = joined.get((sample.packet, sample.entity), (None, 0, {}, {}))
            segment = max(sample.segment_packet, boundary)
            axes = tuple(
                axis if tick == sample.tick and axis is not None and axis.packet >= segment else None
                for axis in (fields.get(0), fields.get(1), fields.get(2))
            )
            position_parts = (sample.position[:2], sample.position[2:])
            stamps = tuple(
                origin if tick == sample.tick and origin is not None and origin.packet >= segment
                and all(abs(actual - wire) <= 0.02 for actual, wire in zip(position_parts[i], origin.value))
                else None
                for i, origin in enumerate((parts.get(0), parts.get(1)))
            )
            results[key].append(replace(sample, segment_packet=segment, axes=axes, origins=stamps))
    return results


def displacement(left: Sample, right: Sample, seconds: float) -> Vector:
    elapsed = (right.tick - left.tick) * seconds
    return tuple((end - start) / elapsed for start, end in zip(left.position, right.position))


def continuous_tail(samples: list[Sample]) -> list[Sample]:
    result = []
    for sample in samples:
        if result and (
            sample.entity != result[-1].entity or sample.segment_packet != result[-1].segment_packet
            or not 1 <= sample.tick - result[-1].tick <= 4
        ):
            result.clear()
        result.append(sample)
    return result


def comparison(point: Sample, step: Vector, allow_retained: bool):
    if any(axis is None for axis in point.axes):
        return None
    ages = [point.tick - axis.tick for axis in point.axes]
    if min(ages) < 0 or min(ages) > 6 or max(ages) > (24 if allow_retained else 12):
        return None
    if any(not point.segment_packet <= axis.packet <= point.packet for axis in point.axes):
        return None
    velocity = tuple(axis.value for axis in point.axes)
    speed = math.hypot(*step)
    direct_speed = math.hypot(*velocity)
    dot = sum(a * b for a, b in zip(velocity, step))
    aligned = bool(speed and direct_speed) and dot >= 0.8 * speed * direct_speed
    agrees = aligned and abs(direct_speed - speed) <= max(100.0, speed * 0.25)
    retained = max(ages) > 12
    if retained:
        agrees = agrees and all(
            abs(v - d) <= max(60.0, abs(d) * 0.25) for v, d in zip(velocity, step)
        )
    conflict = math.dist(velocity, step) > max(180.0, direct_speed * 0.5)
    return tuple(axis.packet for axis in point.axes), agrees, conflict, retained


def origin_timed(left: Sample, right: Sample) -> bool:
    for before, after in zip(left.origins, right.origins):
        if before is None or after is None:
            return False
        age_before, age_after = left.tick - before.tick, right.tick - after.tick
        if min(age_before, age_after) < 0:
            return False
        if before.value == after.value:
            if max(age_before, age_after) > 24:
                return False
        elif max(age_before, age_after) > 1 or before.tick >= after.tick:
            return False
    return True


def audit_window(samples, target_tick: int, seconds: float, speed_floor: float, allow_retained: bool) -> Window:
    window = [sample for sample in samples if 0 < target_tick - sample.tick <= 12]
    if len(window) < 4 or target_tick - window[-1].tick > 6 or window[-1].tick - window[0].tick < 6:
        return Window("unknown-continuity")

    speeds_all = [math.hypot(*displacement(a, b, seconds)) for a, b in zip(window, window[1:])]
    if max(speeds_all) > 1800:
        return Window("unknown-discontinuity")
    start = len(window) - 4
    while start > 0 and window[-1].tick - window[start].tick < 6:
        start -= 1
    trailing = window[start:]
    steps = [displacement(a, b, seconds) for a, b in zip(trailing, trailing[1:])]
    speeds = [math.hypot(*step) for step in steps]
    minimum, maximum = min(speeds), max(speeds)
    distinct = set()
    comparisons = agreements = conflicts = retained = 0
    for point, step in zip(trailing[1:], steps):
        evidence = comparison(point, step, allow_retained)
        if evidence is None:
            continue
        signature, agrees, conflict, used_retained = evidence
        conflicts += conflict
        if signature in distinct:
            continue
        distinct.add(signature)
        comparisons += 1
        agreements += agrees
        retained += used_retained

    untimed = sum(not origin_timed(a, b) for a, b in zip(trailing, trailing[1:])) if allow_retained else 0
    detail = dict(minimum_speed=round(minimum, 1), maximum_speed=round(maximum, 1),
                  comparisons=comparisons, agreements=agreements, conflicts=conflicts,
                  retained_comparisons=retained, untimed_steps=untimed)
    if minimum < speed_floor:
        return Window("below-cutoff", **detail)
    path = sum(math.dist(a.position, b.position) for a, b in zip(trailing, trailing[1:]))
    if math.dist(trailing[0].position, trailing[-1].position) < path * 0.8:
        return Window("unknown-direction", **detail)
    if untimed:
        return Window("unknown-origin-timing", **detail)
    if (allow_retained and conflicts) or agreements < comparisons:
        return Window("velocity-disagreement", **detail)
    return Window("corroborated" if agreements >= 2 else "position-only", **detail)


def evaluate(samples: list[Sample], death_tick: int, death_packet: int, seconds: float, speed_floor=600.0):
    tail = continuous_tail([
        sample for sample in samples
        if sample.packet < death_packet and sample.tick < death_tick
    ])
    if not tail or not 0 < death_tick - tail[-1].tick <= 6:
        empty = Window("unknown-continuity")
        return {"exact": empty, "lookback": empty, "retained_axes": empty}
    exact = audit_window(tail, death_tick, seconds, speed_floor, False)
    restored = audit_window(tail, death_tick, seconds, speed_floor, True)
    short_limit = int(0.180 / seconds + 1e-5)

    last_discontinuity = None
    for left, right in zip(tail, tail[1:]):
        if death_tick - right.tick > short_limit:
            continue
        step = displacement(left, right, seconds)
        evidence = comparison(right, step, True)
        if math.hypot(*step) > 1800 or (evidence is not None and evidence[2]):
            last_discontinuity = right.tick

    def look_back(initial: Window, use_retained: bool) -> Window:
        if initial.status == "corroborated":
            return initial
        for offset in range(1, short_limit + 1):
            endpoint = death_tick - offset
            if use_retained and last_discontinuity is not None and endpoint <= last_discontinuity:
                return replace(initial, lookback_boundary_ticks=death_tick - last_discontinuity)
            result = audit_window(tail, endpoint, seconds, speed_floor, use_retained)
            if result.status == "corroborated":
                return replace(result, offset_ticks=offset)
        return initial

    return {"exact": exact, "lookback": look_back(exact, False), "retained_axes": look_back(restored, True)}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    parser.add_argument("targets", type=Path, help="JSON list of packet_sequence and event_index_in_packet pairs")
    parser.add_argument("--speed", type=float, default=600.0, help="offline speed cutoff in game units per second")
    args = parser.parse_args()
    if not math.isfinite(args.speed) or args.speed <= 0:
        parser.error("--speed must be finite and positive")

    manifest = json.loads((args.export / "manifest.json").read_bytes())
    seconds = manifest["server_tick_interval"]
    if not isinstance(seconds, (int, float)) or not math.isfinite(seconds) or not 0.001 <= seconds <= 0.1:
        parser.error("export must provide a valid server tick interval")
    targets = json.loads(args.targets.read_bytes())
    keys = {(row["packet_sequence"], row["event_index_in_packet"]) for row in targets}
    if not keys or len(keys) != len(targets):
        parser.error("targets must contain unique packet and event keys")
    actions, deaths = chosen_deaths(args.export, keys)
    histories = with_velocity(args.export, position_history(args.export, actions, deaths))
    report = []
    for key, event in sorted(deaths.items()):
        reviewed = evaluate(histories[key], event["server_tick"], key[0], seconds, args.speed)
        report.append({
            "packet_sequence": key[0], "event_index_in_packet": key[1],
            "demo_tick": event["demo_tick"], "server_tick": event["server_tick"],
            **{variant: asdict(window) for variant, window in reviewed.items()},
        })
    print(json.dumps(report, indent=2))


if __name__ == "__main__":
    main()
