# A05 Crossbow flight probe

The native Rust probe reads a complete SourceTV demo and writes a versioned evidence report to standard output. It runs as a separate developer command.

```powershell
cargo run --locked -p tf-demo-parser --bin probe_crossbow -- "E:/Demos/match.dem" > crossbow-flight.json
```

The probe replays the original demo and resolves entity baselines with the existing parser. It tracks each bolt by entity slot, serial number and first packet. It checks the initial position and speed against the owner and the equipped Crossbow, and preserves the firing-time and clip updates when both identify a shot on that packet.

A named Crossbow death uses the recorded inflictor slot. A heal or nonlethal hit requires one matching arrow-impact event and one compatible bolt exit on the same packet. All linked outcomes require a plausible final approach near the target. A bolt lifetime that appears to explain multiple outcomes remains unresolved.

The report includes the packet and event indexes, shooter and target user IDs, target class, and ground flags before and after the impact packet. Ground agreement is unknown when either flag is missing or the flags disagree. Observed travel is the straight-line distance between the first and final bolt positions available to the probe, in Source units. Missing or ambiguous flight evidence is retained with a status for offline review.

The four SourceTV reference demos contained 327 eligible outcomes. The probe linked 316, including 279 heals, 30 nonlethal enemy hits and seven named Crossbow kills. Demo `1481403` includes an airborne Soldier hit at demo tick 19399 with 1,399.8 observed units of travel. The held-out demo `1541130` includes a heal at tick 39924 with 1,657.3 observed units.
