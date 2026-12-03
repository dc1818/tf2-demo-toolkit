"""Inspect attack timing cues for selected TF2 deaths in an existing export."""

import argparse
from bisect import bisect_left
from collections import defaultdict
from dataclasses import dataclass, field
import json
from pathlib import Path
import re

from probe_high_velocity import chosen_deaths, read_rows


PACKET_SEQUENCE = re.compile(rb'"packet_sequence":\s*(\d+)')
FIRE_BULLETS = "DT_TEFireBullets"
ROUND_START_EVENTS = ("round_start", "teamplay_round_start")
PROJECTILE_FIELDS = {"m_hThrower", "m_hLauncher", "m_hOriginalLauncher"}
PLAYER_LOOKBACK_PACKETS = 96
PLAYER_LOOKBACK_TICKS = 6
NETWORK_HANDLE_BITS = 11
INVALID_HANDLE = (1 << 21) - 1


@dataclass
class Observation:
    class_name: str
    serial: int
    packet: int
    tick: int | None
    fields: dict = field(default_factory=dict)


def event_key(row):
    return row["packet_sequence"], row["event_index_in_packet"]


def nearby_players(export, deaths):
    """Get recent player mappings from strictly earlier, completed packets."""
    sequences = sorted({key[0] for key in deaths})
    by_packet = defaultdict(dict)
    with (export / "state_samples.ndjson").open("rb") as source:
        for line in source:
            sequence = int(PACKET_SEQUENCE.search(line, 0, 160)[1])
            slot = bisect_left(sequences, sequence + 1)
            if slot == len(sequences):
                break
            if sequences[slot] - sequence > PLAYER_LOOKBACK_PACKETS:
                continue
            row = json.loads(line)
            while slot < len(sequences) and sequences[slot] - sequence <= PLAYER_LOOKBACK_PACKETS:
                players = by_packet[sequences[slot]]
                for index in row["removed_players"]:
                    players.pop(index, None)
                for player in row["players"]:
                    players[player["entity_id"]] = (row.get("server_tick"), sequence, player)
                slot += 1
    result = {}
    for key, death in deaths.items():
        candidates = [(sequence, player) for tick, sequence, player in by_packet[key[0]].values()
                      if tick is not None and 0 < death["server_tick"] - tick <= PLAYER_LOOKBACK_TICKS
                      and player.get("in_pvs") is True and player.get("user_id") == death["event"]["attacker"]]
        if len(candidates) == 1:
            result[key] = candidates[0]
    return result


def bullet_effects(messages, bullet_class, bullet_fields):
    """Collect explicit fields and flag packets too ambiguous for a unique cue."""
    found = defaultdict(int)
    effect_count = 0
    ambiguous = False
    for temp in messages:
        if temp["type"] != "TempEntities":
            continue
        ambiguous |= not temp["events"]
        for row in temp["events"]:
            if row["class_id"] != bullet_class:
                continue
            effect_count += 1
            if row["fire_delay"] != 0:
                ambiguous = True
                continue
            fields = {bullet_fields.get(p["identifier"]): p["value"] for p in row["props"]}
            player, weapon = fields.get("m_iPlayer"), fields.get("m_iWeaponID")
            if type(player) is int and player >= 0 and type(weapon) is int and weapon > 0:
                found[(player + 1, weapon)] += 1
            else:
                ambiguous = True
    return found, ambiguous or effect_count > 1


def snapshot_at_deaths(export, deaths, players):
    by_packet = defaultdict(dict)
    for sequence, index in deaths:
        by_packet[sequence][index] = deaths[sequence, index]
    limit = max(by_packet)
    inflictors = {d["event"]["inflictor_ent_index"] for d in deaths.values()}
    sample_packets = defaultdict(set)
    for sample_sequence, player in players.values():
        sample_packets[sample_sequence].add(player["entity_id"])
    player_indices = set().union(*sample_packets.values())
    props, classes, live, serials = {}, {}, {}, {}
    sample_epochs = {}
    bullet_class, bullet_fields, current_tick = None, {}, None
    round_epoch = 0
    found = {}
    for sequence, packet in enumerate(read_rows(export / "packets.ndjson")):
        if sequence > limit:
            break
        if packet["type"] == "DataTables":
            classes = {entry["id"]: (entry["name"], entry["data_table"]) for entry in packet["server_classes"]}
            bullet_class = next((entry["id"] for entry in packet["server_classes"]
                                 if entry["data_table"] == FIRE_BULLETS), None)
            bullet_fields = {prop["identifier"]: prop["name"] for table in packet["tables"]
                             if table["name"] == FIRE_BULLETS for prop in table["props"]}
            props = {prop["identifier"]: (table["name"], prop["name"]) for table in packet["tables"]
                     for prop in table["props"] if prop["name"] in PROJECTILE_FIELDS
                     or (table["name"] == "DT_TFProjectile_Pipebomb" and prop["name"] == "m_iType")}
            live.clear()
            serials.clear()
        messages = packet.get("messages", ())
        tick = next((m["tick"] for m in reversed(messages) if m["type"] == "NetTick"), current_tick)
        if tick is not None and current_tick is not None and tick < current_tick:
            live.clear()
            serials.clear()
        current_tick = tick
        targets = by_packet.get(sequence, {})
        bullets, ambiguous_bullets = bullet_effects(messages, bullet_class, bullet_fields) if targets else ({}, False)
        event_index = -1
        for message in messages:
            kind = message["type"]
            if kind == "TempEntities":
                continue
            event_index += 1
            if kind == "GameEvent" and message["event_type"] in ROUND_START_EVENTS:
                live.clear()
                round_epoch += 1
            if kind == "PacketEntities":
                for entity in message["entities"]:
                    index = entity["entity_index"]
                    if index not in inflictors and index not in player_indices:
                        continue
                    action = entity["update_type"]
                    class_name, table_name = classes.get(entity["server_class"], ("", ""))
                    if action != 0 or not entity["in_pvs"]:
                        live.pop(index, None)
                        serials.pop(index, None)
                    if class_name != "CTFPlayer":
                        serials.pop(index, None)
                    if action == 2 and entity["in_pvs"] and entity["serial_number"] is not None:
                        if class_name == "CTFPlayer":
                            serials[index] = entity["serial_number"], sequence
                        elif index in inflictors and table_name.startswith("DT_TFProjectile_"):
                            live[index] = Observation(class_name, entity["serial_number"], sequence, tick)
                    if index in live and entity["in_pvs"]:
                        current = live[index]
                        if current.class_name != class_name:
                            live.pop(index)
                            continue
                        for prop in entity["props"]:
                            handle = props.get(prop["identifier"])
                            if handle and type(prop["value"]) is int:
                                current.fields[handle] = prop["value"]
                for index in message.get("removed_entities", ()):
                    serials.pop(index, None)
                    live.pop(index, None)
            if event_index not in targets:
                continue
            key = sequence, event_index
            death = targets[event_index]
            event = death["event"]
            if kind != "GameEvent" or message["event_type"] != "player_death" or message["event"] != event:
                raise ValueError(f"death {key} does not match the raw packet")
            index = event["inflictor_ent_index"]
            sample_sequence, player = players.get(key, (None, None))
            player_index = player["entity_id"] if player else None
            epoch = serials.get(player_index)
            if epoch is None or (round_epoch, epoch) != sample_epochs.get((sample_sequence, player_index)):
                player, player_index = None, None
            found[key] = {
                "player_entity_observed": player is not None,
                "player_entity": player_index,
                "attacker_is_inflictor": player_index == index if player else None,
                "bullet_effects": bullets.get((player_index, event["weapon_id"]), 0),
                "any_bullet_effects_in_packet": sum(bullets.values()),
                "ambiguous_bullet_packet": ambiguous_bullets,
                "projectile": projectile_evidence(live.get(index),
                                                  player, epoch[0] if player else None, death["server_tick"]),
            }
        for index in sample_packets.get(sequence, ()):
            sample_epochs[sequence, index] = round_epoch, serials.get(index)
    if found.keys() != deaths.keys():
        raise ValueError("raw packet stream is missing selected death messages")
    return found


def projectile_evidence(observation, player, player_serial, death_tick):
    if observation is None:
        return None
    launchers = {handle for (_, name), handle in observation.fields.items()
                 if name in ("m_hLauncher", "m_hOriginalLauncher") and 0 < handle < INVALID_HANDLE}
    attack_weapons = set(player["weapon_handles"]) if player else set()
    thrower = observation.fields.get(("DT_BaseGrenade", "m_hThrower"))
    player_handle = (player_serial << NETWORK_HANDLE_BITS) | player["entity_id"] if player else None
    return {
        "class": observation.class_name,
        "serial": observation.serial,
        "entry_packet": observation.packet,
        "ticks_since_observed_entry": None if observation.tick is None else death_tick - observation.tick,
        "explicit_pipe_mode": observation.fields.get(("DT_TFProjectile_Pipebomb", "m_iType")),
        "launcher_matches_attacker_inventory": bool(launchers & attack_weapons),
        "thrower_matches_attacker_handle": thrower == player_handle if thrower is not None and player_handle is not None else None,
    }


def audit(export, targets):
    keys = {event_key(row) for row in targets}
    if not keys or len(keys) != len(targets):
        raise ValueError("targets must contain unique packet and event keys")
    _, deaths = chosen_deaths(export, keys)
    players = nearby_players(export, deaths)
    raw = snapshot_at_deaths(export, deaths, players)
    game_events = defaultdict(list)
    explosion_effects = defaultdict(list)
    for row in read_rows(export / "events.ndjson"):
        game_events[row["packet_sequence"]].append(row)
    for row in read_rows(export / "rocket_explosions.ndjson"):
        explosion_effects[row["packet_sequence"]].append(row)
    results = []
    for key, death in sorted(deaths.items()):
        event = death["event"]
        details = raw[key]
        player_index = details.pop("player_entity")
        packet_events = game_events[key[0]]
        hurts = sum(row["event_type"] == "player_hurt" and row["event"]["health"] <= 0
                    and all(row["event"][name] == event[name] for name in ("attacker", "user_id", "weapon_id"))
                    for row in packet_events)
        detonation = sum(row["event_type"] == "demoman_det_stickies" and player_index is not None
                         and row["event"]["player"] == player_index for row in packet_events)
        effects = sum(effect["weapon_id"] == event["weapon_id"] and effect["weapon_def_index"] == event["weapon_def_index"]
                      for effect in explosion_effects[key[0]])
        results.append({
            "packet_sequence": key[0], "event_index_in_packet": key[1], "demo_tick": death["demo_tick"],
            "weapon": event["weapon"], "lethal_hurt_matches": hurts,
            "attacker_sticky_triggers": detonation, "weapon_matched_explosion_effects": effects, **details,
        })
    return results


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("export", type=Path)
    parser.add_argument("targets", type=Path, help="JSON list of packet_sequence and event_index_in_packet pairs")
    args = parser.parse_args()
    results = audit(args.export, json.loads(args.targets.read_bytes()))
    print(json.dumps(results, indent=2))


if __name__ == "__main__":
    main()
