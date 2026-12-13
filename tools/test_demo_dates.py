import os
from pathlib import Path
from tempfile import TemporaryDirectory
import unittest

from demo_dates import associations, offset, review


class DateReview(unittest.TestCase):
    def setUp(self):
        temp = TemporaryDirectory()
        self.addCleanup(temp.cleanup)
        self.path = Path(temp.name) / "2026-04-10_23-59-59.dem"
        self.path.write_bytes(b"fixture")
        os.utime(self.path, (1800000000, 1800000000))
        self.digest = review(self.path, {}, identify=True)["sha256"]
        self.row = [self.digest, "scrim", "Example", "S1", "2026-04-11T02:59:00+00:00", "team log"]
        self.links = associations([self.row])

    def test_copy_and_rename(self):
        copy = self.path.with_name("copy.dem")
        copy.write_bytes(self.path.read_bytes())
        os.utime(copy, (1900000000, 1900000000))
        a = review(self.path, self.links, offset("-03:00"))
        b = review(copy, self.links)
        self.assertNotEqual(a["modified_utc"], b["modified_utc"])
        self.assertEqual(a["associations"], b["associations"])
        self.assertEqual(a["status"], "user_verified")
        self.assertEqual(b["status"], "user_verified")
        self.assertIsNone(b["filename_time"])

    def test_no_offset_guessing(self):
        out = review(self.path, self.links)
        self.assertEqual(out["status"], "uncertain")
        self.assertIn("possible_date_conflict_unknown_zone", out["warnings"])
        self.assertEqual(out["associations"][0]["start"], self.row[4])

    def test_offset_conflict(self):
        self.assertIn("different_calendar_dates", review(self.path, self.links, offset("+01:00"))["warnings"])

    def test_multiple_assertions(self):
        links = associations([self.row, self.row, [self.digest, "match", "Other", "-", *self.row[4:]]])
        out = review(self.path, links, offset("-03:00"))
        self.assertEqual(len(out["associations"]), 2)
        self.assertIn("conflicting_associations", out["warnings"])

    def test_filename_does_not_identify_content(self):
        self.path.write_bytes(b"other")
        self.assertEqual(review(self.path, self.links)["associations"], [])
        self.assertEqual(review(self.path, {})["status"], "inferred")

    def test_no_filename_evidence(self):
        path = self.path.rename(self.path.with_name("12345.dem"))
        self.assertEqual(review(path, {})["status"], "unknown")
        bad = path.rename(path.with_name("2026-02-30_12-00-00.dem"))
        self.assertIn("invalid_filename_timestamp", review(bad, {})["warnings"])

    def test_old_filesystem_time_preserves_assertion(self):
        os.utime(self.path, (1000000000, 1000000000))
        result = review(self.path, self.links)
        self.assertIn("modified_before_match", result["warnings"])
        self.assertEqual(result["associations"][0]["start"], self.row[4])

    def test_reject_invalid_input(self):
        for i, value in [(0, "short"), (1, "unknown"), (4, "2026-04-11T02:59:00"), (5, "")]:
            row = self.row.copy()
            row[i] = value
            with self.assertRaises(ValueError):
                associations([row])
        self.path.write_bytes(b"")
        with self.assertRaises(ValueError):
            review(self.path, self.links)
