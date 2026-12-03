# A01 hitscan cutoff calibration

December 3, 2026. This offline follow-up compares 500, 550 and 600 units/s on clips nominated by packet speed and visually labeled before opening the motion results. It follows the [first fast-at-cue comparison](high-velocity-fast-at-cue.md). The clip set uses public SourceTV with the corresponding local POV event in each case. [Ashville 1539634](https://api.demos.tf/demos/1539634), [Ashville 1540125](https://api.demos.tf/demos/1540125), [Product 1540045](https://api.demos.tf/demos/1540045), [Product 1540100](https://api.demos.tf/demos/1540100)

## Sample and scoring

The nomination pass screened 752 previously unreviewed matched kill events from six SourceTV and POV pairs. A position-only scan found one sustained-span minimum in the 550–599 band and one at or above 650. The former passed the established SourceTV cue check. The latter had a matching bullet effect and death in both captures. The matching same-tick hurt row reported 72 health. Kept it as a separate exploratory case because the established cue check requires confirmed lethal damage.

To fill the speed bands, screened 14,324 matched nonlethal damage observations across the same pairs. Matched a unique surviving hurt in both directions within six recorded server ticks using attacker and victim identities, weapon, damage amount, remaining health and critical flags. The sample excludes a same-packet death for the same shooter and weapon. Kept one observation per SourceTV packet, shooter and weapon. For each selected surviving hit, the SourceTV packet contained a unique undelayed bullet effect for the same shooter and weapon. A surviving-hit audit uses the same motion history as a death audit, with the hurt treated as an observation and its victim state left intact.

The primary sample used six verified lethal clips and 14 nonlethal clips. The separate exploratory kill brings the replay set to 21. Seed `851405` controlled the sampling and shuffle. The position bands use the uncorroborated minimum step estimate at the common SourceTV packet tick.

| Nomination band | Verified lethal | Nonlethal | Exploratory lethal |
| --- | ---: | ---: | ---: |
| Under 500 | 5 | 0 | 0 |
| 500–549 | 0 | 4 | 0 |
| 550–599 | 1 | 3 | 0 |
| 600–649 | 0 | 3 | 0 |
| 650 or above | 0 | 4 | 1 |

One reviewer watched shuffled SourceTV frame sheets around the firing cue and sealed the labels before opening any motion results. The fast label requires visibly rapid translation relative to fixed map features. Occlusion, a camera change or an unclear rate produced an uncertain label. One lethal clip was too short on both capture attempts and remained unavailable for visual review. These are qualitative labels. The nomination favors high-speed spans and the counts apply to this enriched set.

For all three cutoffs, used `audit_window` with retained axes enabled at the exact common SourceTV packet tick. The history was limited to the last continuous segment strictly before that server tick and the event packet in each recording. Kept duration, origin timing, direction and velocity requirements fixed. A flag means the audit returned `corroborated`. Position-only evidence and otherwise unresolved windows were recorded separately.

## Nonlethal threshold comparison

The 14 nonlethal clips had seven fast, three ordinary and four uncertain visual labels. SourceTV returned the following corroborated flags.

| Cutoff | Visually fast, of 7 | Visually ordinary, of 3 | Visually uncertain, of 4 |
| ---: | ---: | ---: | ---: |
| 500 units/s | 4 | 3 | 2 |
| 550 units/s | 4 | 2 | 2 |
| 600 units/s | 2 | 2 | 2 |

The two fast clips corroborated at 600 had minimum position step estimates of 648.0 and 771.7 units/s. The two ordinary-labeled clips also corroborated at 600 had minima of 643.2 and 699.1. In this sample, 550 added two fast flags over 600 and kept the same ordinary flags. The 500 cutoff added one ordinary flag compared with 550, with no additional fast flags. The three other visually fast spans above 500 had two position-only results and one velocity disagreement at that cutoff.

The paired POV produced zero corroborated flags at all three cutoffs. It had zero comparable raw velocity vectors in the reported spans. The two sources agreed on the minimum and maximum position step estimates to the reported precision for 20 of 21 paired events. The availability of raw velocity evidence differs across those captures even when position estimates agree.

## Lethal controls and scope

The six verified kills included one visually fast, two ordinary, two uncertain and one unavailable. None was corroborated at any of the three cutoffs. The visually fast kill's final position step estimates were 267.3–292.6 units/s, with six agreeing SourceTV velocity comparisons. The exploratory kill had an uncertain visual label and 834.6–847.8 units/s position step estimates. Both captures reported it as `position-only` at every cutoff, with one agreement in SourceTV.

The nonlethal comparison supports carrying 550 and 600 into a separate held-out evaluation. The lethal sample leaves the choice of a cutoff for A01 kills open. A held-out evaluation needs independently labeled, confirmed lethal hitscan examples across the speed bands, including examples with sparse raw velocity and examples that look ordinary despite above-cutoff motion.

The replay sessions used `volume 0.05`, confirmed in each console log. The isolated profiles matched their before snapshots after all sessions, including both recovery attempts. Local POV recordings, exports and event pairings stay local.
