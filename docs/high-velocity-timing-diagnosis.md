# A01 approach and lethal-event timing

December 3, 2026. This diagnosis revisits the 12 public SourceTV 1536232 clips from the [motion provenance check](high-velocity-motion-provenance.md), including all five clips previously labeled visibly fast. It uses the existing export and captures from [SourceTV demo 1536232](https://api.demos.tf/demos/1536232).

## Visual review

- **Approach to the event.** Review attacker-view translation against fixed map features from 0.50 to 1.46 seconds into the capture, roughly 1.08 to 0.12 seconds before the nominal death frame. Where the attack can be attributed to the kill, a later study can anchor a separate approach-to-shot window on that attack.
- **Near the lethal event.** Review visible translation from 1.46 through 1.58 seconds around the nominal 1.575-second death frame. Later frames help identify camera cuts. Packet analysis uses samples strictly before the death's server tick and packet sequence, so its final span estimates recent movement.
- **At the shot.** Record speed at a firing or detonation tick only when evidence connects that action to the selected death. The exported event stream for this fixture contains `player_hurt` and `player_death` but no `weapon_fire`. This pass leaves the shot anchor unknown for all 12 clips. Damage and death timing alone leave projectile launch timing unresolved.

One reviewer scored newly shuffled frame sheets before joining the packet results or prior labels. Each label is fast, ordinary or uncertain based on visible attacker translation. Unclear translation, camera transitions and heavy effects can make a label uncertain. Aim turns and other players' movement supply context only. Visual labels describe apparent movement and are qualitative.

| Window | Fast | Ordinary | Uncertain |
| --- | ---: | ---: | ---: |
| Approach to event | 5 | 5 | 2 |
| Near lethal event | 2 | 6 | 4 |

## Packet diagnosis

For each death, reconstruct the pre-death sample history with `chosen_deaths`, `position_history` and `with_velocity` in `tools/probe_high_velocity.py`. Apply the existing pre-packet and pre-tick filters and `continuous_tail`, including the requirement for a final sample within six ticks of the death. Inspect `audit_window` with retained axes enabled and the existing 600 units/s cutoff at every endpoint from offset 0 through 36 server ticks, or 0–540 ms on this export. Each row's best minimum is the largest reported minimum step speed over that scan. This endpoint scan evaluates windows independently. The existing strict lookback's boundary rule through the kill belongs to `evaluate`.

The five earlier visually fast cases are marked **Yes**. Event keys are packet sequence and event index within the packet. Speeds are in game units per second.

| Demo tick | Event key | Previously fast | Approach | Near lethal | Final minimum | Best minimum | Endpoint offset (ms) |
| ---: | --- | --- | --- | --- | ---: | ---: | ---: |
| 11895 | `11876:1` |  | Ordinary | Ordinary | 275.6 | 324.3 | 390 |
| 22818 | `22779:1` | Yes | Fast | Fast | 579.8 | 579.8 | 0 |
| 33904 | `33833:2` |  | Uncertain | Ordinary | 294.6 | 298.1 | 150 |
| 53464 | `53354:1` |  | Ordinary | Ordinary | 74.5 | 77.3 | 540 |
| 54492 | `54382:1` |  | Uncertain | Uncertain | 574.8 | 731.8 | 255 |
| 57963 | `57847:1` | Yes | Fast | Ordinary | 192.9 | 564.0 | 540 |
| 72900 | `72752:1` |  | Ordinary | Ordinary | 348.2 | 351.3 | 330 |
| 76530 | `76375:3` |  | Fast | Uncertain | 411.2 | 567.8 | 540 |
| 93121 | `92935:2` | Yes | Fast | Fast | 209.0 | 922.2 | 45 |
| 94883 | `94695:2` | Yes | Fast | Uncertain | 574.8 | 577.2 | 75 |
| 111087 | `110865:1` | Yes | Ordinary | Uncertain | 216.2 | 410.8 | 270 |
| 111664 | `111440:1` |  | Ordinary | Ordinary | 108.3 | 108.7 | 30 |

Four of the five earlier fast clips still showed a fast approach. Two showed clearly fast translation near death. At tick 57963, the visual slowdown matches the decline from an earlier minimum of 564.0 to a final minimum of 192.9. Tick 22818 was fast in both visual windows and stayed just below the numeric cutoff throughout the scan. Tick 111087 showed a late rise and was hard to judge near death.

Across 444 evaluated endpoints in the 12 clips, the probe found zero comparable raw velocity vectors and zero `corroborated` results. Two clips had windows reported as `position-only`. Tick 93121 reached a minimum of 922.2 at the 45 ms endpoint, with zero comparable raw velocity vectors there and several other endpoints rejected for a position discontinuity. Tick 54492 also had position-only windows with zero comparable vectors and remained visually uncertain. Widening the death-anchored search in this fixture leaves both the raw-velocity coverage problem and the distinction between approach and lethal-event motion unresolved.

## Next offline checkpoint

These are observations from one reviewer on a reused SourceTV sample. The approach review covers more time than the 540 ms scan. Peaks at the earliest scanned endpoint leave earlier motion unmeasured. Use ordinary movement, rapid movement, visibility loss, teleport, respawn and noisy-packet controls on distinct clips. Report outcomes and evidence unknowns separately for SourceTV and local POV. Before testing a shot-anchored rule, verify what attack or projectile provenance each source can supply. Native tags and scoring remain pending.
