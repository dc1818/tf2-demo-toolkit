# A01 high-velocity kill evidence

December 1, 2026. Evidence review at Ralph branch revision `f4fb06b`. Ralph traced the movement fields in the parser, exporter, and analyzer, then the fixture scan checked what the demos actually recorded.

## Measured coverage

The four recordings use demo format 3, network protocol 24, and a nominal 15 ms server tick. The corpus covers two SourceTV recordings and two player POV recordings. The POV rows separate the recording player from all other players. The death count includes events with distinct positive attacker and victim IDs across the recording, including outside live rounds. It differs from the count of analyzed candidates.

| Recording and attacker perspective | Credited deaths | Recent alive and visible state | Explicit velocity axis within 6 ticks | All three axes explicit within 12 ticks | Short position span | Playback nominations |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| 1530633 SourceTV | 207 | 201 | 201 | 69 | 201 | 5 |
| comp SourceTV | 256 | 239 | 236 | 40 | 230 | 1 |
| gully, recording player | 32 | 30 | 30 | 9 | 30 | 1 |
| gully, other players | 187 | 149 | 4 | 3 | 144 | 1 |
| Habib i63 first demo, recording player | 49 | 49 | 49 | 21 | 49 | 2 |
| Habib i63 first demo, other players | 308 | 287 | 0 | 0 | 286 | 7 |
| **Total** | **1,039** | **955** | **520** | **142** | **940** | **17** |

The parser recognizes explicit velocity through the `DT_LocalPlayerExclusive` send table. Both SourceTV files nevertheless carried explicit velocity updates for many different player entities. Near death, those updates were available for 437 of the 440 SourceTV cases with recent visible state, and for all 79 of those cases involving the player who recorded the POV demo. In the two POVs, other players had recent explicit updates in 4 of 436 cases. [Player property decoding](../parser/src/demo/parser/gamestateanalyser/player.rs)

A nonzero velocity in reconstructed state can be old. At the Habib demo's tick 3,859, a remote Soldier's short position span had a minimum step speed of 700 game units per second, while reconstructed velocity showed 24. None of that demo's remote-player deaths had an explicit axis update within six ticks during the observed segment. The position span makes the case worth reviewing in playback. A three-axis value can also be valid even when one unchanged component has no recent explicit update, so the all-three column measures update recency only.

## Method and limits

- Reused the decoded packet, event, and player-state exports for public SourceTV demo 1530633, the upstream `comp` and `gully` fixtures, and the first recording in the Habib i63 archive. Local POV ownership came from the fixture's player identity and server-info client slot. [SourceTV 1530633 and upstream fixtures](weapon-attribution-baseline.md) · [Habib archive](events-txt-import.md#validation-fixture)
- Joined the death to an attacker state from an earlier packet with a server tick one to six ticks before the event. Required positive health, alive status, and presence in the visibility set. Dropped the observed segment on removal, visibility loss, identity replacement, life and team events, round transitions, and observed teleports. The `comp` file recorded 29 teleport events. The other three files carried zero, so the scan also screened for abrupt position jumps.
- Matched raw `CTFPlayer` entity changes to the same attacker entity before the death packet. Tracked the last explicit update for each velocity component and reset raw observations on entry, leave, and removal. Counted updates within the active normalized segment. Used server ticks for elapsed time. [Packet and state export](../parser/src/bin/export_all.rs)
- A short position span required at least three consecutive changing-position intervals of one to four ticks each, spanning six or more ticks within the preceding 12 ticks. The latest position had to be within six ticks. The exploratory playback screen excluded 11 spans containing a step over 1,800 game units per second. It nominated clips when every step in the trailing span was at least 600 units per second and net displacement was at least 80 percent of path length. These are review bins. The 17 nominations still need playback labels, and these counts do not estimate false positives or recall.

## Playback follow-up

The [playback and motion review](high-velocity-playback-review.md) records the 17 case labels, five native clips, and boundary controls.

## Next validation

The current export supports shortlisting motion for playback. A reliable tag needs fresh per-axis evidence, a position path that agrees with it where available, and an explicit unknown state when identity, visibility, life, or timing continuity cannot be established. The normalized analyzer history does not retain per-field freshness or visibility boundaries. [Analyzer state history](../app/src/analyzer.rs)

The next offline pass should verify the nominated clips, then test ordinary movement, recorded teleport and respawn boundaries, visibility loss and reentry, entity reuse, and a single injected velocity spike. Compare SourceTV and local POV with explicit velocity first. Evaluate remote POV displacement separately and measure its error against labeled clips before using it as a fallback. Keep speed and likely movement cause separate, and bring threshold and coverage results back for review before adding a native tag or changing scores.
