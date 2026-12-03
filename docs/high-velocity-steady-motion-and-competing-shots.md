# A01 steady motion and competing firing updates

December 3, 2026. This follow-up tests steady motion near the 550 units/s
cutoff and checks whether a previous shot can compete with the lethal
shot when reading the recorder's POV. It follows the
[false-positive and recorder cue check](high-velocity-specificity-holdout.md).

## Capture type and match identity

The SourceTV sample includes players from both teams. Each replay uses
the attacker from the verified SourceTV death event as its subject.
The recorder-side checks use local POVs whose captures identify the
recorder and whose matched shots are credited to that recorder. The
SourceTV and POV deaths had to match uniquely in both directions on
attacker and victim accounts, weapon and kill details, and recorded
server ticks within six ticks. The same-map captures needed at least
12 matched deaths before entering the recorder-side check.

## Steady movement near the cutoff

The public SourceTV screen covered 31 of 32 candidate recordings.
It counted 4,203 hitscan-coded deaths. Of those, 3,863 had exactly one
matching lethal hurt for the same shooter and weapon in the same packet.
The motion screen produced a measurable position window for 3,516.
Twelve had a position minimum at or above 550, and seven passed the
full SourceTV firing-cue and motion corroboration tests. The source queue
used the [demos.tf archive API](https://demos.tf/api).

The panel selected all six corroborated examples whose position step
spread was no more than 12 percent of the minimum over the same
trailing span used by the cutoff. All six were airborne. None of the
seven corroborated examples was grounded or had a steady horizontal
span under the screening rule of at most 20 percent vertical
displacement per step. Three below-cutoff controls balanced the blind
panel. The 550 and 600 cutoffs and raw-velocity requirements were fixed.

The compact screening export projected only the fields needed for
motion. On a retained fixture, its retained fields and packet positions
matched every one of 121,168 full-export state rows. Its event and
player files matched byte for byte. The final cue and velocity checks
used the full export.

| Blind review group | Fast | Ordinary | Uncertain | Unavailable |
| --- | ---: | ---: | ---: | ---: |
| Six steady airborne clips corroborated at 550 | 4 | 0 | 1 | 1 |
| Three below-550 controls | 0 | 2 | 1 | 0 |

At 600, two fast clips and one uncertain clip were corroborated. At 550,
four fast clips and one uncertain clip were corroborated among the
viewable clips. The one unavailable clip returned corroborated motion
at 550 in the data. Neither its original replay nor a shorter retry
produced frames close enough to the cue for visual review.

Both ordinary-looking clips measured below 550. The steady airborne
sample improves coverage of that motion pattern. It leaves the risk of
ordinary-looking motion above the cutoff unresolved and the production
cutoff open.

## Competing POV firing updates

Five new Heavy SourceTV matches yielded 54 joined recorder kills in
the tested weapon families. Fifty-two passed the strict SourceTV firing
cue. The reference group contains the 18 Scattergun and Soldier Shotgun
kills from the preceding checkpoint. For each observed increase in the
owned weapon's `m_flLastFireTime`, the audit used the packet's
recorded tick. It resolved the full owned weapon handle and expected
class, with any observed item definition checked for consistency.

The POV search used only updates observed through its death packet.
The window was measured backward from its recorded death tick.
Candidates were selected before comparing their recorded ticks with
the SourceTV cue.

| Backward window | Heavy kills with one candidate, of 52 | Heavy kills with multiple candidates, of 52 | Shotgun reference with multiple candidates, of 18 |
| --- | ---: | ---: | ---: |
| 6 ticks | 52 | 0 | 0 |
| 18 ticks | 0 | 52 | 0 |
| 42 ticks | 0 | 52 | 3 |
| 64 ticks | 0 | 52 | 14 |

At six ticks the unique candidate matched the SourceTV cue on all 52
Heavy kills and all 18 references. The Heavy sample included 39
Minigun kills and 13 Tomislav kills. At 18 ticks, each Heavy case had
two or three candidates. The previous update was seven to nine ticks
before the SourceTV firing cue. The latest candidate still matched in
every measured case, including under the wider windows.

Across the 66 competing windows at 64 ticks, the POVs supplied 398
alternate update times. At 360 of those times, SourceTV independently
showed an unambiguous effect for the same shooter and weapon. The
earlier shooter mapping was checked at the effect as well as at the
lethal cue, with round and player-lifecycle boundaries excluded.
These are comparisons within kill windows. One shot can contribute
to several nearby windows. Of the 360 confirmed comparisons, 190
included a same-packet nonlethal hurt for that shooter and weapon.
One included a different lethal outcome in that packet.

An offline check then removed the known aligned update from each of
the 52 Heavy histories to simulate a missing cue. The six-tick rule
returned zero candidates in all 52. At 18 ticks, taking the latest
remaining update would have selected an earlier shot in all 52.
Even requiring a unique candidate at 18 ticks would have selected
an earlier update in seven of the 52 modified histories. This is a
deletion stress test of the matching rule. The 52 original captures
all contained the aligned update.

The six capture sessions and the one recovery attempt verified console
`volume 0.05`, restored the isolated profile and display snapshots, and
closed TF2.
