import json
from pathlib import Path
import sys
from tempfile import TemporaryDirectory
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from probe_ubersaw import Change, audit_export, classify


ACTIVE, OWNER, ITEM, CHARGE, RELEASE, HEALING = "1", "2", "3", "4", "5", "6"
TARGET = "9"
PLAYER, BONESAW, MEDIGUN = 10, 20, 30
ANIMATION = 40
MEDIC_HANDLE = 7 << 11 | 2
SAW_HANDLE = 12 << 11 | 200
MEDIGUN_HANDLE = 13 << 11 | 201


def delta(index, server_class, props, serial=None):
    return {
        "entity_index": index, "server_class": server_class, "in_pvs": True,
        "update_type": 0 if serial is None else 2, "serial_number": serial,
        "props": [{"identifier": field, "value": value} for field, value in props.items()],
    }


def table(name, fields):
    return {"name": name, "props": [{"identifier": key, "name": field} for key, field in fields.items()]}


def write_rows(file, rows):
    file.write_text("".join(json.dumps(row) + "\n" for row in rows), encoding="utf-8")


def packet(tick, *messages):
    return {"type": "Message", "tick": tick, "messages": [{"type": "NetTick", "tick": tick}, *messages]}


def entity_message(*entities):
    return {"type": "PacketEntities", "entities": entities, "removed_entities": []}


def fixture(root, *, hit=True, swing=False, item=37, lethal_item=None, before=0.3, after=0.55,
            owner=MEDIC_HANDLE, release=0, healing=0):
    (root / "manifest.json").write_text(json.dumps({
        "demo_capture": {"classification": "stv"}, "parser_reported_incomplete": False, "server_tick_interval": 0.015,
    }), encoding="utf-8")
    tables = {
        "type": "DataTables",
        "server_classes": [{"id": key, "name": name} for key, name in [
            (PLAYER, "CTFPlayer"), (BONESAW, "CTFBonesaw"), (MEDIGUN, "CWeaponMedigun"), (ANIMATION, "CTEPlayerAnimEvent"),
        ]],
        "tables": [
            table("DT_BaseCombatCharacter", {ACTIVE: "m_hActiveWeapon"}),
            table("DT_BaseCombatWeapon", {OWNER: "m_hOwner"}),
            table("DT_ScriptCreatedItem", {ITEM: "m_iItemDefinitionIndex"}),
            table("DT_TFWeaponMedigunDataNonLocal", {CHARGE: "m_flChargeLevel"}),
            table("DT_WeaponMedigun", {RELEASE: "m_bChargeRelease", HEALING: "m_bHealing", TARGET: "m_hHealingTarget"}),
            table("DT_TEPlayerAnimEvent", {"7": "m_hPlayer", "8": "m_iEvent"}),
        ],
    }
    sign_on = entity_message(
        delta(2, PLAYER, {ACTIVE: MEDIGUN_HANDLE if healing else SAW_HANDLE}, serial=7),
        delta(3, PLAYER, {}, serial=8),
        delta(200, BONESAW, {OWNER: owner, ITEM: item}, serial=12),
        delta(201, MEDIGUN, {OWNER: MEDIC_HANDLE, ITEM: 29, CHARGE: before, RELEASE: release,
                            HEALING: healing, TARGET: (8 << 11 | 3) if healing else 2097151}, serial=13),
    )
    hurt = {"attacker": 5, "user_id": 6, "weapon_id": 11, "custom": 0,
            "damage_amount": 65, "health": 20 if lethal_item is None else 0}
    event = {"type": "GameEvent", "event_type": "player_hurt", "event": hurt}
    charge = entity_message(delta(201, MEDIGUN, {CHARGE: after}))
    messages = [charge] + ([event] if hit else [])
    events = [{"event_type": "player_hurt", "event": hurt, "packet_sequence": 2, "event_index_in_packet": 2,
               "tick_namespace": "server", "server_tick": 102, "demo_tick": 20}] if hit else []
    if lethal_item is not None:
        death = {"attacker": 5, "user_id": 6, "weapon_id": 11, "weapon": "ubersaw",
                 "weapon_def_index": lethal_item, "custom_kill": 0}
        messages.append({"type": "GameEvent", "event_type": "player_death", "event": death})
        events.append({**events[0], "event_type": "player_death", "event": death, "event_index_in_packet": 3})
    if swing:
        messages.append({"type": "TempEntities", "events": [{
            "class_id": ANIMATION, "fire_delay": 0,
            "props": [{"identifier": "7", "value": MEDIC_HANDLE}, {"identifier": "8", "value": 0}],
        }]})
    write_rows(root / "packets.ndjson", [
        tables, packet(100, sign_on), packet(102, *messages),
        *(packet(tick) for tick in range(107, 143, 5)),
    ])
    write_rows(root / "events.ndjson", events)
    write_rows(root / "state_samples.ndjson", [
        {"packet_sequence": 1, "server_tick": 100, "removed_players": [], "players": [
            {"user_id": 5, "entity_id": 2, "class": "medic", "team": "Red", "health": 100,
             "life_state": "alive", "in_pvs": True, "weapon_handles": [0, MEDIGUN_HANDLE, SAW_HANDLE]},
            {"user_id": 6, "entity_id": 3, "class": "soldier", "team": "Blue", "health": 85,
             "life_state": "alive", "in_pvs": True, "weapon_handles": []},
        ]}
    ])


class UbersawProbeTests(unittest.TestCase):
    def run_fixture(self, edit=None, **overrides):
        with TemporaryDirectory() as directory:
            root = Path(directory)
            fixture(root, **overrides)
            if edit:
                edit(root)
            before = {path.name: path.read_bytes() for path in root.iterdir()}
            result = audit_export(root)
            self.assertEqual(before, {path.name: path.read_bytes() for path in root.iterdir()})
            return result

    def test_known_nonlethal_damage_and_charge_are_joined_by_packet_and_owner(self):
        out = self.run_fixture()
        self.assertEqual(out["counts"], {"corroborated-gain": 1})
        (hit,) = out["hits"]
        self.assertTrue(hit["victim_survived_hit"])
        self.assertEqual(hit["charge_after"], 0.55)

    def test_shared_bonesaw_id_and_mismatched_owner_do_not_enter_attribution(self):
        for overrides in ({"item": 8}, {"owner": 8 << 11 | 3}):
            with self.subTest(overrides=overrides):
                out = self.run_fixture(**overrides)
                self.assertEqual(out["potential_bonesaw_hits"], 1)
                self.assertEqual(out["hits"], [])

    def test_lethal_event_can_supply_missing_item_but_cannot_override_weapon_evidence(self):
        out = self.run_fixture(item=None, lethal_item=37)
        self.assertEqual(out["counts"], {"corroborated-gain": 1})
        self.assertEqual(out["hits"][0]["item_evidence"], "same_packet_death")
        self.assertFalse(out["hits"][0]["victim_survived_hit"])
        self.assertEqual(self.run_fixture(item=8, lethal_item=37)["hits"], [])
        self.assertEqual(self.run_fixture(item=None)["hits"], [])

    def test_lethal_fallback_rejects_a_death_missing_from_the_raw_packet(self):
        def remove_packet_death(root):
            file = root / "packets.ndjson"
            packets = list(map(json.loads, file.read_text(encoding="utf-8").splitlines()))
            packets[2]["messages"].pop()
            write_rows(file, packets)

        out = self.run_fixture(edit=remove_packet_death, item=None, lethal_item=37)
        self.assertEqual(out["hits"], [])

    def test_charge_cap_and_clipped_gain_are_distinct(self):
        self.assertEqual(self.run_fixture(before=1, after=1)["counts"], {"at-cap": 1})
        self.assertEqual(self.run_fixture(before=0.92, after=1)["counts"], {"corroborated-gain": 1})
        self.assertEqual(self.run_fixture(before=0.995, after=1)["counts"], {"corroborated-gain": 1})

    def test_healing_and_deployment_are_real_input_controls(self):
        healing = self.run_fixture(hit=False, before=0.12, after=0.126, healing=1)
        self.assertEqual(healing["control_counts"], {"ordinary-healing": 1})
        drained = self.run_fixture(hit=False, before=0.92, after=0.91, release=1)
        self.assertEqual(drained["control_counts"], {"deployment-drain": 1})
        self.assertEqual(self.run_fixture(before=0.92, after=0.91, release=1)["counts"], {"deployment-or-drain": 1})

    def test_a_no_contact_swing_cannot_claim_an_unexplained_jump(self):
        out = self.run_fixture(hit=False, swing=True)
        self.assertEqual(out["counts"], {})
        self.assertEqual(out["control_counts"], {})
        stable = self.run_fixture(hit=False, swing=True, after=0.3)
        self.assertEqual(stable["control_counts"], {"swing-without-observed-player-damage": 1})

    def test_swing_with_intervening_release_is_not_a_stable_control(self):
        def release_during_swing(root):
            file = root / "packets.ndjson"
            packets = list(map(json.loads, file.read_text(encoding="utf-8").splitlines()))
            packets[3]["messages"].append(entity_message(delta(201, MEDIGUN, {RELEASE: 1})))
            packets[4]["messages"].append(entity_message(delta(201, MEDIGUN, {RELEASE: 0})))
            write_rows(file, packets)

        out = self.run_fixture(edit=release_during_swing, hit=False, swing=True, after=0.3)
        self.assertEqual(out["control_counts"], {})

    def test_team_change_between_player_sample_and_contact_withholds_credit(self):
        def team_change(root):
            file = root / "events.ndjson"
            (hurt,) = map(json.loads, file.read_text(encoding="utf-8").splitlines())
            change = {"event_type": "player_team", "event": {"user_id": 5, "team": 3}}
            boundary = {**hurt, **change, "server_tick": 101, "event_index_in_packet": 1}
            moved_hurt = {**hurt, "packet_sequence": 3}
            write_rows(file, [boundary, moved_hurt])
            file = root / "packets.ndjson"
            packets = list(map(json.loads, file.read_text(encoding="utf-8").splitlines()))
            packets.insert(2, packet(101, {"type": "GameEvent", **change}))
            write_rows(file, packets)

        out = self.run_fixture(edit=team_change)
        self.assertEqual(out["counts"], {"ambiguous-competing-evidence": 1})

    def test_ambiguous_healing_or_multi_contact_has_no_credit(self):
        samples = [Change(8, 20, 0.2, 0.45, False, False, False, MEDIC_HANDLE, None)]
        for keyword in ("active_healing", "overlap"):
            self.assertEqual(classify(0.2, samples, hit=True, **{keyword: True}),
                             "ambiguous-competing-evidence")


if __name__ == "__main__":
    unittest.main()
