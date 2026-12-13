# A01 recorder-side hitscan timing

December 3, 2026. This follow-up covers the recorder-side hitscan case left open by the [first matched comparison](high-velocity-attack-anchors.md). The packaged Windows Toolkit exporter from build `f4fb06b` decoded one local Upward POV and two public SourceTV recordings of nonoverlapping portions of that POV. [SourceTV 1525384](https://api.demos.tf/demos/1525384), [SourceTV 1525370](https://api.demos.tf/demos/1525370)

## Matching deaths and firing cues

Applied the earlier pairing rule before inspecting the firing cues. The attacker, victim, weapon, kill details and entity indices had to agree, with a unique match in both directions within six recorded server ticks. The two portions paired 187 and 167 credited deaths. The recorder's sample was nine revolver-family kills (seven Enforcer and two Revolver) and 22 knife controls, with no recorder kills shared between the two SourceTV recordings.

| Observation | Recorder's 9 revolver kills | Recorder's 22 knife controls |
| --- | ---: | ---: |
| SourceTV unique same-packet bullet effect and lethal hurt | 9 | 0 |
| POV unique same-packet bullet effect and lethal hurt | 0 | 0 |
| POV unique qualifying revolver fire-time update | 9 | 0 |
| POV update's packet tick agrees with SourceTV cue | 9 | 0 |

The POV had a unique same-packet lethal hurt on all nine revolver kills. The usual bullet-effect check found cues in both captures for 63 other players' kills across the two portions. The absence of the recorder's bullet effect therefore describes that actor in this fixture.

The separate POV cue came from an explicit increase in the revolver's `m_flLastFireTime`. The scan selected from the POV alone before comparing the update packet's recorded server tick with SourceTV. Four updates were in the POV death packet and five arrived one to five packets earlier. All nine update-packet ticks matched SourceTV. The 22 knife controls went through the same owned-revolver check.

1. Use `chosen_deaths` and `nearby_players` from the offline probes. For each POV death, resolve one visible attacker with a completed inventory sample from the preceding 96 packets and one to six earlier server ticks. Collect its valid full weapon handles.
2. Resolve `CTFRevolver` and `DT_LocalTFWeaponData.m_flLastFireTime` from the raw data tables. Track the revolver slot from a visible `Enter` with a known serial. Discard the slot on another non-delta update, visibility loss, class change or explicit removal. Clear all tracked slots on new data tables or a backwards server tick. An entry may seed a previously explicit value. A cue requires a finite positive value that increases over an earlier explicit numeric value in that lifetime on an ordinary `Delta`.
3. Require the full revolver handle, built from the 11-bit entity index and serial, to match the sampled inventory. Use the last `NetTick` in the update packet or the latest earlier one in its absence. Keep updates through the POV death packet whose observed server tick is zero to six ticks before the POV death tick. Require exactly one qualifying update. Compare its observed tick to the SourceTV bullet-effect packet only after this check.

Valve's published gun code assigns the game time to this weapon property when firing. In these clips, dividing the raw value by the tick interval and rounding put it one to four ticks later than the SourceTV effect. Use the packet timestamp for the observed agreement. The raw value's clock needs validation before it can serve as an event timestamp. These are observations on one POV recording and one hitscan weapon family. [Valve TF2 gun code](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_weaponbase_gun.cpp), [Valve TF2 revolver code](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_weapon_revolver.cpp)

## A01 motion at the paired cue

Used the common firing-cue packet tick as the anchor for both captures. A SourceTV bullet effect and lethal hurt share a packet in these cases. The evidence supports packet-level timing, with the distinct firing and lethal instants unresolved inside that packet. Both captures were evaluated at the common tick and at fixed endpoints ending 180 and 360 ms earlier. No cutoff was fitted to these cases.

For reproduction, build histories with `chosen_deaths`, `position_history` and `with_velocity` from `tools/probe_high_velocity.py`. Keep only samples with packet sequences before the death packet in that capture and server ticks before the common anchor, then apply `continuous_tail`. Call `audit_window` with retained axes enabled and the existing 600 units/s cutoff at the three endpoints. The minimum in the table is the lowest position step speed in the probe's trailing span.

| Endpoint relative to the common cue | Minimums below 600, POV / SourceTV | At least two raw velocity agreements in both | Median absolute POV–SourceTV difference in minimum speed | Largest absolute difference |
| --- | ---: | ---: | ---: | ---: |
| At cue | 9 / 9 | 2 / 9 | 2.6 units/s | 3.9 units/s |
| 180 ms earlier | 9 / 9 | 2 / 9 | 3.8 units/s | 41.3 units/s |
| 360 ms earlier | 9 / 9 | 2 / 9 | 2.9 units/s | 8.1 units/s |

At the cue, minimum estimates ranged from 12.8 to 352.0 units/s in POV and 11.8 to 348.1 units/s in SourceTV. The normal retained-axis check on each capture's own death packet also returned `below-cutoff` in all nine cases per source. These are comparisons of the packet measurements without independent fast-motion labels. Position agreement was close near the cue, and repeated raw velocity corroboration was sparse even there.

The next validation needs independently labeled fast and ordinary hitscan cases from a different recording or weapon family. Include nonlethal shots and misses to test whether the POV weapon update belongs to the lethal shot when more than one attack is nearby. The private capture, export, player identities and matched event keys stay local.
