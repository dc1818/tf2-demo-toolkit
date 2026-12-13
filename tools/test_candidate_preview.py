from pathlib import Path
from tempfile import TemporaryDirectory
import json
import unittest

from candidate_preview import build, matches, render


class PreviewTests(unittest.TestCase):
    def setUp(self):
        self.temp = TemporaryDirectory()
        self.addCleanup(self.temp.cleanup)
        self.root = Path(self.temp.name)
        self.item = dict(source_demo='sample.dem', candidate_id='demo-key', attacker_user_id=42,
                         attacker_team='blu', attacker_class='scout', attacker_steam_id='id1',
                         clip_start_tick=1, clip_end_tick=5, point_of_kill_ticks=[2],
                         map_name='map', primary_tag='mark', overall_score=30, tags=['mark'])
        self.player = dict(user_id=42, team='Blue', steam_id='id1', entity_id=2, health=70,
                           life_state='alive', in_pvs=True, position=[1,2,3], velocity=[3,4,0])
        self.player['class'] = 'scout'
        self.manifest = dict(source_demo='sample.dem', demo_capture={'classification':'stv'},
                             parser_reported_incomplete=False, server_tick_interval=.015)

    def scan(self, players):
        (self.root/'manifest.json').write_text(json.dumps(self.manifest))
        (self.root/'frag_candidates.ndjson').write_text(json.dumps(self.item))
        with (self.root/'state_samples.ndjson').open('w') as out:
            for i,p in enumerate(players):
                print(json.dumps(dict(demo_tick=max(1,i), packet_sequence=i, server_tick=100+i,
                                      tick_namespace='server',players=[p])),file=out)
        return build([self.root], 2)[0]

    def test_ignores_initial_server_clock_and_keeps_gaps(self):
        p=self.player
        row=self.scan([p,p,dict(p,team='Red'),p])
        self.assertEqual([s[0] for s in row['samples']], [1,3])
        self.assertEqual(row['samples'][0][2],5)
        self.assertEqual(row['cues'],[2])

    def test_wrong_perspective(self):
        for key,value in [('class','spy'),('steam_id','id2'),('user_id',1),('in_pvs',False),
                          ('life_state','dead'),('team','Red')]:
            self.assertFalse(matches({**self.player,key:value},self.item))

    def test_identity_switch_without_steam_id(self):
        self.item.pop('attacker_steam_id')
        p=self.player
        self.assertEqual(self.scan([p,p])['identity'],'Demo user ID only')
        self.assertEqual(self.scan([p,p,dict(p,steam_id='id2')])['samples'],[])

    def test_bad_source(self):
        self.manifest['demo_capture']['classification']='pov'
        with self.assertRaises(ValueError):
            self.scan([])
        self.manifest['demo_capture']['classification']='stv'
        self.item['source_demo']='wrong.dem'
        with self.assertRaises(ValueError):
            self.scan([])

    def test_html_escape(self):
        self.assertNotIn('</script><script>alert',render([{'key':'</script><script>alert()'}]))
