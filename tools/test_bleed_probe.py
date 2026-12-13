"""Run python -B -m unittest discover -s tools -p test_bleed_probe.py."""

import json
from pathlib import Path
import tempfile
import unittest

from bleed_probe import audit, inspect


def row(kind, index, **fields):
    return dict(event_type=kind, event_index_in_packet=index, packet_sequence=42,
                demo_tick=50, server_tick=200, tick_namespace="server",
                event={"attacker": 5, "user_id": 13, **fields})


def hurt(**fields):
    return row("player_hurt", 1, **{"health": 0, "custom": 34, "damage_amount": 4, **fields})


def death(**fields):
    return row("player_death", 2, **{"weapon": "bleed_kill", "custom_kill": 34,
                                   "death_flags": 0, **fields})


class BleedTest(unittest.TestCase):
    def check(self, expected, *rows):
        counts, cases = audit(rows)
        self.assertEqual([case["verdict"] for case in cases], [expected])
        self.assertEqual(counts["lethal_bleed"], int(expected == "lethal_bleed"))

    def test_lethal_and_unrelated_victim(self):
        self.check("lethal_bleed", hurt(user_id=14), hurt(), death(death_flags=8))

    def test_direct_hit_and_afterburn(self):
        for custom, weapon in [(0, "scattergun"), (3, "flamethrower")]:
            counts, cases = audit([hurt(health=4), hurt(custom=custom),
                                   death(custom_kill=custom, weapon=weapon)])
            self.assertEqual(counts["positive_health_bleed_hurts"], 1)
            self.assertEqual(counts["other_deaths"], 1)
            self.assertFalse(cases)
            self.check("conflicting_damage", hurt(custom=custom), death())
            self.check("conflicting_death_markers", hurt(), death(weapon=weapon))

    def test_identity(self):
        for attacker in [0, 13, None, 65535]:
            self.check("invalid_identity", hurt(), death(attacker=attacker))
        self.check("conflicting_damage", hurt(attacker=6), death())
        self.check("missing_hurt", hurt(user_id=6), death())

    def test_health_and_flags(self):
        self.check("feigned", hurt(health=83), death(death_flags=33))
        self.check("feigned", hurt(), death(death_flags=32))
        self.check("unknown_flags", hurt(), death(death_flags=None))
        self.check("unproven_lethal", hurt(health=3), death())
        self.check("unproven_lethal", hurt(health=None), death())
        self.check("missing_damage", hurt(damage_amount=0), death())

    def test_same_tick_competition(self):
        for attacker in [5, 6]:
            extra = hurt(health=3, custom=54, attacker=attacker)
            extra["event_index_in_packet"] = 0
            self.check("competing_events", extra, hurt(), death())

    def test_location(self):
        for field in ("demo_tick", "packet_sequence"):
            self.check("clock_mismatch", {**hurt(), field: 7}, death())
        self.check("missing_clock", hurt(), {**death(), "tick_namespace": "demo"})
        self.check("missing_hurt", {**hurt(), "server_tick": 199}, death())
        self.check("order_mismatch", {**hurt(), "event_index_in_packet": 3}, death())

    def test_export_gate(self):
        with tempfile.TemporaryDirectory() as tmp:
            folder = Path(tmp)
            (folder / "events.ndjson").write_text("\n".join(map(json.dumps, [hurt(), death()])))
            for capture, incomplete in [("stv", True), ("unknown", False), ("pov", False)]:
                (folder / "manifest.json").write_text(json.dumps({
                    "demo_capture": {"classification": capture},
                    "parser_reported_incomplete": incomplete,
                }))
                if capture == "pov":
                    self.assertEqual(inspect(folder)["capture"], capture)
                else:
                    with self.assertRaises(ValueError):
                        inspect(folder)
