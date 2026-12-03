# High Velocity tags (SourceTV)

Enable **High Velocity tags (SourceTV)** in **Set Options** before parsing.
Use **High Velocity** in the Candidates tag filter. An older export may
lack the decoded firing effects. Parse its original SourceTV demo with the
option enabled to capture that evidence.

The tag requires a verified hitscan kill during live play. The export
must identify the attacker, the unique matching lethal hurt and the
undelayed bullet effect in the same packet. At least four position
observations must span six or more server ticks before that packet.
The last observation must be within six ticks of the cue. Every step
in the selected span must reach 600 units/s. Timed origins and at least
two independently observed raw velocity comparisons must agree. A packet
with an undecodable firing-effect payload is ineligible.

The tag describes sustained movement at the shot. It adds no score points.
A tagged single kill remains available even if its regular score is
below the display threshold for single kills.

For command-line parsing, enable firing-effect extraction and tagging on
their respective steps. Use the executable names for your platform.

```powershell
export_all.exe "E:/Demos/match.dem" "E:/Exports/match" --high-velocity
TF2_Demo_Toolkit.exe --analyze-export "E:/Exports/match" --high-velocity
```

The pilot was checked with blind movement ratings and first-person
replays of the matched shooters. See the
[tested SourceTV pilot checkpoint](https://github.com/dc1818/tf2-demo-toolkit/blob/8c927517ce77783e42ceac9727fde35da182f4d6/docs/high-velocity-source-tv-pilot.md).
