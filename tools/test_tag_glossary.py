import unittest
from tag_glossary import REGISTRY, render


class GlossaryTests(unittest.TestCase):
    def test_legacy_tags_are_text(self):
        html = render({'<script>bad()</script>': 1})
        self.assertIn('&lt;script&gt;bad()',html)
        self.assertNotIn('<script>bad()',html)

    def test_registry_fields(self):
        self.assertTrue(all(all(fields) for fields in REGISTRY.values()))
        self.assertIn('uber_save_team_round_win_followup', REGISTRY)
        self.assertEqual(render({}).count('<td>'),5*len(REGISTRY))
