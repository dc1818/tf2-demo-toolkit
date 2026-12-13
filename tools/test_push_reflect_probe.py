"""Run python -B -m unittest discover -s tools -p test_push_reflect_probe.py"""
import unittest

from push_reflect_probe import pit, reflect


def event(tick, kind, index=0, **fields):
    return dict(packet_sequence=tick, demo_tick=tick, server_tick=tick,
                event_index_in_packet=index, event_type=kind, event=fields)


class PushTests(unittest.TestCase):
    def setUp(self):
        self.env = event(70, "environmental_death", 3, killer=7, victim=8)
        self.rows = [
            event(20, "object_deflected", owner_id=9, user_id=8, object_ent_index=8, weapon_id=0),
            event(70, "player_hurt", attacker=0, user_id=9, health=0, damage_amount=5000),
            event(70, "player_death", 1, user_id=9, attacker=8, weapon="world", victim_ent_index=8),
            event(70, "entity_killed", 2, ent_index_killed=8, ent_index_attacker=7),
            self.env,
        ]
        pyro = dict(user_id=8, entity_id=7, in_pvs=True, team="Blue", life_state="alive")
        pyro["class"] = "pyro"
        victim = dict(user_id=9, entity_id=8, in_pvs=True, team="Red", life_state="alive", position=[0, 0, 700])
        self.samples = {17: [pyro, victim], 69: [dict(victim, position=[0, 0, 0])]}

    def result(self):
        return pit(self.env, self.rows, self.samples, 0.015, {})

    def test_probable_only(self):
        self.assertEqual(self.result(), "probable_pit")
        self.samples[69][0]["position"][2] = 690
        self.assertEqual(self.result(), "weak_fall_evidence")

    def test_projectile_is_not_push(self):
        self.rows[0]["event"]["weapon_id"] = 22
        self.assertEqual(self.result(), "no_recent_player_push")

    def test_competing_damage(self):
        self.rows.insert(1, event(30, "player_hurt", attacker=4, user_id=9, damage_amount=10))
        self.assertEqual(self.result(), "competing_damage")

    def test_new_life(self):
        self.rows.insert(1, event(40, "player_spawn", user_id=9))
        self.assertEqual(self.result(), "life_or_round_boundary")


class ReflectTests(unittest.TestCase):
    def setUp(self):
        self.death = event(80, "player_death", user_id=4, attacker=27, inflictor_ent_index=930,
                           weapon="deflect_rocket", weapon_id=22, victim_ent_index=3)
        self.chain = [event(t, "object_deflected", owner_id=a, user_id=b, weapon_id=22, object_ent_index=930)
                      for t, a, b in [(30, 4, 22), (32, 22, 27)]]
        rocket = "CTFProjectile_Rocket"
        self.updates = [(27, 2, rocket, 982, 1718275, None), (30, 0, rocket, 0, 299025, 1),
                        (32, 0, rocket, 0, 1724432, 2), (80, 3, rocket, 0, None, None)]
        players = [dict(user_id=u, entity_id=s) for u, s in [(4, 3), (22, 17), (27, 16)]]
        self.samples = {29: players, 31: players, 79: players}

    def result(self):
        return reflect(self.death, self.chain, self.updates, self.samples, {})

    def test_last_reflector_only(self):
        self.assertEqual(self.result(), "linked_rocket")
        self.death["event"]["attacker"] = 22
        self.assertEqual(self.result(), "credit_mismatch")

    def test_slot_reuse(self):
        self.updates.insert(3, (40, 2, "CTFProjectile_Rocket", 983, 1724432, None))
        self.assertEqual(self.result(), "lifetime_break")

    def test_ordinary(self):
        self.death["event"]["weapon"] = "rocketlauncher"
        self.assertEqual(self.result(), "unsupported_or_ordinary")

    def test_missing_transition(self):
        self.updates.pop(1)
        self.assertEqual(self.result(), "incomplete_transitions")
