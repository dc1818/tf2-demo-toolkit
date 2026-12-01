# A01 motion provenance and 180 ms lookback

December 1, 2026. This checkpoint adds a reproducible offline probe and tests the fixed lookback on fresh demos. A01 remains offline.

## Offline probe

Use an existing Demo Toolkit export with packet, player-state and event streams. Supply the packet sequence and event index of each death to audit. For example, the two SourceTV cases from the [previous validation](high-velocity-held-out-validation.md) use these keys in an export of demo 1536975.

```json
[
  {"packet_sequence": 49346, "event_index_in_packet": 1},
  {"packet_sequence": 58211, "event_index_in_packet": 1}
]
```

```text
python tools/probe_high_velocity.py <export-directory> <targets.json>
```

The tool writes JSON to standard output. It compares the last eligible six-tick span with a search up to 180 ms earlier at the same 600-unit cutoff. The `retained_axes` variant keeps velocity-axis and origin stamps from the decoded wire properties. It requires a matching observation segment, at least one velocity axis updated within six ticks, and all axes within 24 ticks. An axis older than 12 ticks must also agree with the displacement on that axis. The original update packet stays attached to the value so that repeated use of it alone can't count as independent evidence.

The new variant checks explicit XY and Z origin stamps. A changing component must have a stamp within one server tick of each endpoint and advance in time. An unchanged component can carry its original stamp for up to 24 ticks within the same segment. The tool reports disagreements between velocity and position steps, including below-cutoff spans. The stricter lookback stops at an unexplained jump or a raw-position conflict between the earlier span and the kill. It starts new observation segments at life, visibility, identity, teleport, round and raw removal boundaries, and restricts measurement to packets and server ticks before the death. A packet that contains a lifecycle or round boundary cannot seed the new segment because its final state may contain properties sent before that event. The normal Toolkit parser and analyzer do not invoke the probe.

## Two earlier SourceTV misses

| Case | What the raw packets show | Probe result |
| --- | --- | --- |
| 1536975, demo tick 49,345 | Horizontal velocity stayed at roughly +275 and −275 while Z continued to update. Five of the last six comparisons used a horizontal stamp older than 12 ticks. The position steps ranged from 570 to 614 units per second. | At a diagnostic cutoff of 550, the original rule had one comparable vector. The retained-axis rule found six agreements. The case remains below the fixed 600-unit cutoff. |
| 1536975, demo tick 58,210 | One position step estimated 1,459 units per second. The adjacent steps were about 196 and 206, with explicit velocity consistent with the adjacent steps. | The probe reports one conflict and withholds a fast-motion result. An isolated position step cannot establish sustained speed. |

The fixed lookback still finds the earlier local POV example eight ticks before death. The stricter variant finds a conflicting position step nine ticks before death and does not cross it to accept an earlier span.

## Fresh playback check

Reviewed 24 clips outside both earlier samples. The local POV was a different Product recording. The public SourceTV match came from a separate date. Each sample used six kills selected evenly across live-round event order and six selected by blast condition or projectile weapon, without access to speed measurements. The local POV contained 22 eligible kills. The SourceTV fixture contained 381. [SourceTV 1536232](https://api.demos.tf/demos/1536232)

Both batches captured 12 clips. A single review pass inspected shuffled frame sheets before opening the probe output. Isolated TF2 configuration, custom files, and display settings matched before and after both runs.

| Fresh fixture | Visibly fast | Ordinary | Uncertain | Exact span flagged | 180 ms lookback flagged | Retained-axis variant flagged |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Local POV | 0 | 11 | 1 | 0 | 0 | 0 |
| SourceTV | 5 | 6 | 1 | 0 | 0 | 0 |

The five visually fast SourceTV clips all remained below the fixed rule. Their minimum speeds in the final spans were about 580, 193, 209, 575 and 216 game units per second. The reviewed clips show motion over a longer interval than the final measurement span. The results warrant separating fast movement during an approach from fast movement at the lethal event before choosing an A01 scoring rule. The fresh local sample has no visually fast case, so this round cannot establish local POV recall.

## Checks

Twelve focused Python tests cover the fixed lookback, visibility and lifecycle boundaries, carried axes, missing and future updates, same-tick and death-packet exclusion, staggered origin timing, ordinary movement with a velocity spike, and an isolated position conflict. The wider Python suite still has a Windows temporary-file cleanup error in `test_optional_values_remain_distinct_and_typed`. The same error reproduced on the parent branch checkpoint.
