# Medic survival review (A09 and A10)

Run `python -B tools/medic_episodes.py EXPORT_DIR` on a complete SourceTV
export with events and state samples. Run `python -B tools/test_medic_episodes.py`
for the synthetic regressions. This standalone experiment has no app integration.

Each line of JSON reports one demo. Each episode groups overlapping five-second
windows for a single continuous Medic life. Inspect each anchor separately for
damage dealers in the two seconds before through one second after that hit.
A single recorded enemy can produce a surf-like candidate. Even four recorded
enemies would establish damage from four players, not coordination or intent.
Missing exact-packet teams, visibility gaps or omitted hurt events can reduce
coverage. No POV extrapolation has been tested.

| SourceTV demo | Episodes | Surf-like | Low HP recovery |
| --- | ---: | ---: | ---: |
| 1481403 | 2 | 1 | 1 |
| 1541130 | 4 | 3 | 1 |
| 1541163 | 3 | 3 | 1 |
| 1456723 | 2 | 1 | 1 |
| 1477827 | 1 | 0 | 1 |
| 1480406, 1490700, 1499647, 1526460 | 0 | 0 | 0 |
| Total | 12 | 8 | 5 |

Demo 1541163 at demo tick 45910 has both tags for user 8. Health fell to
30 and reached 78 five seconds later. Speed rose from 328 to 677 and maximum
displacement reached 541 units within 1.5 seconds. Only user 28 dealt recorded
enemy damage nearby. Demo 1541130 tick 71244 was excluded because the round
ended in the same packet.

These counts describe unreviewed candidates, not accuracy. No anchor had more
than two distinct recorded enemy damage dealers. Four-attacker coverage is
synthetic only. Verify the timeline and player perspective visually before
using any candidate as a label.
