"""Build a blind A01 review queue from SourceTV demos or their full exports."""

from __future__ import annotations

import argparse
from collections import Counter
from dataclasses import asdict, dataclass
from hashlib import sha256
import json
import math
from pathlib import Path
import struct
import subprocess
import sys
from tempfile import TemporaryDirectory

from probe_attack_anchor import audit, event_key, nearby_players
from probe_high_velocity import (
    Window, audit_window, chosen_deaths, continuous_tail, position_history, read_rows, with_velocity,
)


SCHEMA = "a01_source_tv_cutoff_pilot"
CUTOFFS = (550, 600)
BULLET_DAMAGE = (1 << 1) | (1 << 29)
DEMO_HEADER = struct.Struct("<8sii260s260s260s260sfiii")
GROUND, STEADY, OTHER = "grounded", "steady", "other"
DIFFERENCE, BOTH, BELOW, UNRESOLVED = "550_only", "both", "below_550", "unresolved"
MOVEMENT_ORDER = {GROUND: 0, STEADY: 1, OTHER: 2}


@dataclass(frozen=True)
class Source:
    demo: Path
    sha256: str
    map_name: str
    ticks: int
    interval: float


@dataclass(frozen=True)
class Case:
    candidate: dict
    source_sha256: str
    event: tuple[int, int]
    server_tick: int
    movement: str
    group: str
    at_550: Window
    at_600: Window

    @property
    def id(self) -> str:
        return self.candidate["candidate_id"]


def load_json(path: Path):
    return json.loads(path.read_text(encoding="utf-8-sig"))


def source_demo(export: Path, manifest: dict) -> Path:
    recorded = Path(manifest["source_demo"])
    if not manifest["source_demo"] or recorded.suffix.lower() != ".dem":
        raise ValueError("the export does not name a source .dem")
    locations = (recorded,) if recorded.is_absolute() else (recorded, export / recorded, export.parent / recorded)
    demos = {path.resolve() for path in locations if path.is_file()}
    if len(demos) != 1:
        raise ValueError("the export's source .dem is missing or ambiguous")
    return demos.pop()


def demo_sha256(demo: Path) -> str:
    digest = sha256()
    with demo.open("rb") as stream:
        for chunk in iter(lambda: stream.read(1024 * 1024), b""):
            digest.update(chunk)
    return digest.hexdigest()


def checked_source(export: Path, manifest: dict, demo: Path) -> Source:
    header = load_json(export / "header.json")
    with demo.open("rb") as stream:
        block = stream.read(DEMO_HEADER.size)
        if len(block) != DEMO_HEADER.size:
            raise ValueError("the source .dem header is incomplete")
        magic, version, protocol, server, nick, map_name, game, duration, ticks, frames, signon = (
            DEMO_HEADER.unpack(block)
        )
        text = tuple(raw.split(b"\0", 1)[0].decode("utf-8", errors="replace") for raw in (server, nick, map_name, game))
        expected = (version, protocol, *text, ticks, frames, signon)
        fields = ("version", "protocol", "server", "nick", "map", "game", "ticks", "frames", "signon")
        if (magic != b"HL2DEMO\0" or expected != tuple(header[name] for name in fields)
                or not math.isclose(duration, header["duration"], rel_tol=1e-7, abs_tol=1e-6)):
            raise ValueError("the source .dem header disagrees with the export")
    interval = manifest["server_tick_interval"]
    if type(interval) not in (float, int) or not math.isfinite(interval) or interval <= 0:
        raise ValueError("the export has an invalid server tick interval")
    return Source(demo, demo_sha256(demo), text[2], ticks, interval)


def eligible_events(export: Path) -> tuple[int, set[tuple[int, int]]]:
    lethal_hurts = Counter()
    deaths = {}
    for row in read_rows(export / "events.ndjson"):
        if row.get("tick_namespace") != "server" or type(row.get("server_tick")) is not int:
            continue
        body = row["event"]
        actor, victim = body.get("attacker"), body.get("user_id")
        if row["event_type"] == "player_hurt" and body["health"] <= 0:
            lethal_hurts[(row["packet_sequence"], actor, victim, body["weapon_id"])] += 1
        elif (row["event_type"] == "player_death" and type(actor) is int and type(victim) is int
              and actor > 0 and victim > 0 and actor != victim and body["damage_bits"] & BULLET_DAMAGE):
            deaths[event_key(row)] = (row["packet_sequence"], actor, victim, body["weapon_id"])
    return len(deaths), {key for key, signature in deaths.items() if lethal_hurts[signature] == 1}


def queue_group(at_550: Window, at_600: Window) -> str:
    if at_550.status == "corroborated":
        return BOTH if at_600.status == "corroborated" else DIFFERENCE
    return BELOW if at_550.status == "below-cutoff" else UNRESOLVED


def movement_profile(player: dict, window: Window) -> str:
    if player.get("on_ground") is True and not player.get("blast_jumping"):
        return GROUND
    if (window.minimum_speed is not None and window.minimum_speed > 0 and window.maximum_speed is not None
            and window.maximum_speed <= 1.12 * window.minimum_speed):
        return STEADY
    return OTHER


def replay_candidate(source: Source, row: dict, player: dict) -> dict:
    actor = row["event"]["attacker"]
    demo_tick = row["demo_tick"]
    # A single shot may kill multiple victims in the same verified packet.
    # Reuse its camera view while retaining each death in the audit.
    identity = f"{source.sha256}:{actor}:{row['server_tick']}:{row['packet_sequence']}"
    candidate_id = "a01-" + sha256(identity.encode("ascii")).hexdigest()[:24]
    before, after = max(1, round(1.575 / source.interval)), max(1, round(0.84 / source.interval))
    return {
        "candidate_id": candidate_id,
        "source_demo": str(source.demo),
        "map_name": source.map_name,
        "attacker_user_id": actor,
        "attacker_class": player["class"],
        "attacker_team": player["team"],
        "clip_start_tick": max(0, demo_tick - before),
        "clip_end_tick": min(source.ticks, demo_tick + after),
        "point_of_kill_ticks": [demo_tick],
        "tags": ["a01_review"],
        "primary_tag": "a01_review",
        "metrics": {"kills": 1},
        "demo_context": {"capture_type": "stv", "analysis_scope": "all_players"},
    }


def scan_source(export: Path, source: Source) -> tuple[dict, list[Case]]:
    hit_count, eligible = eligible_events(export)
    targets = [{"packet_sequence": seq, "event_index_in_packet": index} for seq, index in sorted(eligible)]
    anchored = {
        event_key(row) for row in (audit(export, targets) if targets else ())
        if row["attacker_is_inflictor"] is True and row["lethal_hurt_matches"] == 1
        and row["bullet_effects"] == 1 and not row["ambiguous_bullet_packet"]
    }
    stats = {"hitscan_deaths": hit_count, "unique_lethal_hurt": len(eligible), "verified_firing_cue": len(anchored)}
    if not anchored:
        return stats, []
    actions, deaths = chosen_deaths(export, anchored)
    players = nearby_players(export, deaths)
    histories = with_velocity(export, position_history(export, actions, deaths))
    cases = []
    for event, row in deaths.items():
        player = players[event][1]
        tick = row["server_tick"]
        tail = continuous_tail([sample for sample in histories[event] if sample.packet < event[0] and sample.tick < tick])
        at_550, at_600 = (audit_window(tail, tick, source.interval, cutoff, True) for cutoff in CUTOFFS)
        candidate = replay_candidate(source, row, player)
        cases.append(Case(candidate, source.sha256, event, tick, movement_profile(player, at_550),
                          queue_group(at_550, at_600), at_550, at_600))
    return stats, cases


def queue_order(case: Case) -> str:
    return sha256(f"A01 review order:{case.id}".encode("ascii")).hexdigest()


def choose_review(cases: list[Case], seen: set[str], limit: int | None, controls: int) -> list[Case]:
    available = {}
    for case in sorted(cases, key=lambda c: c.event):
        clip = case.candidate
        kill_tick = clip["point_of_kill_ticks"][0]
        if case.id not in seen and clip["clip_start_tick"] <= kill_tick < clip["clip_end_tick"]:
            available.setdefault(case.id, case)
    difference = sorted((case for case in available.values() if case.group == DIFFERENCE),
                        key=lambda case: (MOVEMENT_ORDER[case.movement], queue_order(case)))[:limit]
    if not difference:
        return []
    sources = {case.source_sha256 for case in difference}
    profiles = {case.movement for case in difference}
    comparison = []
    for group in (BOTH, BELOW):
        same_run = sorted((case for case in available.values() if case.group == group),
                          key=lambda case: (case.source_sha256 not in sources, case.movement not in profiles,
                                            queue_order(case)))
        comparison.extend(same_run[:controls])
    return sorted(difference + comparison, key=queue_order)


def queue_history(paths: list[Path]) -> set[str]:
    previously_queued = set()
    for path in paths:
        report = load_json(path)
        if report.get("schema") != SCHEMA or report.get("version") != 1:
            raise ValueError(f"{path} is not a version 1 A01 pilot report")
        previously_queued.update(row["candidate_id"] for row in report["review_queue"])
    return previously_queued


def evidence(case: Case) -> dict:
    return {
        "candidate_id": case.id, "source_sha256": case.source_sha256, "event": list(case.event),
        "server_tick": case.server_tick, "demo_tick": case.candidate["point_of_kill_ticks"][0],
        "movement": case.movement, "group": case.group, "windows": {
            "550": asdict(case.at_550), "600": asdict(case.at_600),
        },
    }


def process_export(export: Path, demo: Path, expected_sha256: str, seen_sources: set[str]) -> tuple[dict, list[Case]]:
    manifest = load_json(export / "manifest.json")
    if manifest.get("parser_reported_incomplete"):
        raise ValueError("the parser reported an incomplete demo")
    if source_demo(export, manifest) != demo:
        raise ValueError("the exporter named a different source demo")
    source = checked_source(export, manifest, demo)
    if source.sha256 != expected_sha256:
        raise ValueError("the source demo changed during extraction")
    classification = manifest.get("demo_capture", {}).get("classification", "unknown")
    if classification != "stv":
        return {"status": "skipped_capture_type", "capture_type": classification}, []
    if not (export / "packets.ndjson").stat().st_size:
        raise ValueError("a full export with raw packets is required")
    result = {"capture_type": "stv", "source": str(source.demo), "source_sha256": source.sha256, "map": source.map_name}
    stats, cases = scan_source(export, source)
    seen_sources.add(source.sha256)
    return {**result, **stats, "status": "screened"}, cases


def process_input(path: Path, exporter: Path, staging: Path, seen: set[str]) -> tuple[dict, list[Case]]:
    if path.is_dir():
        manifest = load_json(path / "manifest.json")
        demo = source_demo(path, manifest)
        expected_sha256 = checked_source(path, manifest, demo).sha256
    else:
        demo = path
        if not demo.is_file() or demo.suffix.lower() != ".dem":
            raise ValueError("expected a Toolkit export directory or a .dem file")
        expected_sha256 = demo_sha256(demo)
    if expected_sha256 in seen:
        return {"status": "duplicate_source", "capture_type": "stv", "source": str(demo),
                "source_sha256": expected_sha256}, []
    with TemporaryDirectory(dir=staging, prefix="export-") as scratch:
        export = Path(scratch)
        try:
            subprocess.run([str(exporter), str(demo), str(export)], check=True, capture_output=True, text=True,
                           encoding="utf-8", errors="replace")
        except subprocess.CalledProcessError as error:
            detail = (error.stderr or error.stdout or "").strip()
            raise ValueError(f"exporter exited with code {error.returncode}: {detail}") from error
        return process_export(export, demo, expected_sha256, seen)


def run(inputs: list[Path], output: Path, exporter: Path, previously_queued: set[str],
        limit: int | None, controls: int) -> dict:
    if output.exists():
        raise ValueError(f"choose a new output directory: {output}")
    output.parent.mkdir(parents=True, exist_ok=True)
    with TemporaryDirectory(dir=output.parent, prefix=".a01-pilot-") as scratch:
        stage = Path(scratch)
        seen_sources = set()
        sources, cases = [], []
        for path in inputs:
            print(f"Checking {path.name}", file=sys.stderr, flush=True)
            try:
                result, source_cases = process_input(path, exporter, stage, seen_sources)
                sources.append({"input": str(path), **result})
                cases.extend(source_cases)
            except (OSError, ValueError, KeyError, TypeError) as error:
                sources.append({"input": str(path), "status": "error", "reason": str(error)})
        queue = choose_review(cases, previously_queued, limit, controls)
        report = {
            "schema": SCHEMA, "version": 1, "cutoffs": list(CUTOFFS), "sources": sources,
            "case_counts": dict(Counter(case.group for case in cases)),
            "cases": [evidence(case) for case in cases],
            "review_queue": [{"candidate_id": case.id, "event": list(case.event), "group": case.group,
                              "movement": case.movement} for case in queue],
        }
        result = stage / "result"
        review = result / "review"
        review.mkdir(parents=True)
        (result / "audit.json").write_text(json.dumps(report, indent=2) + "\n", encoding="utf-8")
        with (review / "frag_candidates.ndjson").open("w", encoding="utf-8") as dest:
            for case in queue:
                dest.write(json.dumps(case.candidate) + "\n")
        if output.exists():
            raise ValueError(f"the output directory was created by another run: {output}")
        result.rename(output)
    return report


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("inputs", nargs="+", type=Path, help="SourceTV .dem files or Toolkit exports pointing to them")
    parser.add_argument("--out", required=True, type=Path, help="New directory for the audit and review queue")
    parser.add_argument("--exporter", type=Path, required=True, help="Toolkit export_all executable")
    parser.add_argument("--prior", type=Path, action="append", default=[], help="Prior audit.json with already queued shots")
    parser.add_argument("--limit", type=int, help="Maximum 550-only shots to queue before controls")
    parser.add_argument("--controls", type=int, default=1, help="Controls to add per comparison group when available")
    args = parser.parse_args()
    if (args.limit is not None and args.limit < 1) or args.controls < 0:
        parser.error("--limit must be positive and --controls must be nonnegative")
    output = args.out.resolve()
    try:
        report = run([path.resolve() for path in args.inputs], output, args.exporter.resolve(), queue_history(args.prior),
                     args.limit, args.controls)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.error(str(error))
    counts = Counter(source["status"] for source in report["sources"])
    print(f"Screened {counts['screened']} SourceTV demos. Review clips: {len(report['review_queue'])}.")
    if counts["skipped_capture_type"] or counts["duplicate_source"]:
        print(f"Skipped {counts['skipped_capture_type']} non-SourceTV and {counts['duplicate_source']} duplicate inputs.")
    print(f"Review folder: {output / 'review'}")
    print(f"Audit: {output / 'audit.json'}")
    for source in report["sources"]:
        if source["status"] == "error":
            print(f"{source['input']}: {source['reason']}")
    return int(bool(counts["error"] or not counts["screened"]))


if __name__ == "__main__":
    raise SystemExit(main())
