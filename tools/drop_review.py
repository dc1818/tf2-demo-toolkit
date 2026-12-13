"""Offline A15 charged Medic death review. No intent or fault inferred."""
from collections import defaultdict
from itertools import groupby
import json
from pathlib import Path

STOP = {'teamplay_round_start', 'teamplay_round_win', 'teamplay_win_panel',
        'teamplay_restart_round','round_end','tf_game_over'}
RESET = {'player_team','player_disconnect','player_changeclass','player_connect'}


def perspective(drop, team):
    if team not in (2, 3):
        return 'unknown'
    return 'own_team' if drop['team'] == team else 'enemy_team'


def review(rows):
    live = False
    roster = {}
    for seq, packet in groupby(rows, key=lambda r: r['packet_sequence']):
        by = defaultdict(list)
        for row in packet:
            by[row['event_type']].append(row)
        if STOP.intersection(by):
            live = False
            roster.clear()
        if 'teamplay_round_active' in by and not {'teamplay_round_win','teamplay_win_panel','tf_game_over','round_end'}.intersection(by):
            live = True
        for r in by['player_spawn']:
            e = r['event']
            roster[e['user_id']] = (e['team'], e['class'])
        for kind in RESET:
            for r in by.get(kind, []):
                roster.pop(r['event'].get('user_id'), None)
        for r in by['medic_death']:
            e = r['event']
            if e.get('charged') is not True:
                continue
            v, a = e['user_id'], e['attacker']
            team, cls = roster.get(v, (None,None))
            other = roster.get(a, (None,None))[0]
            result = dict(tick=r['demo_tick'], medic=v, attacker=a, team=team)
            def matches(kind):
                return [x['event'] for x in by[kind] if x['server_tick']==r['server_tick']
                        and x['event'].get('user_id')==v and x['event'].get('attacker')==a]
            deaths = matches('player_death')
            lethal = [h for h in matches('player_hurt') if h.get('health')==0 and h.get('damage_amount',0)>0]
            if not live or STOP.intersection(by):
                reason = 'outside_verified_round'
            elif not a or not v or cls!=5 or {team,other}!={2,3}:
                reason = 'unverified_roster'
            elif len(matches('medic_death'))!=1 or len(deaths)!=1 or len(lethal)!=1 or deaths[0].get('death_flags',32)&32:
                reason = 'unverified_death'
            elif any(x['event'].get('user_id')==v for x in by['player_chargedeployed']):
                reason = 'deployment_conflict'
            else:
                reason = 'charged_death_review'
            yield dict(result, result=reason)
        for r in by['player_death']:
            if not (r['event'].get('death_flags',32)&32):
                roster.pop(r['event']['user_id'], None)


def scan(folder):
    manifest = json.loads((folder/'manifest.json').read_bytes())
    if manifest['demo_capture']['classification']!='stv' or manifest['parser_reported_incomplete'] is not False:
        raise ValueError('complete SourceTV export required')
    with (folder/'events.ndjson').open('rb') as f:
        rows = [r for r in map(json.loads,f) if r.get('tick_namespace')=='server' and r.get('server_tick') is not None]
    return list(review(sorted(rows,key=lambda r:(r['packet_sequence'],r['event_index_in_packet']))))


if __name__=='__main__':
    import sys
    for arg in sys.argv[1:]:
        print(json.dumps(dict(export=Path(arg).name, findings=scan(Path(arg)))))
