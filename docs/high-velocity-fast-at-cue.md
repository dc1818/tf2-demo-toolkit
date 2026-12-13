# A01 visually fast motion at the hitscan firing cue

December 3, 2026. This checkpoint follows up on the [blinded hitscan review](high-velocity-hitscan-controls.md), which found fast approaches but no clearly fast movement at the firing cue. It uses fresh clip selections from three matched SourceTV and local POV recordings. [Product 1540045](https://api.demos.tf/demos/1540045), [Ashville 1540125](https://api.demos.tf/demos/1540125), [Ashville 1539634](https://api.demos.tf/demos/1539634)

## Selection and timing

Paired deaths using the established fingerprint of player identities, weapon and kill fields, and entity indices. Required a unique match in both directions within six recorded server ticks. The initial pool contained 465 bullet-damage deaths with a visible and recently sampled attacker in SourceTV. Nominated airborne attackers with recent explosive damage or an observed blast jump, additional airborne Scouts, and grounded controls. Selection used no measured velocity. Each included clip then had to satisfy the existing SourceTV same-packet bullet-effect and lethal-hurt check. The final sample was two blast or damage nominations, nine other airborne Scout cases and six grounded controls, with six, six and five clips from the three SourceTV recordings. The selected SourceTV packet ticks were equal to or up to five ticks earlier than the equivalent POV death packet ticks.

The isolated replay harness captured all 17 public clips. One reviewer examined shuffled frame sheets before the numeric motion probe ran. The visual approach spans 0.60–1.34 seconds and the near-cue review spans 1.41–1.60 seconds, around a nominal firing frame at 1.575 seconds. Later frames help distinguish continued motion from an aim change. Labels describe visible translation relative to nearby map features. They supply qualitative movement evidence.

| Visual window | Fast | Ordinary | Uncertain |
| --- | ---: | ---: | ---: |
| Approach | 3 | 12 | 2 |
| Near firing cue | 1 | 10 | 6 |

The near-cue positive was a Scout scattergun kill in public demo 1540045 at demo tick 71735. The viewpoint descends rapidly alongside the wall and porch through the visible muzzle flash. The other fast approaches remained uncertain near firing.

## Existing 600 units/s rule

Used the SourceTV effect packet tick as the common anchor in both captures. The alignment gives a shared evaluation tick and leaves independent POV firing time unresolved. Ran `evaluate` from `tools/probe_high_velocity.py` with the 600 units/s cutoff for its exact, fixed-lookback and retained-axis variants. For diagnosis, applied `audit_window` with retained axes at the common anchor and at fixed endpoints 180 and 360 ms earlier. Both measurements use the last continuous segment from samples strictly earlier than the common server tick and the capture's death packet. The earlier windows sample a shorter period than the visual approach.

All three existing variants returned the same classifications within each source. SourceTV reported `below-cutoff` for all 17 clips. The matched POV reported `below-cutoff` for 16 and `unknown-continuity` for one ordinary clip. Thus the sample had no ordinary flags and included one unmeasurable ordinary POV case.

The visibly fast Scout case had identical position step estimates in both captures at the shared anchor. SourceTV had six distinct agreeing raw velocity comparisons, no position conflicts, and timed origins in its final span. The POV had timed origins and zero comparable raw velocity vectors in the span ending at the common anchor, which preceded the POV death packet timestamp by two ticks.

| Fixed endpoint | Lowest–highest position step, both captures | Agreeing raw velocity comparisons, SourceTV / POV |
| --- | ---: | ---: |
| At common SourceTV firing-cue tick | 504.2–562.8 units/s | 6 / 0 |
| 180 ms earlier | 347.8–405.3 units/s | 6 / 0 |
| 360 ms earlier | 223.0–273.4 units/s | 6 / 0 |

For this case, the sampled position step averages increased across the three windows toward the shot. Every step average in the final window was below 600. SourceTV's raw velocity comparisons supported the displacement within the probe's matching tolerances. The cutoff explains why the existing rule withheld a flag on this visually fast case. An uncertain clip had a step estimate of 766.7 units/s and a minimum of 381.7 at its cue-aligned endpoint. The sustained-speed requirement withheld that case as well.

As a timing check, the POV exact span measured 521.5–571.5 units/s at one tick after the common anchor and 529.7–588.1 units/s at the POV death packet's recorded tick, two ticks after the anchor. Both spans also returned `below-cutoff`. These alternate endpoints test the observed packet offset and leave the POV firing instant unresolved.

One qualitative positive is enough to identify the limiting condition in this clip. It leaves sensitivity for sustained motion at or above 600 units/s and the choice of an A01 cutoff open.

The task-specific replay harness executed `volume 0.05` before playback. The live console confirmed the value for each replay, and the isolated configuration, custom files and display settings matched their before snapshots after exit. Original POV files, their extracts and the private event pairings stay local.
