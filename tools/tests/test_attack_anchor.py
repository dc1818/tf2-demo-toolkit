import json
from pathlib import Path
import sys
import tempfile
import unittest


sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from probe_attack_anchor import bullet_effects, snapshot_at_deaths


def entity(index, class_id, serial, action):
    return {"server_class": class_id, "entity_index": index, "serial_number": serial,
            "update_type": action, "in_pvs": action == 2, "props": []}


def entity_message(*entities):
    return {"type": "PacketEntities", "entities": entities, "removed_entities": []}


def game_event(kind, **fields):
    return {"type": "GameEvent", "event_type": kind, "event": fields}


def packet(*messages):
    return {"type": "Message", "messages": messages}


class AttackAnchorTests(unittest.TestCase):
    def test_bullet_fields_are_explicit_per_effect(self):
        def effect(props, delay=0):
            return {"class_id": 3, "fire_delay": delay,
                    "props": [{"identifier": name, "value": value} for name, value in props.items()]}

        shooter = {"p": 0, "w": 9}
        temp = {"type": "TempEntities", "events": [effect(shooter), effect({"p": 0}), effect(shooter, .03)]}
        counts, ambiguous = bullet_effects([temp], 3, {"p": "m_iPlayer", "w": "m_iWeaponID"})
        self.assertEqual(dict(counts), {(1, 9): 1})
        self.assertTrue(ambiguous)
        temp["events"] = [effect(shooter)]
        empty = {"type": "TempEntities", "events": []}
        self.assertFalse(bullet_effects([temp], 3, {"p": "m_iPlayer", "w": "m_iWeaponID"})[1])
        self.assertTrue(bullet_effects([temp, empty], 3, {"p": "m_iPlayer", "w": "m_iWeaponID"})[1])

    def test_death_message_rejects_removed_projectile_and_stale_player(self):
        tables = {"type": "DataTables", "server_classes": [
            {"id": 4, "name": "CTFGrenadePipebombProjectile", "data_table": "DT_TFProjectile_Pipebomb"},
            {"id": 5, "name": "CTFPlayer", "data_table": "DT_TFPlayer"},
        ], "tables": []}
        death = game_event("player_death", inflictor_ent_index=99, weapon_id=35)
        before = packet({"type": "NetTick", "tick": 40}, entity_message(entity(6, 5, 31, 2), entity(99, 4, 21, 2)))
        death_packet = packet({"type": "TempEntities", "events": []},
                              entity_message(entity(6, 5, 32, 2), entity(99, 4, 21, 3)),
                              death, entity_message(entity(99, 4, 22, 2)))
        key = (2, 1)
        with tempfile.TemporaryDirectory() as temporary:
            export = Path(temporary)
            (export / "packets.ndjson").write_text(
                "\n".join(json.dumps(row) for row in [tables, before, death_packet]), encoding="utf-8")
            result = snapshot_at_deaths(export, {key: {"event": death["event"], "server_tick": 42}},
                                       {key: (1, {"entity_id": 6, "weapon_handles": []})})[key]
        self.assertFalse(result["player_entity_observed"])
        self.assertIsNone(result["projectile"])

    def test_round_start_invalidates_projectile_slots_and_earlier_player_samples(self):
        tables = {"type": "DataTables", "server_classes": [
            {"id": 4, "name": "CTFProjectile_Rocket", "data_table": "DT_TFProjectile_Rocket"},
            {"id": 5, "name": "CTFPlayer", "data_table": "DT_TFPlayer"},
        ], "tables": []}
        death = game_event("player_death", inflictor_ent_index=99, weapon_id=22)
        alive = packet({"type": "NetTick", "tick": 40}, entity_message(entity(99, 4, 0, 2), entity(6, 5, 31, 2)))
        key_before, key_after = (2, 1), (3, 1)
        snapshot = (1, {"entity_id": 6, "weapon_handles": []})
        with tempfile.TemporaryDirectory() as temporary:
            export = Path(temporary)
            packets = [tables, alive, packet(game_event({"Unknown": 9}), death),
                       packet(game_event("round_start"), death)]
            (export / "packets.ndjson").write_text(
                "\n".join(json.dumps(row) for row in packets), encoding="utf-8")
            result = snapshot_at_deaths(export, {
                key_before: {"event": death["event"], "server_tick": 41},
                key_after: {"event": death["event"], "server_tick": 42},
            }, {key_before: snapshot, key_after: snapshot})
        self.assertEqual(result[key_before]["projectile"]["serial"], 0)
        self.assertIsNone(result[key_after]["projectile"])
        self.assertTrue(result[key_before]["player_entity_observed"])
        self.assertFalse(result[key_after]["player_entity_observed"])
