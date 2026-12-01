from dataclasses import replace
import json
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[1]))
from probe_high_velocity import Axis, Origin, Sample, evaluate, position_history, with_velocity


def trace(speeds, first_tick=10, raw=None):
    position = 0.0
    samples = []
    for index, speed in enumerate(speeds):
        tick = first_tick + index
        packet = 100 + tick
        position += speed * 0.015
        axes = tuple(Axis(tick, packet, v) for v in (speed, 0.0, 0.0))
        origins = (Origin(tick, packet, (position, 0.0)), Origin(tick, packet, (0.0,)))
        samples.append(Sample(tick, packet, 3, 100, (position, 0.0, 0.0), raw(index, axes) if raw else axes, origins))
    return samples


class ProbeTests(unittest.TestCase):
    def result(self, samples):
        return evaluate(samples, samples[-1].tick + 1, samples[-1].packet + 1, 0.015)

    def test_fast_and_ordinary(self):
        self.assertEqual(self.result(trace([720] * 8))["exact"].status, "corroborated")
        self.assertEqual(self.result(trace([300] * 8))["exact"].status, "below-cutoff")

    def test_lookback_only_recovers_motion_through_continuous_observation(self):
        samples = trace([725] * 9 + [300] * 7)
        verdict = self.result(samples)
        self.assertEqual(verdict["exact"].status, "below-cutoff")
        self.assertEqual(verdict["lookback"].status, "corroborated")
        self.assertEqual(verdict["lookback"].offset_ticks, 7)
        separated = [
            sample if i < 9 else replace(sample, segment_packet=119)
            for i, sample in enumerate(samples)
        ]
        self.assertEqual(self.result(separated)["lookback"].status, "below-cutoff")

    def test_carried_axis_can_support_only_matching_displacement(self):
        def consistent(_, axes):
            return (axes[0], Axis(0, 100, 0.0), axes[2])

        def inconsistent(_, axes):
            return (axes[0], Axis(0, 100, 150.0), axes[2])

        match = self.result(trace([720] * 8, first_tick=16, raw=consistent))
        self.assertEqual(match["exact"].status, "position-only")
        self.assertEqual(match["retained_axes"].status, "corroborated")
        self.assertGreater(match["retained_axes"].retained_comparisons, 1)
        mismatch = self.result(trace([720] * 8, first_tick=16, raw=inconsistent))
        self.assertEqual(mismatch["retained_axes"].status, "velocity-disagreement")

    def test_observation_from_previous_segment_is_rejected(self):
        def previous(_, axes):
            return (axes[0], Axis(1, 99, 0.0), axes[2])

        self.assertEqual(self.result(trace([720] * 8, raw=previous))["retained_axes"].status, "position-only")

    def test_future_and_missing_velocity_stay_unknown(self):
        def future(_, axes):
            return (Axis(axes[0].tick, axes[0].packet + 1, axes[0].value), axes[1], axes[2])

        self.assertEqual(self.result(trace([720] * 8, raw=future))["retained_axes"].status, "position-only")
        self.assertEqual(
            self.result(trace([720] * 8, raw=lambda _, axes: (axes[0], None, axes[2])))["retained_axes"].status,
            "position-only",
        )

    def test_staggered_changing_origin_is_unknown(self):
        samples = trace([720] * 8)
        mismatched = [
            replace(s, origins=(Origin(s.tick - 2, s.packet - 2, s.position[:2]), s.origins[1]))
            for s in samples
        ]
        result = self.result(mismatched)
        self.assertEqual(result["lookback"].status, "corroborated")
        self.assertEqual(result["retained_axes"].status, "unknown-origin-timing")
        self.assertEqual(result["retained_axes"].untimed_steps, 6)

    def test_death_packet_and_same_tick_are_excluded(self):
        samples = trace([300] * 7 + [2500, 2500])
        result = evaluate(samples, samples[-2].tick, samples[-2].packet + 1, 0.015)
        self.assertEqual(result["lookback"].status, "below-cutoff")

    def test_isolated_raw_spike_on_ordinary_path(self):
        def spike(index, axes):
            if index == 5:
                return (Axis(axes[0].tick, axes[0].packet, 1450), axes[1], axes[2])
            return axes

        case = self.result(trace([300] * 8, raw=spike))["retained_axes"]
        self.assertEqual(case.status, "below-cutoff")
        self.assertEqual(case.conflicts, 1)

    def test_position_step_conflict_is_not_repaired_into_fast_motion(self):
        def consistent(_, axes):
            return (Axis(axes[0].tick, axes[0].packet, 720.0), axes[1], axes[2])

        case = self.result(trace([720] * 6 + [1450, 720], raw=consistent))
        self.assertEqual(case["retained_axes"].status, "velocity-disagreement")
        self.assertEqual(case["retained_axes"].conflicts, 1)

    def test_provenance_lookback_cannot_cross_unexplained_jump(self):
        samples = trace([720] * 9 + [2400] + [300] * 7)
        result = self.result(samples)
        self.assertEqual(result["lookback"].status, "corroborated")
        self.assertEqual(result["retained_axes"].status, "unknown-discontinuity")
        self.assertEqual(result["retained_axes"].lookback_boundary_ticks, 8)

    def test_event_boundary_packet_cannot_seed_new_segment(self):
        states = [
            {
                "packet_sequence": packet, "server_tick": packet, "tick_namespace": "server",
                "removed_players": [], "players": [
                    {"entity_id": 3, "user_id": 7, "in_pvs": True, "life_state": "alive",
                     "health": 125, "position": [packet * 10.0, 0.0, 0.0]}
                ],
            }
            for packet in range(1, 6)
        ]
        death = {"event_type": "player_death", "packet_sequence": 5, "event_index_in_packet": 0,
                 "server_tick": 5, "event": {"attacker": 7, "user_id": 8}}
        for kind in ("player_spawn", "teamplay_round_start"):
            with self.subTest(kind=kind), tempfile.TemporaryDirectory() as directory:
                export = Path(directory)
                (export / "state_samples.ndjson").write_text("\n".join(map(json.dumps, states)))
                boundary = {"event_type": kind, "packet_sequence": 2, "event_index_in_packet": 1,
                            "event": {"user_id": 7}}
                history = position_history(export, [boundary, death], {(5, 0): death})[(5, 0)]
                self.assertEqual([sample.packet for sample in history], [3, 4])
                self.assertEqual([sample.segment_packet for sample in history], [3, 3])

    def test_raw_visibility_exit_restarts_axis_and_position_epoch(self):
        fields = [
            {"name": f"m_vecVelocity[{axis}]", "identifier": str(axis)} for axis in range(3)
        ]
        tables = {"type": "DataTables", "server_classes": [{"id": 2, "name": "CTFPlayer"}],
                  "tables": [{"name": "DT_LocalPlayerExclusive", "props": fields}]}

        def packet(tick, action, visible, props):
            return {
                "type": "Message",
                "messages": [
                    {"type": "NetTick", "tick": tick},
                    {"type": "PacketEntities", "entities": [
                        {"entity_index": 3, "server_class": 2, "update_type": action,
                         "in_pvs": visible, "props": props}
                    ]},
                ],
            }

        rows = [
            tables,
            packet(10, 2, True, [{"identifier": str(i), "value": i * 100} for i in range(3)]),
            packet(11, 1, False, []),
            packet(12, 2, True, [{"identifier": "0", "value": 710}]),
        ]
        with tempfile.TemporaryDirectory() as directory:
            export = Path(directory)
            (export / "packets.ndjson").write_text("\n".join(json.dumps(row) for row in rows))
            result = with_velocity(export, {(4, 0): [
                Sample(10, 1, 3, 1, (0., 0., 0.)),
                Sample(12, 3, 3, 1, (21., 0., 0.)),
            ]})[(4, 0)]
        self.assertEqual(result[0].segment_packet, 1)
        self.assertEqual(result[1].segment_packet, 3)
        self.assertEqual(result[1].axes, (Axis(12, 3, 710), None, None))


if __name__ == "__main__":
    unittest.main()
