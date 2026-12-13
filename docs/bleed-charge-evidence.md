# A18 bleed and A08 charge evidence

## Bleed audit

Run the offline probe on complete, unmodified toolkit exports in packet order.

```
python -B tools/bleed_probe.py path/to/export [another/export ...]
python -B -m unittest discover -s tools -p test_bleed_probe.py
```

Each output line describes one archive and its capture class. Keep archives
separate, including different recordings of the same match. Only a server-clock
death marked bleed_kill and custom 34 with a single matching prior lethal
custom 34 hurt is credited. The two records must agree on attacker and victim
user IDs, demo and server ticks and packet sequence. Other damage or another
death for the victim at the same server tick disqualifies the case. Flag bit
32 excludes feigns. Positive-health hurt counts overlap feigns. These checks
attribute the final damage only. They cannot recover which earlier attack
applied a bleed or establish the player's recording perspective.

In 115 complete STV exports there were 13,483 bleed hurts (13,437 with
positive health), 25,648 other deaths and 58 marked bleed deaths. Three
examples from demo 1477786 illustrate the results.

| Verdict | Count | Demo tick | Server tick | Attacker to victim | Evidence |
| --- | ---: | ---: | ---: | --- | --- |
| Lethal bleed | 45 | 63819 | 132093 | 5 to 17 | Single matching lethal hurt |
| Feigned | 12 | 30522 | 98796 | 5 to 21 | Flags 33 and 83 health left |
| Competing events | 1 | 72723 | 140997 | 5 to 13 | Custom 54 left 3 health before lethal custom 34 in the same packet |

The last exclusion is deliberately conservative. Both hurts came from the
same player. These are event counts in the screened corpus, without independent
clip labels or real POV validation.

## Charge movement controls

For the following STV examples, filter state_samples.ndjson by the stated
user ID, inclusive demo ticks and server clock. Require consecutive demo
and server ticks, a stable entity and Steam identity, alive in-PVS Demoman
and shield_charging throughout. Read on_ground and blast_jumping directly.
Rise is peak position Z minus the first Z. Speeds are rounded.

| Demo | User | Demo ticks | Observations |
| --- | ---: | --- | --- |
| 1499647 | 35 | 50092–50104 | Eight grounded samples then five airborne. Rise 46, peak vertical speed 398, no blast flag. |
| 1499647 | 35 | 54445–54450 | Six airborne with blast flag, peak vertical speed 699. |
| 1499769 | 19 | 1017–1068 | Already airborne for all 52, rise 232, peak vertical speed 599, no blast flag. |
| 1499769 | 19 | 108201–108228 | All 28 grounded immediately before shield kill of user 8 at 108229. |

The first three segments have no linked shield or decapitation kill in the
next 24 ticks. Segments can be fragments of longer charges. Neither velocity
nor the absence of blast flags establishes ramp contact or rules out a jump.
Keep these as controls only. No confirmed trimp kill or production tag follows.
