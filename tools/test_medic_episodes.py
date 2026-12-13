import json
import tempfile
import unittest
from pathlib import Path

from medic_episodes import detect, scan


def event(tick, kind="player_hurt", attacker=2, weapon=22):
    return dict(packet_sequence=tick, server_tick=tick, demo_tick=tick+100,
                event_type=kind, event=dict(user_id=1, attacker=attacker,
                                           damage_amount=50, health=15, weapon_id=weapon))


def frames():
    for t in range(141):
        player = dict(user_id=1, entity_id=8, steam_id="test", team="Red",
                      life_state="alive", in_pvs=True, invulnerable=False,
                      health=15 if 30 <= t < 50 else 65, position=[16*t, 0, 0],
                      velocity=[650 if t == 30 else 300, 0, 0], on_ground=t != 30)
        player["class"] = "medic"
        opponents = [{"user_id": i, "team": "Blue", "class": "other"} for i in range(2, 7)]
        yield dict(packet_sequence=t, server_tick=t, players=[player, *opponents])


def run_case(events, states=None):
    return list(detect(events, frames() if states is None else states, .05))


class Episodes(unittest.TestCase):
    def test_timed_damage_does_not_count_bystander(self):
        result, = run_case([event(30), event(32, attacker=3), event(33, attacker=4),
                            event(34, attacker=5), event(55, attacker=6)])
        self.assertTrue(result["surf_like"] and result["low_hp_recovery"])
        self.assertEqual(len(result["anchors"]), 4)
        first = result["anchors"][0]
        self.assertEqual(first["distinct_damage_dealers"], 4)
        self.assertEqual(first["low_seconds"], 1)
        self.assertEqual(first["demo_tick"], 130)

    def test_single_enemy_and_sparse_state(self):
        states = list(frames())
        states[40]["players"].pop(0)
        result, = run_case([event(30)], states)
        self.assertEqual(result["anchors"][0]["distinct_damage_dealers"], 1)

    def test_no_threat_or_friendly_damage(self):
        self.assertFalse(run_case([]))
        self.assertFalse(run_case([event(30, attacker=1)]))
        states = list(frames())
        states[30]["players"][1]["team"] = "Red"
        self.assertFalse(run_case([event(30)], states))

    def test_independent_tags(self):
        low, = run_case([event(30, weapon=1)])
        self.assertFalse(low["surf_like"])
        self.assertTrue(low["low_hp_recovery"])
        states = list(frames())
        states[31]["players"][0]["health"] = 65
        surf, = run_case([event(30)], states)
        self.assertTrue(surf["surf_like"])
        self.assertFalse(surf["low_hp_recovery"])

    def test_boundaries_in_skipped_packets(self):
        states = list(frames())
        states.pop(35)
        for kind in ["player_death", "player_spawn", "player_teleported", "teamplay_round_win"]:
            with self.subTest(kind=kind):
                self.assertFalse(run_case([event(30), event(35, kind)], states))

    def test_round_end_including_same_packet_hurt(self):
        self.assertFalse(run_case([event(30), event(30, "teamplay_round_win")]))
        self.assertFalse(run_case([event(10, "teamplay_round_win"), event(30)]))
        self.assertTrue(run_case([event(10, "teamplay_round_win"),
                                  event(18, "teamplay_round_active"), event(30)]))

    def test_discontinuous_or_insufficient_evidence(self):
        for field, value in [("entity_id", 3), ("position", [3000, 0, 0]), ("invulnerable", True),
                             ("in_pvs", False), ("life_state", "dead"), ("class", "scout")]:
            states = list(frames())
            states[45]["players"][0][field] = value
            self.assertFalse(run_case([event(30)], states), field)
        states = list(frames())
        self.assertFalse(run_case([event(30)], states[:130]))
        self.assertFalse(run_case([event(30)], states[:45]+states[50:]))

    def test_pov_and_incomplete_exports(self):
        with tempfile.TemporaryDirectory() as root:
            for kind, incomplete in [("pov", False), ("stv", True)]:
                manifest = dict(demo_capture=dict(classification=kind),
                                parser_reported_incomplete=incomplete)
                (Path(root) / "manifest.json").write_text(json.dumps(manifest))
                with self.assertRaises(ValueError):
                    scan(Path(root))


if __name__ == "__main__":
    unittest.main()
