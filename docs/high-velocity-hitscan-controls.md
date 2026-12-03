# A01 hitscan timing controls and movement review

December 3, 2026. This follow-up checks the [recorder-side revolver cue](high-velocity-recorder-hitscan.md) when nearby attacks could compete for the same kill. It also compares independently reviewed motion clips with the existing A01 probe. The capture sources are the public Upward and Product matches and their locally paired POV exports. [Upward 1525384](https://api.demos.tf/demos/1525384), [Upward 1525370](https://api.demos.tf/demos/1525370), [Product 1540100](https://api.demos.tf/demos/1540100)

## Competing shot controls

Keep the previously specified POV-only rule for picking a recorder revolver cue. Require one explicit fire-time delta in the six server ticks through the POV death packet, on a fully identified owned revolver, then check its packet tick against SourceTV. To measure the effect of widening the window, repeat candidate counting up to 60 ticks before the death, then 60 ticks on either side. Separately, scan the SourceTV `DT_TEFireBullets` effects for the same shooter and weapon within 60 ticks of each lethal effect. Group the same-packet damage and death events by shooter, weapon and victim. Track ambiguous temporary-entity packets separately.

| POV candidate window | Nine recorder revolver kills | Twenty-two recorder knife controls |
| --- | --- | --- |
| Six ticks through death | All nine had one candidate and matched SourceTV | Zero candidates |
| Sixty ticks through death | Seven had two candidates and two had one | Zero candidates |
| Sixty ticks on either side | Eight had two candidates and one had one | Zero candidates |

When the known lethal update was withheld from each revolver case, the six-tick rule left all nine unresolved. The wider pre-death window still supplied a candidate for seven of them. SourceTV showed eight neighboring same-shooter, same-weapon effects 38–54 ticks from the lethal effect. Five showed nonlethal player damage, including one packet with ambiguous temporary-entity evidence. Three had no matching player damage. For those three, a six-tick check either side also found no recorded player or NPC damage, player death, or object destruction credited to the attacker. Close-up replay showed one apparent miss beside a player by the garage wall. Overlapping players and effects made the impact of the other two shots uncertain.

The same six-tick neighborhood behaves differently for faster weapons. Of 47 Product Heavy kills already associated with a SourceTV firing cue, four had another unambiguous same-shooter, same-weapon effect during the preceding six ticks. Two earlier shots had nonlethal player damage and two had no matching recorded player damage. This is a SourceTV effect comparison for Heavy and does not measure the availability of a local Heavy recorder weapon-time update.

## Blinded movement review

Selected 14 public hitscan kills with an existing SourceTV firing cue and a matched POV event. Used an alive, visible attacker sample from one to six ticks before death and nominated all five cases with recorded blast-jump state in the preceding 30 ticks. Drew four airborne Scout cases and five grounded cases from the remaining pool using seed `286003`, without using measured speed. Captured them in the isolated TF2 fixture, together with the three no-damage shot controls. One reviewer labeled shuffled frame sheets before opening the numeric movement data. The approach label comes from 0.55–1.43 seconds into the capture. The near-cue label uses 1.43–1.62 seconds around the nominal 1.575-second firing frame. The labels reflect visible translation of the attacker's viewpoint relative to fixed map features. Visual effects, abrupt camera turns and occlusion can make a label uncertain.

| Visual interval | Fast | Ordinary | Uncertain |
| --- | ---: | ---: | ---: |
| Approach | 3 | 9 | 2 |
| Near the cue | 0 | 10 | 4 |

Applied the [matched-anchor motion method](high-velocity-recorder-hitscan.md#a01-motion-at-the-paired-cue) with the same 600 units/s cutoff and the common SourceTV packet tick. Measurements use the last continuous segment before that tick. Compared the trailing span ending at the cue and fixed earlier endpoints at 180 and 360 ms. These packet windows cover less time than the visual approach window.

| Endpoint | SourceTV result across 14 | Paired POV result across 14 | Cases with two or more raw velocity agreements, SourceTV / POV |
| --- | --- | --- | ---: |
| At the cue | 14 below cutoff | 11 below cutoff, 3 unknown continuity | 9 / 0 |
| 180 ms earlier | 13 below cutoff, 1 unknown discontinuity | 10 below cutoff, 3 unknown continuity, 1 unknown discontinuity | 8 / 0 |
| 360 ms earlier | 12 below cutoff, 1 unknown continuity, 1 corroborated | 10 below cutoff, 3 unknown continuity, 1 position-only | 8 / 0 |

The probe did not corroborate any of the three visually fast approaches at these endpoints. The one corroborated SourceTV span, 360 ms before an Upward scattergun kill, had a minimum position step speed of 601.6 units/s. The matched POV found the same minimum and reported position-only evidence. The reviewer marked the approach ordinary and the near-cue motion uncertain for this clip. The visual label covers a longer interval than the measured span. None of the 14 clips was independently labeled fast near the cue, so this sample leaves fast-at-cue sensitivity unresolved.

The first capture batch stopped progressing at the map transition. The isolated instance was closed, its eight completed Product clips were recovered, and separate Upward sessions produced the other nine clips. All three restores matched the before snapshots for isolated configs, custom files and display settings. The recovery records were cleared. The local POV media, player identities and event keys remain local.
