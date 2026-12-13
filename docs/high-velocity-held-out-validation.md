# A01 held-out movement validation

December 1, 2026. This pass used two recordings outside the [four-demo audit](high-velocity-source-capability.md) and the [17-nomination playback review](high-velocity-playback-review.md). The existing 600-unit rule missed all three visually fast examples in the independent selection. The evidence supports revising and testing the measurement window before enabling a native tag.

## Sample and review

| Fixture | Eligible kills | Systematic sample | Blast-condition sample | Projectile-weapon sample | Clips reviewed |
| --- | ---: | ---: | ---: | ---: | ---: |
| Local Ashville POV | 14 | 6 | 1 | 5 | 12 |
| SourceTV 1536975, Product | 218 | 6 | 2 | 4 | 12 |

The local fixture was the newest recording in the local TF2 demo folders at selection time. The server-info client slot mapped to the local player in the POV export. The separate SourceTV fixture came from the public demos.tf API listing for Product. [SourceTV 1536975](https://api.demos.tf/demos/1536975)

Eligible events had distinct positive attacker and victim IDs in live rounds. The local POV sample used kills by the recording player. In each fixture, six clips were chosen evenly over event order. The other six were chosen from the remaining kills using a recent blast-jump condition first and projectile weapon names second. The selection was frozen before computing speed. The local fixture and its recording identifiers remain in the validation workspace.

The isolated TF2 client played and captured all 24 clips. Ordered frames around the kill were reviewed in shuffled order before opening the measurements. A case was marked visibly fast when nearby map geometry showed rapid translation of the attacking viewpoint around the kill. Aim turns, movement of other players and effects alone were insufficient. This was one qualitative review pass. The playback labels measure visible motion, and the numeric rule measures a short time span in decoded state. Configuration, custom files, and TF2 display settings matched before and after each playback session.

## Frozen rule results

The 600-unit rule used the existing corroboration requirement and a trailing position span of at least six ticks with repeated explicit velocity agreement. The 550 and 650 cutoffs kept the other requirements fixed. All three cutoffs gave the same acceptance counts.

| Fixture | Visibly fast | Visibly fast flagged | Ordinary | Ordinary flagged | Visually uncertain | Visually uncertain flagged |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Local POV | 1 | 0 | 10 | 0 | 1 | 1 |
| SourceTV | 2 | 0 | 9 | 0 | 1 | 0 |
| **Total** | **3** | **0** | **19** | **0** | **2** | **1** |

- The local fast clip showed a blast-driven rise and airborne travel. Its last qualifying span slowed to 527–534 game units per second around the kill. The local uncertain clip measured 711–724, with six agreeing explicit vectors. The viewpoint and explosion made that short retreat hard to judge visually.
- SourceTV tick 49,345 showed travel and descent over the yard. The last position span ranged from 570 to 614 units per second. At the 550 cutoff, it still had only one fresh corroborating vector, below the required two.
- SourceTV tick 58,210 showed a rapid rise and pass above the buildings. The final position steps ranged from about 184 to 1,459 units per second. The fastest step did not establish continuous speed, and the current rule did not corroborate it.

## Earlier-window check

The [motion provenance follow-up](high-velocity-motion-provenance.md) adds a reusable probe and checks the 180 ms window on a separate playback sample.

After unblinding, the same 600-unit and corroboration tests were applied at earlier endpoints while holding identity and visibility continuity through the kill. The local fast clip first gained corroboration eight ticks earlier, approximately 120 ms. Looking back up to 12 ticks, approximately 180 ms, caught that one case and flagged the same visually uncertain clip. Extending the search to 30 ticks, approximately 450 ms, added no other visually fast or ordinary flags. Both SourceTV misses remained.

The next validation should freeze the earlier-window variant on a fresh sample, review SourceTV velocity continuity where only one comparison could be made, and treat inconsistent position steps separately. With three visibly fast clips, two uncertain labels and an enriched sample, these counts do not establish population precision or recall. A01 remains an offline evaluation.
