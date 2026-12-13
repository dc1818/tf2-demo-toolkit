# A01 hitscan holdout with jumps and knockback

December 3, 2026. This follow-up keeps the 550 and 600 units/s cutoffs frozen.
The preceding [lethal holdout](high-velocity-lethal-holdout.md) found two
additional visibly fast kills at 550 and only one verified kill above 600
in the source screen.

## Pairing and firing cue

The sample starts with previously unused public SourceTV files and their
candidate local POV matches. Events needed the same map, shooter and victim
accounts, weapon, critical and damage flags, custom-kill type, and victim and
inflictor entity indices. Matches had to be unique in both directions within
six recorded server ticks. A candidate pair needed at least 12 fresh matches
to enter the screen. POV deaths used in the preceding lethal screen were
excluded before counting.

The pre-shot screen applies the same continuous position window as the
preceding holdout. A movement-context nomination came from the SourceTV
blast-jumping state, a recorded rocket or sticky jump in the last 48 ticks
with airborne state, or an airborne shooter who took at least 20 damage
from an identified explosive weapon in the last 30 ticks. These markers
describe the selection context. The sustained-window speed and velocity
corroboration are measured from the packets at the firing cue.

Of 41 candidate pairings, 35 met the match requirement and yielded 3,033
unique paired hitscan deaths. The first 22 accepted pairs produced 1,859
deaths. Thirteen older accepted pairs added 1,174 deaths and all three
position nominations at or above 600.

| SourceTV position band, units/s | Matched deaths screened | Strict lethal replays selected |
| --- | ---: | ---: |
| Under 500 | 2,645 | 4 |
| 500–549 | 6 | 1 |
| 550–599 | 8 | 8 |
| 600–649 | 2 | 1 |
| 650 or higher | 1 | 1 |
| Unknown | 371 | 0 |
| Total | 3,033 | 15 |

Thirty matched kills had one or both of the movement-context markers.
Both verified kills at or above 600 came from those 30. The third
position nomination at or above 600 failed the strict firing-cue check.
The selected clips span nine matches and include four with movement-context
markers.
[Process 1450948](https://api.demos.tf/demos/1450948),
[Metalworks 1450972](https://api.demos.tf/demos/1450972),
[Vigil 1481456](https://api.demos.tf/demos/1481456),
[Ashville 1509708](https://api.demos.tf/demos/1509708),
[Ashville 1522320](https://api.demos.tf/demos/1522320),
[Ashville 1522955](https://api.demos.tf/demos/1522955),
[Swiftwater 1526814](https://api.demos.tf/demos/1526814),
[Proot 1529824](https://api.demos.tf/demos/1529824),
[Proot 1529911](https://api.demos.tf/demos/1529911).

A selected SourceTV packet needed the shooter as the inflictor,
exactly one uniquely attributed and undelayed bullet effect for the same
weapon, and exactly one matching hurt row with no health remaining.
Both motion audits used the SourceTV cue tick. The differential check
repeated the paired POV audit at its own death tick when that tick differed.

## Visual review

The replay set was staged in two batches with selection seed `609550`.
Random aliases mixed the batches before a single reviewer labeled the
frame sheets. A fast label requires visibly rapid translation relative to
fixed map geometry at firing. Obscured cues or an unclear translation
rate can produce an uncertain label. The visual labels were saved before
opening case-level motion results.

## Cutoff results

All 15 clips were viewable. The counts below include only corroborated
flags, which require at least two distinct agreeing raw velocity
comparisons along with the position, direction and origin timing checks.

| Capture and cutoff | Visually fast, of 10 | Visually ordinary, of 4 | Visually uncertain, of 1 |
| --- | ---: | ---: | ---: |
| SourceTV at 550 units/s | 8 | 0 | 0 |
| SourceTV at 600 units/s | 2 | 0 | 0 |
| Paired POV at 550 units/s | 0 | 0 | 0 |
| Paired POV at 600 units/s | 0 | 0 | 0 |

The two blast-context kills above 600 both looked fast. Their SourceTV
position step ranges were 606.0–614.9 and 695.9–730.8 units/s, with six and
five agreeing velocity comparisons, respectively. The lower cutoff added
six visibly fast corroborated flags. Of the two remaining fast labels, one
had a sustained position minimum of 289.9 units/s and the other returned
`velocity-disagreement` at 550.

One visually ordinary example had a SourceTV position range of
559.8–602.1 units/s. It returned `position-only` at 550 in both captures.
The other three visually ordinary clips had minima below 550. This
sample shows an advantage for 550 with the existing corroboration
requirements. It provides limited evidence about ordinary-looking motion
with both a minimum above 550 and usable velocity observations.

## Paired firing cues and motion

All 15 POV matches contained a matching lethal hurt in the death packet.
Five also carried the full attributed firing cue. There were 13 POV
position windows with usable continuity at the common firing tick, and
12 agreed with their paired SourceTV step ranges to 0.1 units/s. The
POVs had zero comparable raw velocity vectors in the measured spans.

The 606.0–614.9 units/s kill had the full cue in both captures at the
same recorded tick. The 695.9–730.8 units/s kill had a lethal hurt in POV
and received the full cue in SourceTV. Its POV death packet was two
recorded ticks later. At that later tick, the POV still measured a
position minimum of 678.7 units/s.

The recorder identity resolved in each of the 27 distinct local POV
recordings. None credited the recorder with a hitscan kill in its event
stream. The direct recorder weapon-update check therefore had zero eligible
events. The [earlier revolver study](high-velocity-recorder-hitscan.md)
remains the direct test of that cue.

The direction of the SourceTV result repeats the previous lethal holdout
and supports 550 for continued SourceTV evaluation. The cutoff decision
still needs ordinary-looking cases with corroborated motion above 550 and
broader POV evidence.

All nine replay sessions verified console `volume 0.05`, matched the
isolated profile and display snapshots before and after capture, and
closed TF2. Local recordings, export bundles and matched event keys stay
local.
