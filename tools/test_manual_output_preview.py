import json
from pathlib import Path, PureWindowsPath as Win
import subprocess
import sys
import tempfile
import unittest

import manual_output_preview as preview


MANUAL = dict(candidate_id="123", demo_file="match.dem", schema_version=7,
              start_tick=70, end_tick=200, telemetry_log="tf2_demo_toolkit_recording.log",
              output_directory="C:/Clips/Videos/Manual HLAE/Airshot",
              campath_file="C:/Clips/Videos/Manual HLAE/Airshot/match__123__t70-200__20261212_001200_100__camera_path.xml")
BATCH = dict(candidate_id="123", recording_key="a"*64, demo_signature="demo",
             clip_start_tick=70, clip_end_tick=200, output_path="C:/Clips/Videos/clip.mp4",
             output_fingerprint="media", completed_utc="2026-12-12T12:00:00Z")


class ManualPreview(unittest.TestCase):
    def test_shared_candidate_and_legacy(self):
        self.assertEqual(preview.classify(MANUAL), "manual")
        self.assertEqual(preview.classify(BATCH), "automatic")
        old = BATCH.copy()
        old["recorded_utc"] = old.pop("completed_utc")
        self.assertEqual(preview.classify(old), "automatic")
        for item in [None, {}, dict(output_path=MANUAL["campath_file"]), {**MANUAL, **BATCH},
                     dict(MANUAL, schema_version=6), dict(BATCH, recording_kind="manual"),
                     dict(MANUAL, end_tick=70), dict(BATCH, output_fingerprint="")]:
            self.assertEqual(preview.classify(item), "unknown")

    def test_all_formats_and_repeated_sessions(self):
        reserved = set()
        for fmt in preview.FORMATS:
            for _ in range(2):
                result = preview.plan(dict(MANUAL, demo_file="../CON:.dem"), fmt, 3, reserved)
                for name in result["takes"]:
                    self.assertEqual(Win(name).parent, Win("Videos/Manual HLAE"))
                    self.assertEqual(name.endswith("_sequence"), "Image" in fmt)
                    self.assertNotIn(":", name)
                for name in result["support"].values():
                    self.assertEqual(Win(name).parent.parent, Win("Manual Sessions"))
        self.assertEqual(len(reserved), 7*2*4)
        with self.assertRaises(ValueError):
            preview.plan(BATCH, "AVI - Raw", 2, reserved)

    def test_existing_collision_and_cli_read_only(self):
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            session = root / "director_session.json"
            session.write_text(json.dumps(MANUAL))
            index = root / "recorded_clip_index.ndjson"
            index.write_text(json.dumps(BATCH) + "\n{bad")
            existing = preview.plan(MANUAL, "AVI - Raw", 2, set())["takes"][1]
            path = root.joinpath(*Win(existing.upper()).parts)
            path = root / "Videos/Manual HLAE" / path.name
            path.parent.mkdir(parents=True)
            path.write_bytes(b"existing take")

            def snapshot():
                return {p: p.read_bytes() if p.is_file() else None for p in root.rglob("*")}

            before = snapshot()
            output = json.loads(subprocess.check_output([
                sys.executable, "-B", preview.__file__, tmp, "--session", str(session),
                "--index", str(index), "--format", "AVI - Raw", "--takes", "2"]))
            self.assertEqual(before, snapshot())
            self.assertEqual(output["index_counts"], {"automatic": 1, "unknown": 1})
            self.assertNotIn(existing, output["sessions"][0]["takes"])
