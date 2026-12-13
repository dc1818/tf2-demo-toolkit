"""Offline A18 event audit. Run with one or more complete export directories."""

import argparse
from collections import Counter
from itertools import groupby
import json
from pathlib import Path


BLEED = 34
FEIGN = 32
LOCATION = ("packet_sequence", "demo_tick", "server_tick", "event_index_in_packet")


def valid_location(row):
    return row.get("tick_namespace") == "server" and all(
        type(row.get(k)) is int and row[k] >= 0 for k in LOCATION
    )


def classify(death, rows):
    """Only credit one preceding lethal bleed hurt in the same packet."""
    event = death["event"]
    attacker, victim = event.get("attacker"), event.get("user_id")
    if event.get("weapon") != "bleed_kill" or event.get("custom_kill") != BLEED:
        return "conflicting_death_markers"
    if not valid_location(death):
        return "missing_clock"
    if any(type(i) is not int or not 0 < i < 65535 for i in (attacker, victim)) or attacker == victim:
        return "invalid_identity"
    flags = event.get("death_flags")
    if type(flags) is not int or flags < 0:
        return "unknown_flags"
    if flags & FEIGN:
        return "feigned"
    group = [r for r in rows if r["event"].get("user_id") == victim]
    hurts = [r for r in group if r["event_type"] == "player_hurt"]
    if not hurts:
        return "missing_hurt"
    if len(hurts) != 1 or len(group) != 2:
        return "competing_events"
    hurt = hurts[0]
    if not valid_location(hurt) or any(hurt[k] != death[k] for k in LOCATION[:-1]):
        return "clock_mismatch"
    if hurt["event_index_in_packet"] >= death["event_index_in_packet"]:
        return "order_mismatch"
    damage = hurt["event"]
    if damage.get("attacker") != attacker or damage.get("custom") != BLEED:
        return "conflicting_damage"
    if type(damage.get("health")) is not int or damage["health"] != 0:
        return "unproven_lethal"
    if type(damage.get("damage_amount")) is not int or damage["damage_amount"] <= 0:
        return "missing_damage"
    return "lethal_bleed"


def audit(rows):
    """Input is the event stream of a single export, in packet order."""
    counts = Counter()
    cases = []
    relevant = (r for r in rows if r["event_type"] in ("player_hurt", "player_death"))
    for _, block in groupby(relevant, key=lambda r: r.get("server_tick")):
        group = list(block)
        for row in group:
            event = row["event"]
            if row["event_type"] == "player_hurt":
                if event.get("custom") == BLEED:
                    counts["bleed_hurts"] += 1
                    if (event.get("health") or 0) > 0:
                        counts["positive_health_bleed_hurts"] += 1
                continue
            if event.get("weapon") != "bleed_kill" and event.get("custom_kill") != BLEED:
                counts["other_deaths"] += 1
                continue
            verdict = classify(row, group)
            counts[verdict] += 1
            cases.append({**{k: row.get(k) for k in LOCATION},
                          "attacker": event.get("attacker"), "victim": event.get("user_id"),
                          "verdict": verdict})
    return counts, cases


def inspect(folder):
    manifest = json.loads((folder / "manifest.json").read_bytes())
    capture = manifest["demo_capture"]["classification"]
    if manifest.get("parser_reported_incomplete") is not False or capture not in ("pov", "stv"):
        raise ValueError(f"Need complete classified export: {folder}")
    with (folder / "events.ndjson").open("rb") as stream:
        counts, cases = audit(json.loads(line) for line in stream
                              if b'"player_hurt"' in line or b'"player_death"' in line)
    return {"archive": folder.name, "capture": capture, "counts": counts, "cases": cases}


if __name__ == "__main__":
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("exports", type=Path, nargs="+")
    for folder in parser.parse_args().exports:
        print(json.dumps(inspect(folder)))
