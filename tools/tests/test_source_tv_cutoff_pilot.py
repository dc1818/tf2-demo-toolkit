import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest
from unittest.mock import patch

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))

import pilot_source_tv_cutoff as pilot
from probe_high_velocity import Window


def write_json(path, value):
    path.write_text(json.dumps(value), encoding="utf-8")


def demo_and_export(parent):
    demo = parent / "match.dem"
    header = {
        "version": 3, "protocol": 24, "server": "fixture", "nick": "SourceTV Demo",
        "map": "koth_product_final", "game": "tf", "duration": 15.0, "ticks": 1000,
        "frames": 995, "signon": 200,
    }
    demo.write_bytes(pilot.DEMO_HEADER.pack(b"HL2DEMO\0", 3, 24, b"fixture", b"SourceTV Demo",
                                           b"koth_product_final", b"tf", 15.0, 1000, 995, 200))
    export = parent / "export"
    export.mkdir()
    write_export(demo, export, header)
    return demo, export


def write_export(demo, export, header):
    write_json(export / "manifest.json", {"source_demo": str(demo), "server_tick_interval": 0.015,
                                         "demo_capture": {"classification": "stv"}})
    write_json(export / "header.json", header)
    (export / "packets.ndjson").write_text('{"type":"Stop"}\n', encoding="utf-8")
    (export / "events.ndjson").touch()


def make_case(tick, movement, at_550="corroborated", at_600="below-cutoff"):
    source = pilot.Source(Path("match.dem"), "demo", "koth_product_final", 1000, 0.015)
    death = {"demo_tick": tick, "server_tick": tick + 1000, "packet_sequence": tick + 1, "event": {"attacker": 9}}
    rig = pilot.replay_candidate(source, death, {"class": "scout", "team": "blue"})
    low, high = Window(at_550), Window(at_600)
    return pilot.Case(rig, source.sha256, (tick + 1, 0), death["server_tick"], movement,
                      pilot.queue_group(low, high), low, high)


class SourceTVCutoffPilotTests(unittest.TestCase):
    def test_only_matching_same_packet_lethal_hurt_is_eligible(self):
        with TemporaryDirectory() as folder:
            export = Path(folder)
            rows = []
            for sequence in (10, 20, 30, 40):
                death = {"attacker": 3, "user_id": 4, "weapon_id": 13, "damage_bits": 2}
                rows.append({"packet_sequence": sequence, "event_index_in_packet": 3, "event_type": "player_death",
                             "tick_namespace": "server", "server_tick": 100 + sequence, "event": death})
                hurt = {**death, "health": 1 if sequence == 20 else 0,
                        "weapon_id": 14 if sequence == 30 else 13}
                row = {**rows[-1], "event_index_in_packet": 2, "event_type": "player_hurt", "event": hurt}
                rows.append(row)
                if sequence == 40:
                    rows.append({**row, "event_index_in_packet": 1})
            (export / "events.ndjson").write_text("\n".join(map(json.dumps, rows)), encoding="utf-8")
            self.assertEqual(pilot.eligible_events(export), (4, {(10, 3)}))

    def test_grounded_and_steady_cases_get_first_review_slots(self):
        other = make_case(400, pilot.OTHER)
        ground = make_case(500, pilot.GROUND)
        steady = make_case(600, pilot.STEADY)
        both = make_case(700, pilot.STEADY, at_600="corroborated")
        below = make_case(200, pilot.OTHER, at_550="below-cutoff")
        unknown = make_case(300, pilot.OTHER, at_550="position-only")
        duplicate = make_case(500, pilot.GROUND)
        cases = [other, below, unknown, both, steady, ground, duplicate]
        self.assertCountEqual(pilot.choose_review(cases, set(), limit=1, controls=1), [ground, both, below])
        self.assertCountEqual(pilot.choose_review(cases, set(), limit=None, controls=0), [ground, steady, other])
        self.assertEqual(pilot.choose_review(cases, {ground.id}, limit=1, controls=0), [steady])
        self.assertEqual(pilot.choose_review([both, below, unknown], set(), limit=None, controls=1), [])

    def test_native_review_candidate_preserves_the_shooter_and_uses_demo_tick(self):
        case = make_case(400, pilot.STEADY)
        review = case.candidate
        self.assertEqual(review["attacker_user_id"], 9)
        self.assertEqual(review["attacker_team"], "blue")
        self.assertEqual(review["point_of_kill_ticks"], [400])
        self.assertEqual((review["clip_start_tick"], review["clip_end_tick"]), (295, 456))
        self.assertEqual(review["demo_context"], {"capture_type": "stv", "analysis_scope": "all_players"})
        self.assertEqual(review["tags"], ["a01_review"])
        self.assertFalse({"windows", "group", "movement", "server_tick"} & review.keys())

    def test_shot_identity_is_stable_for_two_victims_but_distinguishes_packets(self):
        source = pilot.Source(Path("match.dem"), "demo", "koth_product_final", 1000, 0.015)
        player = {"class": "scout", "team": "blue"}
        death = {"demo_tick": 400, "server_tick": 500, "packet_sequence": 700, "event": {"attacker": 9, "user_id": 1}}
        primary = pilot.replay_candidate(source, death, player)
        collateral = pilot.replay_candidate(source, {**death, "event": {**death["event"], "user_id": 2}}, player)
        later_packet = pilot.replay_candidate(source, {**death, "packet_sequence": 701}, player)
        self.assertEqual(primary["candidate_id"], collateral["candidate_id"])
        self.assertNotEqual(primary["candidate_id"], later_packet["candidate_id"])

    def test_batch_skips_pov_and_duplicates_and_preserves_prior_output(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            demo, export = demo_and_export(root)
            header = pilot.load_json(export / "header.json")
            stale = pilot.load_json(export / "manifest.json")
            stale["demo_capture"]["classification"] = "unknown"
            write_json(export / "manifest.json", stale)
            (export / "events.ndjson").write_text("obsolete data\n", encoding="utf-8")
            pov = root / "pov"
            pov.mkdir()
            pov_demo, pov_export = demo_and_export(pov)
            with pov_demo.open("ab") as recording:
                recording.write(b"different packet data")

            def extract(args, **_options):
                recording, fresh = Path(args[1]), Path(args[2])
                self.assertIn(recording, (demo, pov_demo))
                self.assertNotIn(fresh, (export, pov_export))
                write_export(recording, fresh, header)
                if recording == pov_demo:
                    manifest = pilot.load_json(fresh / "manifest.json")
                    manifest["demo_capture"]["classification"] = "pov"
                    write_json(fresh / "manifest.json", manifest)

            out = root / "out"
            exporter = root / "export_all"
            with patch.object(pilot.subprocess, "run", side_effect=extract) as invoked:
                report = pilot.run([export, pov_export, export], out, exporter, set(), None, 1)
            self.assertEqual(invoked.call_count, 2)
            self.assertEqual([row["status"] for row in report["sources"]],
                             ["screened", "skipped_capture_type", "duplicate_source"])
            self.assertEqual((out / "review" / "frag_candidates.ndjson").read_bytes(), b"")
            original = (out / "audit.json").read_bytes()
            with self.assertRaisesRegex(ValueError, "new output directory"):
                pilot.run([export], out, exporter, set(), None, 1)
            self.assertEqual((out / "audit.json").read_bytes(), original)

    def test_export_rejects_a_replaced_demo_and_missing_packets(self):
        with TemporaryDirectory() as folder:
            demo, export = demo_and_export(Path(folder))
            digest = pilot.demo_sha256(demo)
            original = demo.read_bytes()
            demo.write_bytes(original.replace(b"koth_product_final", b"koth_ashvillefinal"))
            with self.assertRaisesRegex(ValueError, "header disagrees"):
                pilot.process_export(export, demo, digest, set())
            demo.write_bytes(original)
            (export / "packets.ndjson").write_text("", encoding="utf-8")
            with self.assertRaisesRegex(ValueError, "raw packets"):
                pilot.process_export(export, demo, digest, set())

    def test_rejects_a_source_changed_during_extraction_even_when_header_matches(self):
        with TemporaryDirectory() as folder:
            root = Path(folder)
            demo, export = demo_and_export(root)
            header = pilot.load_json(export / "header.json")

            def extract(args, **_options):
                fresh = Path(args[2])
                write_export(demo, fresh, header)
                manifest = pilot.load_json(fresh / "manifest.json")
                manifest["demo_capture"]["classification"] = "pov"
                write_json(fresh / "manifest.json", manifest)
                with demo.open("ab") as changed:
                    changed.write(b"changed packet data")

            with patch.object(pilot.subprocess, "run", side_effect=extract):
                with self.assertRaisesRegex(ValueError, "changed during extraction"):
                    pilot.process_input(demo, root / "export_all", root, set())

    def test_prior_audit_restores_only_queued_shot_ids(self):
        with TemporaryDirectory() as folder:
            prior = Path(folder) / "audit.json"
            write_json(prior, {"schema": pilot.SCHEMA, "version": 1, "review_queue": [{"candidate_id": "a01-a"}],
                               "cases": [{"candidate_id": "a01-b"}]})
            self.assertEqual(pilot.queue_history([prior]), {"a01-a"})


if __name__ == "__main__":
    unittest.main()
