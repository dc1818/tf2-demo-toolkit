# Native offline review

Build with `cargo build --locked -p tf2-frag-helper`. Run the Windows binary from
the target directory with a complete SourceTV export and a fresh output path.

```powershell
.\tf2-demo-toolkit.exe --review-export E:\exports\match E:\reports\match.json
python -B tools/tag_glossary.py E:\reports\match.json > glossary.html
```

The report parent must exist. The command never replaces a file. Use a separate
report directory. Reports contain local demo paths and user IDs. Keep them local
unless you have reviewed the contents. The glossary accepts multiple report
paths and only renders tag counts and definitions. Use PowerShell 7.4+ or
another shell with byte-preserving redirection for UTF-8 output.

## Reading offline-review-v1

* A18 uses a matching bleed death marker and exactly one prior lethal bleed hit
  in the same packet for the same victim and attacker. Other same-tick damage
  to that victim blocks credit. Counts include events outside live rounds.
* A15 requires a charged Medic event, a matching death and lethal hit, opposing
  spawn teams and an active round. Team 2 means RED and 3 means BLU. Compare
  the Medic team to the selected player's team at that tick. An absent team
  or unresolved roster gives no basis for assigning an own-team mistake.
  The report establishes neither player intent nor strategic fault.
* A12 compares the current 267-tick first-kill window with a 267-tick adjacent
  gap and 534-tick cap. Groups split on repeated victims and observed attacker
  or earlier victim respawns. Kills belong to one group per alternative.
  Clip padding can still overlap. Only changed attacker-rounds include bounds.
  The trial penalty is two points per second beyond 267 ticks.
* A11 tests a proportional bonus for existing wipe candidates with a known
  roster of at least four. Missing or conflicting evidence can withhold a
  result. The trial cannot resolve all teammate contributions.
* A14 applies independent three-point sensitivity tests to Medic picks and
  multi-kills. The original score remains the fallback for uncertain or PUG
  contexts. There is no automatic classification or profile selection.
* R03 previews 0, 1, 2 or 3+ distinct victim IDs within the saved kill list.
  Missing victim identity within a kill yields unknown. An empty kill list
  gives zero, including Medic saves. A primary tag is retained separately.
  No folders, recording indexes or existing clips are changed.
* C03 lists the v1 glossary by tag with evidence and limitations. Unknown
  tags are escaped and preserved. Regenerate after detector changes.

The three candidate-based comparisons (A11, A14 and R03) require an existing
frag_candidates.ndjson. An absent file produces zero saved candidates.
Verify that saved candidates belong to the export before interpreting them.
The command does not enable these experiments during normal parsing.

## Interactive candidate preview

Run `python -B tools/candidate_preview.py review.html E:\exports\match` with
one or more complete SourceTV exports containing saved candidates and state
samples. Use a fresh output path. The optional `--workers` limit defaults to
eight. A larger limit permits more concurrent file reads but can increase
contention and memory use. Open the generated HTML locally in a modern browser.

The row button shows a telemetry preview using the original demo, candidate,
player, cue ticks and padded interval. The tick slider, cue buttons and
nearest-sample action only affect the preview. Speed is three-dimensional in
game units per second. The path is an overhead plot without map geometry.
Samples require an alive, visible player with matching class, team and user ID.
When a candidate has a Steam ID it must also match. An ambiguous identity
within the window suppresses the trace. Missing samples are never interpolated.

Keep marks are temporary and survive filtering. A hidden row loses preview
focus. The class summary shows selected names with a tooltip for overflow.
No TF2 launch, recording, saved selection changes or network requests occur.
This is a standalone design prototype for C01 and C08. It does not replace
the app's existing Preview action.
