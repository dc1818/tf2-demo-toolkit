"""Build a local, read-only candidate preview from complete SourceTV exports."""
import argparse
from collections import Counter, defaultdict
from concurrent.futures import ThreadPoolExecutor
import json
import math
from pathlib import Path
import re
import time


def index(folder):
    manifest = json.loads((folder/'manifest.json').read_bytes())
    if manifest['demo_capture']['classification'] != 'stv' or manifest['parser_reported_incomplete'] is not False:
        raise ValueError('only complete SourceTV exports are supported')
    source = manifest['source_demo']
    interval = manifest['server_tick_interval']
    if not 0 < interval < 1:
        raise ValueError('invalid tick interval')
    by_tick = defaultdict(list)
    path = folder/'state_samples.ndjson'
    offset = 0
    with path.open('rb') as stream:
        for line in stream:
            # The first packet can carry the server clock in the demo tick field.
            match = re.match(rb'\{"demo_tick":(-?\d+),"packet_sequence":(\d+),', line)
            if match:
                tick, seq = map(int, match.groups())
            else:
                data = json.loads(line)
                tick, seq = data['demo_tick'], data['packet_sequence']
            if seq > 0:
                by_tick[tick].append(offset)
            offset += len(line)
    with (folder/'frag_candidates.ndjson').open('rb') as f:
        for item in map(json.loads, f):
            if item['source_demo'] != source:
                raise ValueError('candidate belongs to another demo')
            yield path, by_tick, interval, item


def team(s):
    return {'red':'red','blue':'blu','blu':'blu'}.get(s.lower())


def matches(player, item):
    return (player['user_id'] == item['attacker_user_id'] and player['user_id'] > 0
            and player['class'] == item['attacker_class'] and team(player['team']) is not None
            and team(player['team']) == team(item['attacker_team'])
            and player['life_state'] == 'alive' and player['health'] > 0 and player['in_pvs']
            and (not item.get('attacker_steam_id') or item['attacker_steam_id'] == player['steam_id']))


def preview(job):
    begin = time.perf_counter()
    path, offsets, interval, item = job
    start, end = item['clip_start_tick'], item['clip_end_tick']
    cues = sorted(set(item['point_of_kill_ticks']))
    if not cues or not 0 <= start <= cues[0] <= cues[-1] <= end or end-start > 20000:
        raise ValueError(f"invalid bounds for {item['candidate_id']}")
    series = []
    identities = set()
    with path.open('rb') as stream:
        for tick in range(start, end+1):
            positions = offsets.get(tick, ())
            if len(positions) != 1:
                continue
            if stream.tell() != positions[0]:
                stream.seek(positions[0])
            frame = json.loads(stream.readline())
            if frame['tick_namespace'] != 'server' or frame['server_tick'] is None:
                continue
            players = [p for p in frame['players'] if p['user_id'] == item['attacker_user_id']]
            if len(players) != 1 or not matches(players[0],item):
                continue
            p = players[0]
            identities.add((p['entity_id'],p['steam_id']))
            series.append([tick, p['health'], round(math.hypot(*p['velocity'])), *[round(x,1) for x in p['position']]])
    if len(identities) > 1:
        series = []
    row = dict(demo=Path(item['source_demo']).name, map=item['map_name'], key=item['candidate_id'],
               user=item['attacker_user_id'], role=item['attacker_class'], team=team(item['attacker_team']),
               tag=item['primary_tag'], score=item['overall_score'], tags=item['tags'], start=start, end=end,
               cues=cues, interval=interval, samples=series,
               identity=('unavailable' if not series else 'Steam ID matched' if item.get('attacker_steam_id')
                         else 'Demo user ID only'))
    return begin, time.perf_counter(), row


def build(folders, workers):
    jobs = [j for folder in folders for j in index(folder)]
    if not jobs:
        raise ValueError('no candidates')
    with ThreadPoolExecutor(max_workers=workers) as pool:
        results = list(pool.map(preview,jobs))
    rows = [r for _,_,r in results]
    if len({(r['demo'],r['key']) for r in rows}) != len(rows):
        raise ValueError('ambiguous demo name or duplicate candidate')
    peak = max(sum(a <= t < b for a,b,_ in results) for t,_,_ in results)
    print('Peak overlapping jobs',peak,'of',len(rows),'candidates',Counter(r['identity'] for r in rows),
          'matched frames',sum(len(r['samples']) for r in rows))
    return rows


def render(rows):
    data = json.dumps(rows, separators=(',',':'), allow_nan=False).replace('<',r'\u003c')
    return Path(__file__).with_name('candidate_preview.html').read_text(encoding='utf8').replace('__ROWS__',data)


if __name__ == '__main__':
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('output',type=Path)
    parser.add_argument('exports',nargs='+',type=Path)
    parser.add_argument('--workers',default=8,type=int)
    args = parser.parse_args()
    html = render(build(args.exports,args.workers))
    with args.output.open('x',encoding='utf8') as out:
        out.write(html)
