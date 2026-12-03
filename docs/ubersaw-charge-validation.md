# A02 Ubersaw charge evidence

Run the read-only probe on a complete SourceTV export with the decoded packet,
event and player-state streams. It prints a JSON report.

```powershell
python -B tools/probe_ubersaw.py "E:/Exports/match"
```

## Contact and charge checks

The hurt event carries a shared Bonesaw weapon ID. The probe requires positive
damage on an opposing player, the active Bonesaw and its owner, and Ubersaw item
evidence (37 or 1003). It checks the full player and weapon handles against the
latest visible player sample and the current owned inventory. Nonlethal contact
requires the explicit equipped item. A unique, same-packet Ubersaw death
for the same attacker and victim can supply an unobserved item on a lethal
contact. The death's index, event contents and tick are checked against the
same raw packet as the hurt. A conflicting equipped item leaves the contact
unresolved. Custom damage such as the Ubersaw taunt uses a separate path in the game.

The meter is the observed nonlocal `m_flChargeLevel` on the same owned Medi Gun.
The probe takes its prior value and checks for one compatible increase in the
hurt packet or up to six server ticks and 32 packets later. It expects an
increase of 25 percentage points, clipped at full charge, within 0.8 percentage
points of the expected result. Earlier same-tick updates, overlapping Bonesaw
contacts and nearby life or round boundaries leave attribution ambiguous.
Unknown charge, an already full meter, healing and deployment or drain each
have their own outcome. The current game schema defines the standard gain.
Valve's published SDK applies the on-hit attribute to the Medic's Medi Gun,
allows mode-specific scaling, and caps the resulting charge at full.
[On-hit charge](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_weaponbase.cpp#L4862-L4884) · [Charge cap](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_weapon_medigun.cpp#L975-L978)

A healing control requires the active Medi Gun, an observed healing flag, a
visible named-by-handle patient, and a small positive meter change. A drain
control requires a falling meter during observed release. A swing control
requires a primary melee animation on an equipped Ubersaw, the same observed
Medi Gun at packet boundaries through a half-second window, no nearby Bonesaw
player-damage event and no observed meter change. The animation confirms a
swing. The collision result is unobserved in this control.
[Melee swing and smack timing](https://github.com/ValveSoftware/source-sdk-2013/blob/master/src/game/shared/tf/tf_weaponbase_melee.cpp#L249-L295)

## Validation

Run the focused checks with
`python -B -m unittest tools.tests.test_ubersaw`.

The six public SourceTV exports contain 74 positive-damage rows with the shared
Bonesaw weapon ID. The probe corroborated the item and inventory in 19 of those
rows, then linked 15 hits to same-packet gains of 25 percentage points. Of
these, six were nonlethal and nine lethal. The other identified contacts include
one at full charge, two with no observed gain and one with unobserved charge.
Shared-ID rows include other Bonesaw items and cases with incomplete identity
evidence. These fixtures were selected for known Ubersaw kills. The counts
describe evidence coverage in this batch.

| Public demo ID | Shared-ID damage rows | Corroborated Ubersaw gains |
| --- | ---: | ---: |
| 1481403 | 20 | 6 |
| 1499769 | 12 | 2 |
| 1529346 | 10 | 1 |
| 1505988 | 22 | 2 |
| 1499211 | 7 | 1 |
| 1532551 | 3 | 3 |

In demo 1481403, a nonlethal contact at demo tick 8364 moved the meter from
13.1% to 38.1%. The contact at tick 13880 started at 100% and had no observed
gain. An earlier swing at tick 986 had no observed player damage or charge
change in the control window. The same export also contains small positive
meter updates while actively healing a resolved patient and declining charge
while release was active. The focused tests cover those controls and a near-cap
increase. [SourceTV demo 1481403](https://api.demos.tf/demos/1481403)
