"""Audit normal Ubersaw contacts and observed Medi Gun charge in full SourceTV exports."""

from __future__ import annotations

import argparse
from bisect import bisect_left, bisect_right
from collections import Counter, defaultdict, deque
from dataclasses import asdict, dataclass, field
import json
from pathlib import Path

from probe_attack_anchor import event_key, nearby_players
from probe_high_velocity import read_rows


BONESAW = 11
UBERSAW_ITEMS = {37, 1003}
UBERSAW_NAMES = {"ubersaw", "ubersaw_festive", "festive_ubersaw"}
GAIN = 0.25
TOLERANCE = 0.008
CAP_TOLERANCE = 0.001
WINDOW_TICKS = 6
WINDOW_PACKETS = 32
SWING_SECONDS = 0.5
PLAYER_CLASSES = {"CTFPlayer", "CTFBonesaw", "CWeaponMedigun"}
TEAM_NAMES = {"Red", "Blue"}
ROUND_BOUNDARIES = {"round_start", "teamplay_round_start", "teamplay_round_active", "teamplay_round_win"}
PLAYER_BOUNDARIES = {
    "player_spawn", "player_death", "player_team", "player_changeclass", "player_disconnect", "player_connect",
}
FIELDS = {
    ("DT_BaseCombatCharacter", "m_hActiveWeapon"): "active",
    ("DT_BaseEntity", "m_hOwnerEntity"): "owner",
    ("DT_BaseCombatWeapon", "m_hOwner"): "weapon_owner",
    ("DT_ScriptCreatedItem", "m_iItemDefinitionIndex"): "item",
    ("DT_TFWeaponMedigunDataNonLocal", "m_flChargeLevel"): "charge",
    ("DT_WeaponMedigun", "m_bChargeRelease"): "release",
    ("DT_WeaponMedigun", "m_bHealing"): "healing",
    ("DT_WeaponMedigun", "m_hHealingTarget"): "target",
}


@dataclass
class Entity:
    kind: str
    identity: tuple[int, int]
    props: dict = field(default_factory=dict)

    @property
    def handle(self):
        return self.identity[0]

    @property
    def owner(self):
        handles = {h for key in ("weapon_owner", "owner")
                   if type(h := self.props.get(key)) is int and 0 < h < 2097151}
        return next(iter(handles)) if len(handles) == 1 else None

    def snapshot(self):
        return Entity(self.kind, self.identity, self.props.copy())


@dataclass(frozen=True)
class Change:
    packet: int
    tick: int
    before: float
    after: float
    release: bool | None
    healing: bool | None
    active: bool
    owner: int
    heal_target: int | None


@dataclass(frozen=True)
class Swing:
    packet: int
    tick: int
    demo_tick: int
    saw: tuple[int, int]
    medigun: tuple[int, int]
    actor: tuple[int, int]
    charge: float
    owner_round: int


def flag(value):
    return bool(value) if value in (0, 1) else None


def resolve(entities, handle, kind):
    if type(handle) is not int or not 0 < handle < 2097151:
        return None
    found = entities.get(handle & 2047)
    return found if found and found.handle == handle and found.kind == kind else None


def props_for_packet(packet):
    classes = {item["id"]: item["name"] for item in packet["server_classes"]}
    identifiers = {}
    animation = {}
    for table in packet["tables"]:
        for prop in table["props"]:
            if field := FIELDS.get((table["name"], prop["name"])):
                identifiers[prop["identifier"]] = field
            if table["name"] == "DT_TEPlayerAnimEvent":
                animation[prop["name"]] = prop["identifier"]
    return classes, identifiers, animation


def observe_entities(message, entities, classes, identifiers, sequence, tick, changes):
    for raw in message["entities"]:
        index = raw["entity_index"]
        kind = classes.get(raw["server_class"])
        action = raw["update_type"]
        visible = raw["in_pvs"] and kind in PLAYER_CLASSES
        if not visible or action != 0:
            entities.pop(index, None)
        if visible and action == 2 and type(raw["serial_number"]) is int:
            entities[index] = Entity(kind, (raw["serial_number"] << 11 | index, sequence))
        live = entities.get(index)
        if live is None or live.kind != kind:
            entities.pop(index, None)
            continue
        charge_before, owner_before = live.props.get("charge"), live.owner
        updated = {field: prop["value"] for prop in raw["props"]
                   if (field := identifiers.get(prop["identifier"]))}
        live.props.update(updated)
        if action == 0 and kind in {"CTFBonesaw", "CWeaponMedigun"} and owner_before != live.owner:
            live.identity = (live.handle, sequence)
            for name in ("charge", "release", "healing", "target"):
                if name not in updated:
                    live.props.pop(name, None)
        charge_after = live.props.get("charge")
        if (kind == "CWeaponMedigun" and tick is not None and charge_before != charge_after
                and valid_charge(charge_before) and valid_charge(charge_after)
                and owner_before == live.owner):
            owner = resolve(entities, owner_before, "CTFPlayer")
            if owner:
                target = resolve(entities, live.props.get("target"), "CTFPlayer")
                changes[live.identity].append(Change(
                    sequence, tick, charge_before, charge_after, flag(live.props.get("release")),
                    flag(live.props.get("healing")), owner.props.get("active") == live.handle, owner.handle,
                    target.handle if target else None,
                ))
    for index in message.get("removed_entities", ()):
        entities.pop(index, None)


def valid_charge(value):
    return type(value) in (int, float) and 0 <= value <= 1


def swing_cues(packet, entities, animation, animation_class, sequence, tick, round_epoch):
    if tick is None or animation_class is None:
        return []
    swings = []
    for msg in packet.get("messages", ()):
        if msg["type"] != "TempEntities":
            continue
        for event in msg["events"]:
            if event["class_id"] != animation_class or event["fire_delay"] != 0:
                continue
            values = {p["identifier"]: p["value"] for p in event["props"]}
            # PLAYERANIMEVENT_ATTACK_PRIMARY is the first SDK animation enum entry.
            if values.get(animation.get("m_iEvent")) != 0:
                continue
            player = resolve(entities, values.get(animation.get("m_hPlayer")), "CTFPlayer")
            if not player:
                continue
            saw = resolve(entities, player.props.get("active"), "CTFBonesaw")
            if not saw or saw.owner != player.handle or saw.props.get("item") not in UBERSAW_ITEMS:
                continue
            guns = [gun for gun in entities.values() if gun.kind == "CWeaponMedigun" and gun.owner == player.handle]
            if len(guns) == 1:
                gun = guns[0]
                charge = gun.props.get("charge")
                if valid_charge(charge) and flag(gun.props.get("release")) is not True:
                    swings.append(Swing(sequence, tick, packet["tick"], saw.identity, gun.identity,
                                        player.identity, charge, round_epoch))
    return swings


def swing_meter_present(swing, entities, round_epoch, *, require_saw=False):
    player = resolve(entities, swing.actor[0], "CTFPlayer")
    gun = resolve(entities, swing.medigun[0], "CWeaponMedigun")
    if (round_epoch != swing.owner_round or not player or player.identity != swing.actor or not gun
            or gun.identity != swing.medigun or gun.owner != player.handle
            or gun.props.get("charge") != swing.charge or flag(gun.props.get("release")) is True):
        return False
    if not require_saw:
        return True
    saw = resolve(entities, player.props.get("active"), "CTFBonesaw")
    return saw is not None and saw.identity == swing.saw and saw.owner == player.handle


def classify(before, steps, *, hit, active_healing=False, deployment=False, overlap=False):
    """Evaluate one isolated contact, or account for an observed no-contact control."""
    if not hit:
        if steps and any(step.after < step.before and step.release for step in steps):
            return "deployment-drain"
        if steps and all(step.healing and step.active and step.heal_target is not None
                         and 0 < step.after - step.before <= 0.025 for step in steps):
            return "ordinary-healing"
        return "no-contact"
    if deployment or any(step.release or step.after < step.before for step in steps):
        return "deployment-or-drain"
    if active_healing or overlap or len(steps) > 1:
        return "ambiguous-competing-evidence"
    if not valid_charge(before):
        return "unobserved-charge"
    if not steps:
        return "at-cap" if before >= 1 - CAP_TOLERANCE else "no-observed-gain"
    step = steps[0]
    if abs(step.before - before) > TOLERANCE or step.healing is True:
        return "ambiguous-competing-evidence"
    expected = min(1, before + GAIN)
    gain = step.after - before
    clipped_to_cap = expected == 1 and step.after >= 1 - CAP_TOLERANCE
    if gain > 0 and (gain > TOLERANCE or clipped_to_cap) and abs(step.after - expected) <= TOLERANCE:
        return "corroborated-gain"
    return "unexplained-change"


def candidate_rows(events):
    return {
        event_key(row): row for row in events
        if row["event_type"] == "player_hurt" and row["tick_namespace"] == "server"
        and type(row["server_tick"]) is int and row["server_tick"] > 0
        and (e := row["event"])["weapon_id"] == BONESAW and e["custom"] == 0 and e["damage_amount"] > 0
        and e["attacker"] > 0 and e["user_id"] > 0 and e["attacker"] != e["user_id"]
    }


def player_lookbacks(export, candidates):
    attackers = nearby_players(export, candidates)
    targets = {key: {**row, "event": {**row["event"], "attacker": row["event"]["user_id"]}}
               for key, row in candidates.items()}
    victims = nearby_players(export, targets)
    return attackers, victims


def lethal_item_evidence(events, candidates):
    deaths = defaultdict(list)
    for row in events:
        if row["event_type"] != "player_death" or row["tick_namespace"] != "server":
            continue
        event = row["event"]
        deaths[row["packet_sequence"], event["attacker"], event["user_id"]].append(row)
    items = {}
    for key, row in candidates.items():
        hurt = row["event"]
        possible = deaths[key[0], hurt["attacker"], hurt["user_id"]]
        if hurt["health"] > 0 or len(possible) != 1:
            continue
        (record,) = possible
        death = record["event"]
        names = {death.get("weapon"), death.get("weapon_logclassname")}
        if (record["server_tick"] == row["server_tick"] and death["weapon_id"] == BONESAW and death.get("custom_kill") == 0
                and death.get("weapon_def_index") in UBERSAW_ITEMS and names & UBERSAW_NAMES):
            items[key] = record
    return items


def raw_death_item(record, messages):
    if record is None:
        return None
    index = record["event_index_in_packet"]
    if type(index) is not int or not 0 <= index < len(messages):
        return None
    message = messages[index]
    if (message["type"] == "GameEvent" and message["event_type"] == "player_death"
            and message["event"] == record["event"]):
        return message["event"]["weapon_def_index"]
    return None


def loadout(key, attackers, victims, entities, identities, round_epoch, death_item):
    if key not in attackers or key not in victims:
        return None
    packet, medic = attackers[key]
    victim_packet, victim = victims[key]
    if (medic["class"] != "medic" or medic["life_state"] != "alive" or medic["health"] <= 0
            or victim["life_state"] != "alive" or victim["health"] <= 0
            or medic["team"] not in TEAM_NAMES or victim["team"] not in TEAM_NAMES or medic["team"] == victim["team"]):
        return None
    player = entities.get(medic["entity_id"])
    opponent = entities.get(victim["entity_id"])
    if not player or not opponent:
        return None
    if (identities.get((packet, medic["entity_id"])) != (player.identity, round_epoch)
            or identities.get((victim_packet, victim["entity_id"])) != (opponent.identity, round_epoch)):
        return None
    saw = resolve(entities, player.props.get("active"), "CTFBonesaw")
    if not saw or saw.owner != player.handle or saw.handle not in medic["weapon_handles"]:
        return None
    item = saw.props.get("item")
    if item is None:
        item = death_item
    if item not in UBERSAW_ITEMS or (death_item is not None and death_item != item):
        return None
    guns = [gun for handle in set(medic["weapon_handles"])
            if (gun := resolve(entities, handle, "CWeaponMedigun")) and gun.owner == player.handle]
    if len(guns) != 1:
        return None
    return player.snapshot(), saw.snapshot(), guns[0].snapshot()


def trace(export, candidates, attackers, victims, death_items, swing_ticks):
    by_packet = defaultdict(list)
    requested = defaultdict(set)
    for key in candidates:
        by_packet[key[0]].append(key)
    for packet, player in [*attackers.values(), *victims.values()]:
        requested[packet].add(player["entity_id"])
    entities = {}
    identities = {}
    changes = defaultdict(list)
    observed = {}
    classes, identifiers, animation = {}, {}, {}
    animation_class = None
    pending = deque()
    swings = []
    last_tick = None
    round_epoch = 0
    for sequence, packet in enumerate(read_rows(export / "packets.ndjson")):
        if packet["type"] == "DataTables":
            classes, identifiers, animation = props_for_packet(packet)
            animation_class = next((cid for cid, name in classes.items() if name == "CTEPlayerAnimEvent"), None)
            entities.clear()
            round_epoch += 1
        messages = packet.get("messages", ())
        tick = next((msg["tick"] for msg in reversed(messages) if msg["type"] == "NetTick"), last_tick)
        if tick is not None and last_tick is not None and tick < last_tick:
            entities.clear()
            round_epoch += 1
        if tick is not None and last_tick is not None and not 0 <= tick - last_tick <= WINDOW_TICKS:
            pending.clear()
        last_tick = tick
        raw_events = [msg for msg in messages if msg["type"] != "TempEntities"]
        targets = by_packet.get(sequence, ())
        raw_items = {key: raw_death_item(death_items.get(key), raw_events) for key in targets}
        pre = {key: loadout(key, attackers, victims, entities, identities, round_epoch, raw_items[key])
               for key in targets}
        new_swings = swing_cues(packet, entities, animation, animation_class, sequence, tick, round_epoch)
        for message in messages:
            if message["type"] == "PacketEntities":
                observe_entities(message, entities, classes, identifiers, sequence, tick, changes)
            kind = message.get("event_type")
            if message["type"] == "GameEvent" and isinstance(kind, str) and kind in ROUND_BOUNDARIES:
                round_epoch += 1
        for key, before in pre.items():
            event_index = key[1]
            if (not 0 <= event_index < len(raw_events)
                    or raw_events[event_index].get("event_type") != "player_hurt"
                    or raw_events[event_index].get("event") != candidates[key]["event"]):
                raise ValueError(f"hurt {key} does not match the raw packet")
            if before and tick == candidates[key]["server_tick"]:
                post = loadout(key, attackers, victims, entities, identities, round_epoch, raw_items[key])
                if post and tuple(e.identity for e in post) == tuple(e.identity for e in before):
                    observed[key] = (*before, post[2], raw_items[key])
        pending = deque(swing for swing in pending if swing_meter_present(swing, entities, round_epoch))
        if tick is not None:
            while pending and pending[0].tick + swing_ticks <= tick:
                swings.append(pending.popleft())
        pending.extend(s for s in new_swings if swing_meter_present(s, entities, round_epoch, require_saw=True))
        for entity in requested.get(sequence, ()):
            if player := entities.get(entity):
                identities[sequence, entity] = (player.identity, round_epoch)
    return observed, changes, swings


def within(ticks, tick, radius=WINDOW_TICKS):
    return ticks[bisect_left(ticks, tick - radius):bisect_right(ticks, tick + radius)]


def crosses_player_boundary(row, prior_packet, boundaries, until_tick, *, victim=False):
    hit_key = event_key(row)
    for boundary in boundaries:
        if boundary["packet_sequence"] <= prior_packet or boundary["server_tick"] > until_tick:
            continue
        if victim:
            if event_key(boundary) > hit_key:
                continue
            if (boundary["packet_sequence"] == hit_key[0] and boundary["event_type"] == "player_death"
                    and row["event"]["health"] <= 0 and boundary["event"]["attacker"] == row["event"]["attacker"]):
                continue
        return True
    return False


def audit_export(export):
    manifest = json.loads((export / "manifest.json").read_bytes())
    if manifest["demo_capture"]["classification"] != "stv" or manifest["parser_reported_incomplete"] is not False:
        raise ValueError("the probe needs a complete SourceTV export")
    interval = manifest.get("server_tick_interval")
    if type(interval) not in (int, float) or not 0 < interval < 1:
        raise ValueError("the export has no valid server tick interval")
    swing_ticks = max(1, round(SWING_SECONDS / interval))
    events = list(read_rows(export / "events.ndjson"))
    candidates = candidate_rows(events)
    attackers, victims = player_lookbacks(export, candidates)
    death_items = lethal_item_evidence(events, candidates)
    observed, changes, swings = trace(export, candidates, attackers, victims, death_items, swing_ticks)
    deployment_ticks = defaultdict(list)
    boundaries = defaultdict(list)
    round_ticks = []
    bonesaw_ticks = defaultdict(list)
    for row in events:
        if row["tick_namespace"] != "server" or type(row["server_tick"]) is not int:
            continue
        tick, body, kind = row["server_tick"], row["event"], row["event_type"]
        if not isinstance(kind, str):
            continue
        if kind == "player_chargedeployed":
            deployment_ticks[body["user_id"]].append(tick)
        if kind in ROUND_BOUNDARIES:
            round_ticks.append(tick)
        if kind in PLAYER_BOUNDARIES:
            boundaries[body.get("user_id")].append(row)
    for row in candidates.values():
        bonesaw_ticks[row["event"]["attacker"]].append(row["server_tick"])
    for mapping in (deployment_ticks, bonesaw_ticks):
        for ticks in mapping.values():
            ticks.sort()
    round_ticks.sort()
    findings = []
    for key, (player, saw, medigun, post, death_item) in sorted(observed.items()):
        row = candidates[key]
        actor, tick = row["event"]["attacker"], row["server_tick"]
        history = changes[medigun.identity]
        selected = [s for s in history if key[0] <= s.packet <= key[0] + WINDOW_PACKETS and 0 <= s.tick - tick <= WINDOW_TICKS]
        victim = row["event"]["user_id"]
        blocked = (
            crosses_player_boundary(row, attackers[key][0], boundaries[actor], tick + WINDOW_TICKS)
            or crosses_player_boundary(row, victims[key][0], boundaries[victim], tick, victim=True)
            or any(t >= tick for t in within(round_ticks, tick))
        )
        before = medigun.props.get("charge")
        earlier_change = any(s.tick == tick and s.packet < key[0] for s in history)
        status = classify(
            before, selected, hit=True,
            active_healing=any(flag(w.props.get("healing")) is True for w in (medigun, post)),
            deployment=any(flag(w.props.get("release")) is True for w in (medigun, post))
            or bool(within(deployment_ticks[actor], tick)),
            overlap=len(within(bonesaw_ticks[actor], tick)) != 1 or bool(blocked)
            or earlier_change or any(s.owner != player.handle for s in selected),
        )
        equipped = saw.props.get("item")
        findings.append({
            "packet_sequence": key[0], "event_index_in_packet": key[1], "demo_tick": row["demo_tick"],
            "server_tick": tick, "attacker": actor, "victim": row["event"]["user_id"],
            "victim_survived_hit": row["event"]["health"] > 0,
            "item_definition": equipped if equipped is not None else death_item,
            "item_evidence": "equipped_weapon" if equipped is not None else "same_packet_death",
            "medigun_item_definition": medigun.props.get("item"), "charge_before": before,
            "charge_after": selected[-1].after if selected else None, "changes": [asdict(s) for s in selected],
            "status": status,
        })
    all_contacts = sorted(row["server_tick"] for row in candidates.values())
    all_saw_hurts = sorted(row["server_tick"] for row in events
                           if row["event_type"] == "player_hurt" and row["tick_namespace"] == "server"
                           and type(row["server_tick"]) is int and row["event"]["weapon_id"] == BONESAW)
    controls = {}
    control_counts = Counter()
    for steps in changes.values():
        for step in steps:
            if within(all_contacts, step.tick):
                continue
            status = classify(step.before, [step], hit=False)
            if status != "no-contact":
                control_counts[status] += 1
                controls.setdefault(status, asdict(step))
    for swing in swings:
        if bisect_right(all_saw_hurts, swing.tick + swing_ticks) != bisect_left(all_saw_hurts, swing.tick - 1):
            continue
        if any(swing.tick <= step.tick <= swing.tick + swing_ticks for step in changes[swing.medigun]):
            continue
        status = "swing-without-observed-player-damage"
        control_counts[status] += 1
        controls.setdefault(status, {"demo_tick": swing.demo_tick, "server_tick": swing.tick,
                                     "charge": swing.charge, "window_ticks": swing_ticks})
    return {"potential_bonesaw_hits": len(candidates), "identified_ubersaw_hits": len(findings),
            "counts": Counter(hit["status"] for hit in findings), "hits": findings,
            "control_counts": control_counts, "control_examples": controls}


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    args = parser.parse_args()
    print(json.dumps(audit_export(args.export), indent=2))


if __name__ == "__main__":
    main()
