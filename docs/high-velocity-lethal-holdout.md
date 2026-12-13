# A01 confirmed lethal hitscan holdout

December 3, 2026. This follow-up compares the frozen 550 and 600 units/s cutoffs
on a fresh set of paired SourceTV and local POV kills. The preceding
[cutoff calibration](high-velocity-cutoff-calibration.md) found two extra
visually fast flags at 550 among nonlethal hits, with the same ordinary flags.
The cutoff for kills remained open.

## Event matching and nomination

The screen paired hitscan death events in both directions using attacker and
victim accounts, weapon and weapon ID, damage and critical-hit flags, custom-kill
type, and victim and inflictor entity indices. The map had to agree and an
event needed a unique match within six recorded server ticks. A pair needed
at least 12 matched deaths to enter the screen.

The nomination pass measured the minimum step speed in a continuous SourceTV
position history immediately before the death packet. It kept a distinct
unknown band for missing or discontinuous histories. For inclusion in the
replay, a SourceTV death packet needed exactly one uniquely attributed,
undelayed bullet effect for the shooter and weapon, the shooter as the
inflictor, and exactly one matching hurt with zero or negative remaining health.

Of 28 candidate pairings, 26 met the matching requirement and yielded 3,146
paired hitscan deaths. The two candidates below the minimum each had only
two or three event matches. Within each POV recording, every matched death
contributed once.

| SourceTV position band, units/s | Paired deaths screened | Strict lethal replays selected |
| --- | ---: | ---: |
| Under 500 | 2,788 | 8 |
| 500–549 | 5 | 5 |
| 550–599 | 4 | 3 |
| 600–649 | 1 | 1 |
| 650 or higher | 0 | 0 |
| Unknown | 348 | 0 |
| Total | 3,146 | 17 |

The replay set includes every verified kill in the three bands at or above 500
and eight low-speed controls. The 17 clips come from seven matches. Selection
and shuffling used seed `375601` in three batches. A separate shuffle assigned
the review labels across batches before any visual review. The sample is
enriched for motion near the thresholds.
[Ashville 1522977](https://api.demos.tf/demos/1522977),
[Ashville 1523341](https://api.demos.tf/demos/1523341),
[Ashville 1539657](https://api.demos.tf/demos/1539657),
[Proot 1529346](https://api.demos.tf/demos/1529346),
[Proot 1529953](https://api.demos.tf/demos/1529953),
[Steel 1532230](https://api.demos.tf/demos/1532230),
[Steel 1532655](https://api.demos.tf/demos/1532655).

## Blinded replay and motion comparison

One reviewer labeled the numbered frame sheets around the firing tick. A fast
label requires visibly rapid translation relative to fixed map features.
Camera changes, obscured firing cues and unclear translation can produce an
uncertain label. The reviewer saved all labels before opening the case-level
motion results. All 17 clips were viewable.

Both audits use the common SourceTV firing tick and take observations strictly
before the event packet in the corresponding capture. The duration, direction,
origin timing and raw velocity requirements are the same for both cutoffs.
The audit requires at least two distinct agreeing raw velocity comparisons
for a corroborated flag. The diagnostic pass also evaluates the corresponding
POV event's own recorded tick when it differs from SourceTV.

## Cutoff results

| Capture and cutoff | Visually fast, of 5 | Visually ordinary, of 8 | Visually uncertain, of 4 |
| --- | ---: | ---: | ---: |
| SourceTV at 550 units/s | 3 | 0 | 0 |
| SourceTV at 600 units/s | 1 | 0 | 0 |
| Paired POV at 550 units/s | 0 | 0 | 0 |
| Paired POV at 600 units/s | 0 | 0 | 0 |

The table counts corroborated flags. The two visibly fast kills added by 550
had SourceTV position step ranges of 553.3–584.7 and 582.7–595.7 units/s. The
fast kill that met both cutoffs ranged from 617.1 to 773.4 units/s. Each of
these three spans had six agreeing SourceTV velocity comparisons. One
visually uncertain kill returned position-only evidence at 550, with a range
of 560.1–602.3 units/s. The two remaining visibly fast kills had minimum
position steps below 550.

## SourceTV and POV timing

At the shared SourceTV firing tick, all 13 pairs with a measurable span in
both captures agreed on the step range to 0.1 units/s. Four POV histories
lacked continuity. The POVs had zero comparable raw velocity vectors in
these spans. Of the 17 matched POV deaths, all 17 had a matching lethal hurt
in their packet. Two POV packets also contained the uniquely attributed,
undelayed bullet effect needed for the full cue.

Five POV death packets had the same recorded tick as SourceTV. The other
12 were one to five ticks later. The 617.1–773.4 units/s shot illustrates
the timing effect. Its POV packet had the lethal hurt and was stamped two
ticks after the SourceTV firing cue. At the shared tick, the POV supported
the same position range. At its own recorded death tick, the minimum fell
to 356.7 units/s and was below both cutoffs.

## Scope

In this holdout, 550 captured two more visually fast SourceTV kills. All
eight ordinary-labeled clips had SourceTV position minima below 550, so the
sample gives little information about ordinary-looking kills with faster
measured motion. There was one confirmed nomination at or above 600 in the
entire screen. This makes the cutoff difference worth retaining for further
SourceTV evaluation and leaves the production cutoff open.

The seven replay sessions verified console `volume 0.05`, matching before
and after snapshots of the isolated profile and display settings, and a
closed game. Local POV recordings, exports and event pairings stay local.
