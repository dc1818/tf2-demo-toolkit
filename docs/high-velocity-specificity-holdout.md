# A01 false-positive check at 550 units/s

December 3, 2026. The [jump and knockback holdout](high-velocity-motion-enriched-holdout.md)
flagged eight of ten visibly fast SourceTV kills at 550 units/s. It had one
ordinary-looking clip above that cutoff by position, with no comparable
raw velocity observations. This follow-up deliberately selects clips
with the position and velocity evidence needed to trigger a flag before
asking whether the motion looks fast.

## SourceTV selection

The position screen required a hitscan-coded death and exactly one
matching lethal hurt for the same shooter, victim and weapon in the
same packet. The second pass required the shooter as inflictor and an
unambiguous, undelayed bullet effect for that shooter and weapon. It then
used the existing six-tick minimum span, origin timing, direction and
velocity checks at the SourceTV firing tick. The reduced screening export
was checked against a full export from a retained fixture. The event,
player and state files matched byte for byte.

The screen covered 49 of 60 candidate recordings. The remaining 11
downloads were unavailable after retry. The 49 SourceTV files contained
6,028 hitscan-coded deaths, of which 5,510 had the required lethal hurt
row. The position screen found ten minima from 550 to 599 and seven at
or above 600. Six passed the full firing-cue and corroboration checks at
550. Four were in the 550–599 band and two were at or above 600.

The selection prioritizes corroborated minima from 550 to 599 units/s.
Where available, it favors a grounded shooter with no blast-jumping state
and a narrower range of step speeds. Below-cutoff and at-or-above-600 clips
provide controls. This is a stress test of the flag at 550 with selected
motion and controls. The counts describe this panel.
[SourceTV archive and API](https://demos.tf/api)

The replay reviewer saw shuffled aliases, with labels sealed before the
readout. A fast label requires visibly rapid translation relative to
fixed map features at the firing cue. Obscured movement or a camera
change can leave the label uncertain.

The first panel contained nine clips. One more 550–599 example from
a recovered download went into a blinded follow-up with two
below-cutoff controls from the same match.

## Blinded cutoff results

| Selection | Visually fast | Visually ordinary | Visually uncertain |
| --- | ---: | ---: | ---: |
| Corroborated at 550 with a minimum below 600 | 3 | 0 | 1 |
| Corroborated at 600 | 2 | 0 | 0 |
| Below 550 controls | 1 | 5 | 0 |

At 550 the audit flagged five of the six visibly fast clips and the one
uncertain clip. At 600 it flagged two of the six visibly fast clips.
Both cutoffs flagged zero of the five visually ordinary clips. The
uncertain flag had a position range of 584.5–650.5 units/s and six
agreeing velocity comparisons. The view pitched up near the shot,
obscuring the rate of translation. The follow-up kill was labeled
fast at 582.5–641.5 units/s, with six agreeing comparisons. Its two
controls were labeled ordinary.

All five ordinary-looking clips had position minima below 550. This
panel offers another check of the flags on visibly fast motion. It
leaves the risk of ordinary-looking motion above the cutoff unresolved.
The production cutoff remains open.

Five selected clips matched a local POV. All five agreed on their
position step ranges at the common SourceTV firing tick, and three
had the full firing cue in both captures. The paired POV windows
contained zero comparable raw velocity vectors.

## Recorder-side check

Public roster metadata identified candidate Scout and Soldier matches.
Seven local POV recordings were checked directly. Four contained 72
recorder-credited hitscan deaths in their local event streams. The
same-match join verified 20 recorder kills, of which 18 passed the full
SourceTV firing-cue check. All 18 corresponding POV packets contained
the matching lethal hurt. The SourceTV and POV event keys and local files
remain in the private working data.

All 18 had one qualifying increase in the owned weapon's
`m_flLastFireTime`. The capture supplied the full entity handle and the
expected weapon class. The updates omitted the item definition, so an
initial exact-item check returned zero. The follow-up required the
explicitly observed handle and class and checked for a contradictory
item definition. This covers 13 Scattergun and five Soldier Shotgun kills.

The audit selected the update from the POV first. It required a finite
positive increase across two explicit values for the same weapon
lifetime, in a packet at or before the POV death packet and within six
recorded server ticks of the death. The packet's recorded tick matched
the SourceTV firing cue in all 18 cases. Eleven updates were in the POV
death packet. Seven were two to twelve packet records earlier. Expanding
the neighborhood to 18 ticks in either direction found no competing
same-family updates in these 18 cases. The matched POV death packets
carried zero of the complete bullet-effect firing cues used for SourceTV.

The control group tested 26 matched kills made with a different weapon.
Twelve had the tested Scattergun or Shotgun class in the local inventory.
None of those 12 carried a qualifying update for that class in the
six-tick window. This checks whether an unrelated death can pick up
a nearby update from the tested weapon.

This extends the [recorder-side revolver check](high-velocity-recorder-hitscan.md)
to two more hitscan weapon families. The result supports identifying
these shots through the recorder's owned weapon updates. The raw
floating timestamp remains on its recording clock. Alignment here uses
the packet's recorded server tick.

All six replay sessions verified `volume 0.05`, restored their isolated
profiles and display snapshots, and closed TF2.
