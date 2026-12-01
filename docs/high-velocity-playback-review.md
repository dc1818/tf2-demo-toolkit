# A01 playback and motion review

December 1, 2026. Follow-up to the [four-demo source audit](high-velocity-source-capability.md) on the Ralph branch. All 17 nominations were traced to the decoded death event and the attacker's position and raw velocity observations. Five also received in-game review. The motion labels are evidence for evaluation. The A01 tag and scoring are still pending.

## Nomination ledger

The packet column is the zero-based packet sequence and the event's index within that packet. User and entity identify the credited attacker. The two identifiers are separate. Speed is the minimum normalized position-step speed in the qualifying span, in game units per second. Playback seeks use demo ticks. Duration and displacement use server ticks.

| Recording | Demo tick | Server tick | Packet / event | User / entity | Position speed | Packet evidence | In-game review |
| --- | ---: | ---: | --- | --- | ---: | --- | --- |
| SourceTV 1530633 | 59,033 | 84,092 | 59,026 / 3 | 11 / 10 | 685.1 | Repeated explicit agreement | Airborne movement in tight ramp fight |
| SourceTV 1530633 | 73,160 | 98,219 | 73,152 / 1 | 8 / 7 | 607.9 | Repeated explicit agreement | Airborne movement through indoor rocket exchange |
| SourceTV 1530633 | 82,138 | 107,197 | 82,130 / 1 | 11 / 10 | 655.4 | Repeated explicit agreement | Airborne crossing and descent toward a doorway |
| SourceTV 1530633 | 87,210 | 112,269 | 87,202 / 1 | 14 / 13 | 602.1 | Conflicting position step | Rapid airborne pass while firing downward |
| SourceTV 1530633 | 119,756 | 144,815 | 119,745 / 2 | 8 / 7 | 612.0 | Repeated explicit agreement | Airborne entry above the capture point |
| SourceTV comp | 42,656 | 69,792 | 42,643 / 1 | 72 / 15 | 641.8 | Repeated explicit agreement | Client rejected demo |
| gully other player | 60,392 | 71,746 | 132,412 / 1 | 14 / 13 | 622.6 | Repeated explicit agreement | Client rejected demo |
| gully local POV | 71,555 | 82,908 | 156,600 / 1 | 3 / 2 | 688.5 | Repeated explicit agreement | Client rejected demo |
| habib-f1 other player | 3,859 | 55,430 | 9,121 / 1 | 76 / 8 | 700.0 | Displacement only | Client rejected demo |
| habib-f1 local POV | 10,305 | 61,876 | 24,494 / 3 | 80 / 12 | 727.5 | Repeated explicit agreement | Client rejected demo |
| habib-f1 other player | 12,318 | 63,889 | 29,462 / 1 | 70 / 2 | 756.9 | Displacement only | Client rejected demo |
| habib-f1 other player | 18,210 | 69,314 | 42,217 / 1 | 76 / 8 | 745.6 | Displacement only | Client rejected demo |
| habib-f1 other player | 22,159 | 73,258 | 51,364 / 1 | 76 / 8 | 643.7 | Displacement only | Client rejected demo |
| habib-f1 other player | 49,995 | 101,091 | 115,937 / 1 | 75 / 7 | 863.5 | Displacement only | Client rejected demo |
| habib-f1 other player | 93,571 | 144,664 | 217,177 / 1 | 73 / 5 | 651.3 | Displacement only | Client rejected demo |
| habib-f1 local POV | 152,311 | 198,326 | 346,275 / 1 | 80 / 12 | 803.5 | Repeated explicit agreement | Client rejected demo |
| habib-f1 other player | 153,818 | 199,833 | 349,666 / 1 | 79 / 11 | 722.1 | Displacement only | Client rejected demo |

Nine nominations had repeated explicit velocity agreement, seven had qualifying displacement with insufficient fresh three-axis evidence, and one had conflicting velocity and displacement. The distance and timing checks remained independent of the playback labels. Seven displacement-only cases came from other players in the Habib POV.

At demo tick 87,210, five of six comparisons agreed. The attacker's exported Z dropped 23.125 units in one 15 ms interval. The resulting 3D position-step estimate was about 1,642 units per second, while explicit vertical velocity changed from about −198 to −210 units per second. Both raw origin fields show the step. In-game footage shows rapid airborne movement with rockets. The cause of the discrepant step is unknown, and the packet record stays marked as a disagreement.

## Native playback

The isolated TF2 installation, build 11191711, played all five SourceTV clips from demo 1530633. The recorder followed the credited attacker and captured about 105 demo ticks before and 55 ticks after each kill. Reviewed the ordered frames around the kill and confirmed completion for all five captures. Before and after snapshots matched for the isolated configuration and custom files and TF2 display settings.

The isolated client rejected `comp`, `gully`, and the Habib i63 recording during class-table decoding, with a `DT_ObjectDispenser/healing_array` type mismatch followed by `CreateDecoders failed`. The error happened before the nominated moments. The other 12 entries retain packet-level evidence and require a compatible playback client for visual labels. The playback corpus has no independent second reviewer or held-out negatives.

## Motion and boundary controls

Rebuilt each position span from pre-death samples for the matching player and active observation segment. Required the server namespace, a position sample from an earlier packet and earlier tick, and alive and visible state. Kept at least three trailing intervals covering six or more ticks, with intervals of one to four ticks and the latest position within six ticks of the death. Reset the segment on life, identity, visibility, round, and observed teleport boundaries. Rejoined explicit velocity components by player entity and recorded their update packet and tick.

For this exploratory screen, a matching vector had all axes observed within 12 ticks and at least one within six. Each counted vector used a distinct set of update packets. Agreement required speed within 100 units per second or 25 percent of the step speed, whichever was larger, and a direction cosine of at least 0.8. Two or more agreements with no conflicting comparison qualified as corroborated. These values describe the review procedure and need threshold validation before native use.

All 15 constructed controls returned their expected labels. The ordinary-motion case and the same path with a single injected raw velocity spike both stayed below the review bin. The continuous fast case corroborated. The same fast path with missing or future-only axis evidence stayed displacement-only. A deliberate velocity disagreement stayed flagged. Explicit teleport, respawn, reentry, entity replacement, mixed tick namespaces, non-finite positions, and a same-server-tick observation interrupted the usable span. An unmarked jump triggered the discontinuity result. A death-packet sample was excluded from a valid preceding span.

In `comp`, 15 recorded teleport events and 52 spawn events had usable player observations on both sides of the boundary within the scan's follow-up limit. Every paired observation moved to a new segment. Spawn pairs included an origin change of up to 1,972.2 units. Some teleport events arrive after the last recorded position has already changed, so a small pre/post displacement does not make the event safe to join across.

## Fixture identity

| Recording | SHA-256 |
| --- | --- |
| 1530633.dem | `c89cee62a892f884a870a979e747483857b7b12c66cd85e18211d1f710329b20` |
| comp.dem | `6217d1571cbf92280cca798a1d0edd62ddc557d10b0c1806a34e9f51c6c3034d` |
| gully.dem | `064e35d8f63b6ad2cc1ec1e1b0aeb9dd273ff303e8d79e2a078d10319d6b9d60` |
| Habib i63 first demo | `573861cf89c10b36a6f9d525a84dbcc48d1d22d89ae7e58e0db2f9d7057daf3c` |

The next evidence checkpoint needs an independently selected, playable local POV and labeled ordinary and fast cases outside this nomination set. Keep remote POV displacement distinct until playable examples establish its error rate. Use the results to review thresholds and coverage before enabling a tag.
