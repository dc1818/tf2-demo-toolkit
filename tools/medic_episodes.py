"""Offline A09/A10 review candidates from complete SourceTV export directories.

Run python tools/medic_episodes.py EXPORT [EXPORT ...]. One JSON object per
archive. Thresholds are exploratory. Recorded damage cannot establish intent,
blast causality, safety, or a coordinated attack. No scores are assigned.
"""

import json
import math
import sys
from bisect import bisect_left
from collections import defaultdict
from pathlib import Path
from typing import NamedTuple


ROUND_START = {"teamplay_round_start", "teamplay_round_active", "round_start"}
ROUND = ROUND_START | {"teamplay_round_win", "teamplay_win_panel", "teamplay_restart_round", "round_end", "tf_game_over"}
BREAK = {"player_spawn", "player_death", "player_changeclass", "player_team",
         "player_disconnect", "player_teleported"}
BLAST_IDS = {22, 23, 35}  # Rocket, grenade and sticky launcher proxies


class Sample(NamedTuple):
    tick: int
    hp: int
    position: list
    speed: float
    airborne: bool
    identity: tuple


def candidates(samples, hits, interval):
    """One continuous, visible Medic segment. Times use server ticks."""
    ticks = [s.tick for s in samples]
    for i, row in hits:
        if i == 0 or (samples[i].tick - samples[i-1].tick)*interval > .08:
            continue
        start = samples[i].tick
        j = bisect_left(ticks, start + 5 / interval, lo=i)
        if j == len(samples):
            continue
        event = row["event"]
        before = samples[i - 1]
        peak = max((s for s in samples[i:j+1] if (s.tick-start)*interval <= .08),
                   key=lambda s: s.speed)
        distance = max(math.dist(s.position, before.position) for s in samples[i:j+1]
                       if (s.tick-start)*interval <= 1.5)
        surf = (event["weapon_id"] in BLAST_IDS and peak.airborne and
                peak.speed > 550 and peak.speed - before.speed > 180 and distance > 300)
        low_seconds = 0
        if event["health"] <= 35 and samples[i].hp <= 35:
            recovery = next((s for s in samples[i:j+1] if s.hp > 35), samples[j])
            low_seconds = (recovery.tick-start)*interval
        low = low_seconds >= .45 and samples[j].hp >= 60
        if not (surf or low):
            continue
        pressure = [{"attacker": other["event"]["attacker"],
                     "seconds": round((other["server_tick"] - start)*interval, 3),
                     "damage": other["event"]["damage_amount"]}
                    for _, other in hits if -2 <= (other["server_tick"] - start)*interval <= 1]
        yield dict(server_tick=start, demo_tick=row["demo_tick"], end_tick=ticks[j],
                   attacker=event["attacker"], weapon_id=event["weapon_id"],
                   damage=event["damage_amount"], hurt_hp=event["health"],
                   speed_before=round(before.speed), speed_peak=round(peak.speed),
                   airborne_peak=peak.airborne, displacement_1_5s=round(distance),
                   low_seconds=round(low_seconds, 3), hp_5s=samples[j].hp,
                   surf_like=surf, low_hp_recovery=low, pressure=pressure,
                   distinct_damage_dealers=len({h["attacker"] for h in pressure}))


def episodes(user, samples, hits, interval):
    group = None
    for anchor in candidates(samples, hits, interval):
        if group is None or anchor["server_tick"] > group["end_tick"]:
            if group:
                yield group
            group = dict(user_id=user, surf_like=False, low_hp_recovery=False, anchors=[])
        group["end_tick"] = anchor["end_tick"]
        group["surf_like"] |= anchor["surf_like"]
        group["low_hp_recovery"] |= anchor["low_hp_recovery"]
        group["anchors"].append(anchor)
    if group:
        yield group


def detect(events, states, interval):
    by_packet = defaultdict(list)
    for row in events:
        if row["event_type"] in ROUND | BREAK | {"player_hurt"}:
            by_packet[row["packet_sequence"]].append(row)
    pending = iter(sorted(by_packet))
    packet = next(pending, None)
    active = {}
    post_round = False
    for frame in states:
        seq, tick = frame["packet_sequence"], frame["server_tick"]
        breaks, hurts = set(), defaultdict(list)
        # Include boundaries in packets without a state sample. A hurt needs
        # the exact packet, so no stale team or health is carried forward.
        while packet is not None and packet <= seq:
            for row in by_packet[packet]:
                kind, e = row["event_type"], row["event"]
                if kind in ROUND:
                    breaks.update(active)
                    post_round = kind not in ROUND_START
                elif kind in BREAK:
                    breaks.add(e["user_id"])
                elif packet == seq and tick == row["server_tick"] and e["damage_amount"] > 0 and e["health"] > 0:
                    hurts[e["user_id"]].append(row)
            packet = next(pending, None)
        players = {p["user_id"]: p for p in frame["players"] if p["user_id"]}
        current = {}
        for user, p in players.items():
            if (post_round or tick is None or p["class"] != "medic" or p["life_state"] != "alive"
                    or p["health"] <= 0 or not p["in_pvs"] or p["invulnerable"] is not False
                    or p["team"] not in {"Red", "Blue", "Blu"}):
                continue
            current[user] = Sample(tick, p["health"], p["position"], math.hypot(*p["velocity"]),
                                   p["on_ground"] is False, (p["entity_id"], p["team"], p["steam_id"]))
        for user in list(active):
            prev, now = active[user][0][-1], current.get(user)
            # Sparse frames can omit players. Bound this gap at the next sample.
            if user not in players and user not in breaks:
                continue
            if (user in breaks or not now or prev.identity != now.identity
                    or not 0 < (now.tick-prev.tick)*interval <= .15
                    or math.dist(prev.position, now.position) > 150):
                yield from episodes(user, *active.pop(user), interval)
        for user, sample in current.items():
            samples, hits = active.setdefault(user, ([], []))
            for row in hurts.get(user, ()):
                enemy = players.get(row["event"]["attacker"])
                if (enemy and enemy["team"] in {"Red", "Blue", "Blu"}
                        and (enemy["team"] == "Red") != (sample.identity[1] == "Red")):
                    hits.append((len(samples), row))
            samples.append(sample)
    for user, segment in active.items():
        yield from episodes(user, *segment, interval)


def scan(path):
    manifest = json.loads((path / "manifest.json").read_bytes())
    if (manifest["demo_capture"]["classification"] != "stv"
            or manifest["parser_reported_incomplete"] is not False):
        raise ValueError(f"{path}: expected complete SourceTV export")
    interval = manifest["server_tick_interval"]
    if not (0 < interval < 1):
        raise ValueError("invalid server tick interval")
    with (path / "events.ndjson").open("rb") as events, (path / "state_samples.ndjson").open("rb") as states:
        results = list(detect(map(json.loads, events), map(json.loads, states), interval))
    return dict(archive=path.name, episodes=results)


if __name__ == "__main__":
    if len(sys.argv) == 1:
        sys.exit(__doc__)
    for archive in sys.argv[1:]:
        print(json.dumps(scan(Path(archive))), flush=True)
