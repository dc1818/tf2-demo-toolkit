"""Offline STV evidence only. Run with Python 3.10+ and full export directories.

Emits JSON lines for environmental credits and named or slot-adjacent reflect
deaths. A07 thresholds are exploratory. No map geometry or causal proof.
A19 supports explicit rocket ownership changes only. Other cases stay unknown.
"""
import argparse
from collections import defaultdict
import json
import math
from pathlib import Path
import re


def order(row):
    return row["packet_sequence"], row["event_index_in_packet"]


def one(items):
    values = list(items)
    return values[0] if len(values) == 1 else None


def before(samples, row, user):
    # State rows are sparse per player, even on SourceTV. Never look ahead.
    for age in range(1, 16):
        players = samples.get(row["packet_sequence"] - age, [])
        found = [p for p in players if p["user_id"] == user]
        if found:
            return one(found)
    return None


def pit(env, events, samples, interval, evidence):
    # The environmental event uses entity slots, the death uses user IDs.
    slots = env["event"]
    packet = env["packet_sequence"]
    same = [r for r in events if r["packet_sequence"] == packet]
    kill = one(r for r in same if r["event_type"] == "entity_killed"
               and r["event"]["ent_index_killed"] == slots["victim"]
               and r["event"]["ent_index_attacker"] == slots["killer"])
    death = one(r for r in same if r["event_type"] == "player_death"
                and r["event"]["victim_ent_index"] == slots["victim"])
    if not kill or not death or death["event"]["weapon"] != "world":
        return "ambiguous_world_credit"
    victim, actor = death["event"]["user_id"], death["event"]["attacker"]
    evidence.update(victim=victim, actor=actor, slots=slots)
    pushes = [r for r in events if r["event_type"] == "object_deflected"
              and r["event"]["weapon_id"] == 0 and r["event"]["owner_id"] == victim
              and order(r) < order(death)
              and 0 <= (env["server_tick"] - r["server_tick"]) * interval <= 7]
    if not pushes:
        return "no_recent_player_push"
    push = pushes[-1]
    evidence.update(push_tick=push["demo_tick"])
    if push["event"]["user_id"] != actor or push["event"]["object_ent_index"] != slots["victim"]:
        return "latest_push_mismatch"
    terminal = []
    for r in events:
        if not push["packet_sequence"] <= r["packet_sequence"] <= packet or order(r) >= order(death):
            continue
        kind, data = r["event_type"], r["event"]
        if kind.startswith("teamplay_round_") or (
            kind in {"player_spawn", "player_disconnect", "player_team", "player_death"}
            and data["user_id"] in (victim, actor)
        ):
            return "life_or_round_boundary"
        if kind == "player_hurt" and data["user_id"] == victim:
            if data["attacker"] and data["damage_amount"] > 0:
                return "competing_damage"
            if not data["attacker"] and data["health"] == 0 and r["packet_sequence"] == packet:
                terminal.append(data["damage_amount"])
    if len(terminal) != 1:
        return "missing_or_ambiguous_terminal_damage"
    a, v, end = before(samples, push, actor), before(samples, push, victim), before(samples, death, victim)
    if not all(p and p["in_pvs"] and p["life_state"] == "alive" for p in [a, v, end]):
        return "missing_live_state"
    if (a["class"] != "pyro" or {a["team"], v["team"]} != {"Red", "Blue"}
            or a["entity_id"] != slots["killer"] or v["entity_id"] != slots["victim"]
            or end["entity_id"] != slots["victim"] or end["team"] != v["team"]):
        return "actor_mismatch"
    drop = v["position"][2] - end["position"][2]
    evidence.update(drop=drop, world_damage=terminal[0])
    if math.isfinite(drop) and drop >= 300 and terminal[0] >= 2000:
        return "probable_pit"
    return "weak_fall_evidence"


def changes(folder, slots):
    # Full exports use compact JSON. Select relevant entities before decoding
    # large packet bodies. Packet tick is demo_tick, NOT packet_sequence.
    result = defaultdict(list)
    if not slots:
        return result
    token = re.compile(rb'"entity_index"\s*:\s*(?:' + b"|".join(str(i).encode() for i in slots) + rb')\b')
    names, classes = {}, {}
    with (folder / "packets.ndjson").open("rb") as stream:
        for line in stream:
            if b'"DataTables"' in line:
                table = json.loads(line)
                if table["type"] == "DataTables":
                    classes = {c["id"]: c["name"] for c in table["server_classes"]}
                    names = {p["identifier"]: p["name"] for t in table["tables"] for p in t["props"]}
            if not token.search(line):
                continue
            packet = json.loads(line)
            for message in packet.get("messages", []):
                if message["type"] != "PacketEntities":
                    continue
                for obj in message["entities"]:
                    slot = obj["entity_index"]
                    if slot not in slots:
                        continue
                    props = {names.get(p["identifier"]): p["value"] for p in obj["props"]}
                    result[slot].append((packet["tick"], obj["update_type"], classes.get(obj["server_class"]),
                                         obj["serial_number"], props.get("m_hOwnerEntity"), props.get("m_iDeflected")))
    return result


def reflect(death, near, updates, samples, evidence):
    data = death["event"]
    evidence.update(actor=data["attacker"], victim=data["user_id"], slot=data["inflictor_ent_index"],
                    weapon=data["weapon"], reflect_ticks=[r["demo_tick"] for r in near])
    if not near:
        return "no_recent_projectile"
    first, last = near[0]["demo_tick"], death["demo_tick"]
    starts = [u for u in updates if u[0] <= first and u[1] == 2]
    if not starts:
        return "missing_creation"
    born = starts[-1]
    evidence.update(serial=born[3], created=born[0])
    life = [u for u in updates if born[0] <= u[0] <= last]
    if any(u[1] == 2 and u is not born or u[1] in (1, 3) and u[0] < last for u in life):
        return "lifetime_break"
    if data["weapon"] != "deflect_rocket" or any(u[2] != "CTFProjectile_Rocket" for u in life):
        return "unsupported_or_ordinary"
    if born[3] is None or born[4] is None or born[5] not in (None, 0):
        return "missing_initial_owner"
    transitions = [u for u in life if u is not born and (u[4] is not None or u[5] is not None)]
    if len(transitions) != len(near):
        return "incomplete_transitions"
    owner = near[0]["event"]["owner_id"]
    chain = [owner]
    handle = born[4]
    for count, (row, update) in enumerate(zip(near, transitions), start=1):
        event = row["event"]
        new = event["user_id"]
        if (event["owner_id"] != owner or new == owner or event["weapon_id"] != data["weapon_id"]
                or update[0] != row["demo_tick"] or update[5] != count or update[4] is None):
            return "transition_mismatch"
        previous, current = before(samples, row, owner), before(samples, row, new)
        # Source network entity handles encode the slot in the low 11 bits.
        if (not previous or not current or previous["entity_id"] != handle & 2047
                or current["entity_id"] != update[4] & 2047):
            return "owner_slot_mismatch"
        owner, handle = new, update[4]
        chain.append(new)
    evidence.update(owner_chain=chain)
    target = before(samples, death, data["user_id"])
    if not target or target["entity_id"] != data["victim_ent_index"] or owner != data["attacker"]:
        return "credit_mismatch"
    return "linked_rocket"


def probe(folder):
    meta = json.loads((folder / "manifest.json").read_bytes())
    interval = meta["server_tick_interval"]
    if (meta["demo_capture"]["classification"] != "stv" or meta["parser_reported_incomplete"]
            or not interval or not math.isfinite(interval) or interval <= 0):
        yield {"result": "unsupported_capture"}
        return
    with (folder / "events.ndjson").open("rb") as stream:
        events = sorted((r for r in map(json.loads, stream) if r.get("tick_namespace") == "server"), key=order)
    projectiles, deaths, envs, wanted = defaultdict(list), [], [], set()
    for row in events:
        kind, data = row["event_type"], row["event"]
        if kind == "environmental_death":
            envs.append(row)
            wanted.add(row["packet_sequence"] - 1)
        elif kind == "object_deflected":
            if data["weapon_id"]:
                projectiles[data["object_ent_index"]].append(row)
            else:
                wanted.add(row["packet_sequence"] - 1)
        elif kind == "player_death":
            near = [r for r in projectiles[data["inflictor_ent_index"]]
                    if order(r) < order(row) and 0 <= (row["server_tick"] - r["server_tick"]) * interval <= 5]
            if near or data["weapon"].startswith("deflect_"):
                deaths.append((row, near))
                wanted.update(r["packet_sequence"] - 1 for r in [row, *near])
    wanted = {i - offset for i in wanted for offset in range(15)}
    samples = {}
    seq = re.compile(rb'"packet_sequence"\s*:\s*(\d+)')
    with (folder / "state_samples.ndjson").open("rb") as stream:
        for line in stream:
            match = seq.search(line)
            if match and int(match[1]) in wanted:
                sample = json.loads(line)
                samples[sample["packet_sequence"]] = sample["players"]
    for env in envs:
        evidence = dict(feature="A07", death_tick=env["demo_tick"])
        evidence["result"] = pit(env, events, samples, interval, evidence)
        yield evidence
    entities = changes(folder, {d["event"]["inflictor_ent_index"] for d, near in deaths if near})
    for death, near in deaths:
        evidence = dict(feature="A19", death_tick=death["demo_tick"])
        evidence["result"] = reflect(death, near, entities[death["event"]["inflictor_ent_index"]], samples, evidence)
        yield evidence


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exports", type=Path, nargs="+")
    for folder in parser.parse_args().exports:
        for result in probe(folder):
            print(json.dumps({"export": folder.name, **result}), flush=True)
