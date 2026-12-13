"""A14 sensitivity experiment on saved candidates. Never rewrites inputs."""
import json
import math
from pathlib import Path

VERSION = 'sensitivity-v1'
# Illustrative equal-sized perturbations, never production defaults.
WEIGHTS = {'competitive': {'medic_pick': 3}, 'pub': {'multi_kill': 3}}


def score(row, context, *, confident=False):
    base = row['overall_score']
    if not math.isfinite(base):
        raise ValueError('invalid candidate score')
    weights = WEIGHTS.get(context, {}) if confident is True else {}
    return base + sum(delta for tag, delta in weights.items() if tag in row['tags'])


def compare(path):
    seen = set()
    with path.open('rb') as stream:
        for row in map(json.loads, stream):
            key = (row['source_demo'], row['candidate_id'])
            if key in seen:
                raise ValueError('duplicate candidate identity')
            seen.add(key)
            yield dict(version=VERSION, demo=Path(key[0]).name, candidate=key[1],
                       original=row['overall_score'], ticks=row['point_of_kill_ticks'],
                       competitive=score(row,'competitive',confident=True),
                       pub=score(row,'pub',confident=True),
                       fallback=score(row,'unknown'))


if __name__ == '__main__':
    import sys
    for filename in sys.argv[1:]:
        for result in compare(Path(filename)):
            print(json.dumps(result))
