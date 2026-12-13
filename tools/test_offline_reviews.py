import unittest
from copy import deepcopy
from drop_review import perspective, review
from profile_review import score


def packet():
    def event(seq, kind, **e):
        return dict(packet_sequence=seq, server_tick=seq, demo_tick=seq,
                    event_type=kind, event=e)
    pair = dict(user_id=3, attacker=8)
    return [event(1,'teamplay_round_active'),
            event(2,'player_spawn',user_id=3,team=2,**{'class':5}),
            event(2,'player_spawn',user_id=8,team=3,**{'class':2}),
            event(3,'medic_death',**pair,charged=True),
            event(3,'player_hurt',**pair,health=0,damage_amount=90),
            event(3,'player_death',**pair,death_flags=0)]


class DropTests(unittest.TestCase):
    def test_perspectives(self):
        drop, = review(packet())
        self.assertEqual(drop['result'],'charged_death_review')
        self.assertEqual([perspective(drop,t) for t in (2,3,None)],
                         ['own_team','enemy_team','unknown'])

    def test_ordinary(self):
        rows = packet()
        rows[3]['event']['charged'] = False
        self.assertEqual(list(review(rows)),[])

    def test_bad_evidence(self):
        for i,key,value in [(1,'class',4),(2,'team',2),(4,'health',1),
                            (4,'attacker',1),(5,'death_flags',32)]:
            rows = packet()
            rows[i]['event'][key] = value
            self.assertNotEqual(next(review(rows))['result'],'charged_death_review')

    def test_conflicts(self):
        for kind in ('teamplay_round_win','player_chargedeployed','player_team','player_death'):
            rows = packet()
            rows.append(dict(rows[-1],event_type=kind))
            self.assertNotEqual(next(review(rows))['result'],'charged_death_review')

    def test_no_active_round(self):
        self.assertEqual(next(review(packet()[1:]))['result'],'outside_verified_round')


class ProfileTests(unittest.TestCase):
    def test_profiles_do_not_mutate_or_double_count(self):
        row = dict(overall_score=23,tags=['medic_pick']*2)
        saved = deepcopy(row)
        self.assertEqual(score(row,'competitive',confident=True),26)
        self.assertEqual(score(row,'pub',confident=True),23)
        self.assertEqual(row,saved)

    def test_uncertain(self):
        row = dict(overall_score=21,tags=['multi_kill'])
        self.assertEqual(score(row,'pub',confident=True),24)
        self.assertEqual(score(row,'pub'),21)
        for mode in ('unknown','pug',None):
            self.assertEqual(score(row,mode,confident=True),21)
