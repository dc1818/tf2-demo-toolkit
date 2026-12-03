# A01 SourceTV cutoff pilot

## High Velocity tags in Demo Toolkit

In Parse Options, turn on **High Velocity tags (SourceTV)** before parsing.
You can find the results by searching for **High Velocity** in the tag filter.
The tag appears on the verified kill tick. A qualifying single-kill clip
stays available for review even if its usual score is below the single-kill
display threshold. The tag adds zero score points.

For an existing full Toolkit export, rerun analysis with
`TF2_Demo_Toolkit.exe --analyze-export "E:/Exports/match" --high-velocity`
and reload the export folder. This rewrites its candidate list and summary.
Both routes require a complete SourceTV export with decoded packets and player
state. The option starts off for each newly selected batch.

The tag uses 600 units/s as the minimum step speed in the continuous
pre-shot window. It requires one undelayed bullet effect and one matching
lethal hurt in the same packet. Timed origins and at least two distinct raw
velocity agreements must corroborate the movement. It measures speed at the
shot and leaves the cause of that speed open.

## Compare cutoffs offline

Generate a blind review queue for verified SourceTV kills that clear the
550 units/s check only. The audit runs the 550 and 600 units/s checks on
the same pre-shot movement observations. Use a public SourceTV file from
[demos.tf](https://demos.tf/api), or its full Demo Toolkit export.

## Run the pilot

With Python 3.10 or later, run this from the repository root. Point
`--exporter` at the `export_all.exe` alongside the Toolkit on Windows
or the corresponding executable on your platform. The output directory
must be new.

```powershell
python tools/pilot_source_tv_cutoff.py --exporter "C:/Toolkit/export_all.exe" --out "E:/A01/pilot-01" "E:/Demos/match.dem"
```

Pass a Toolkit export directory to find its original demo through the
manifest. The pilot always extracts the recording again into a temporary
directory. It checks the source file's digest before and after extraction
and verifies the extracted header before using any events. SourceTV
classification comes from the Toolkit export. The pilot skips player POVs
and unknown captures.

```powershell
python tools/pilot_source_tv_cutoff.py --exporter "C:/Toolkit/export_all.exe" --out "E:/A01/pilot-02" --prior "E:/A01/pilot-01/audit.json" "E:/Exports/next-match"
```

Pass more demos or full exports to screen a batch. A repeated recording
counts once per run, including copies with different filenames. Pass
`--prior` again for each earlier audit whose queued shots should be
excluded. `--limit` caps the number of 550-only shots. When limited,
the queue prioritizes grounded movement and then a steady speed range.
The default adds up to one clip from each available comparison group
when it queues a 550-only shot. `--controls 0` collects 550-only shots
without adding controls.

## Review the clips

Use **Load Export** in Demo Toolkit and choose the generated `review`
folder. It contains the standard `frag_candidates.ndjson` file. The
replay follows the verified shooter on either team in first person.
It centers on that shooter's firing cue. Use real-time playback for
assessment. If recording a review video, allow lead-in and outro in
Recording Settings so the approach and firing cue are visible.

Load the queue on the computer that has the original demos at the paths
in the queue. For remote review, save the recorded clips and send those.
Queue IDs are stable, and the shuffled clip order, generic tag and clip
data leave the cutoff group and speed measurements in the separate
`audit.json` file. Save visual labels before opening that file. It contains
both cutoffs, position and velocity evidence, the queue group and the
source paths used by the local runner.

## Evidence and status

Every audited case needs a hitscan-coded death, exactly one matching
lethal hurt in the same packet, and one unambiguous SourceTV bullet
effect for that shooter and weapon. Both cutoffs use the existing
position, origin timing and raw velocity corroboration checks strictly
before that cue. Grounded status comes from the observed shooter
state. A steady range has a maximum step speed at most 12 percent above
its minimum. These are queue priorities for visual review.

The audit distinguishes 550-only flags, flags at both cutoffs, motion
below 550 and unresolved evidence. The pilot output has its own queue
and audit. The production cutoff remains open pending ordinary-looking
examples with corroborated motion above 550.

## First pilot batch

The first run screened three newly downloaded demos and two archived
public SourceTV demos from demos.tf. The five matches contained 1,134
hitscan-coded deaths. The firing-cue checks retained 844 cases. Of those,
three passed the 550 check only, 818 fell below 550, and 23 had unresolved
motion evidence. None passed both checks. The queue contains the three
550-only shots and one below-550 control. One of the three 550-only shots
came from the new Ashville demo. These counts describe the pilot batch.
