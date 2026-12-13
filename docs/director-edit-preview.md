# Director and batch test controls

## Manual Camera (MIRV)

Press the interaction shortcut (F11 by default) to edit. Drag a green marker and check its destination tick before applying. Esc cancels a preview. Check several IDs to set or offset FOV. Click an individual row to access the existing single-key actions. Clear All requires confirmation.

The Director requests a fresh XML backup in Director Edits beside the session camera path. It checks the updated XML and printed markers before offering one-step undo. If verification fails, inspect the live path and the saved before.xml before continuing. Do not edit the path through the console during an edit. The drag conversion assumes 15 ms per tick.

## Recording

Open Recording Settings, then Paths & Output. Batch Recording Settings controls the launch arguments, grouping and naming used for automatic recording. Existing paths stay discoverable. By default, video uses tag folders and image sequences keep their previous layout. Unique victims counts distinct victim IDs per candidate.

During an automatic batch, the Candidates page replaces Record Selected with Stop After Clip. A request allows the current capture to finish. A queued start already read by TF2 might still run. There is no emergency hotkey or forced termination. A stalled engine can require manual intervention. Keep the session files for interrupted recordings. See the batch stop and restoration notes for limitations.

## Read-only keyframe reports

Run from the build directory with a new report name.

~~~powershell
.\TF2_Demo_Toolkit.exe --plan-keyframes Tools\keyframe-example.json preview.json
~~~

Use mapped integer demo ticks, never the seconds from an HLAE XML file. This command only accepts the sample schema. It writes the supplied snapshot and proposed result to a new report, never to the source path. It does not connect to HLAE or save camera paths. The report cannot replace an original XML backup.

Choose one edit per request. To move a single key, use the drag example. A cancelled drag returns the original snapshot. The target must be inside the supplied inclusive bounds and unoccupied. To change multiple keys, replace the edit object with one of the following.

~~~json
{"action":"transform","ids":[1,2],"relative":true,"angles":[0,5,0],"fov":-3}
~~~

The transform applies additive offsets when relative is true and absolute values otherwise. Omitted fields remain unchanged. Position and angles use three components. A missing ID or invalid resulting FOV rejects the entire request. To preview clearing the snapshot, supply all current IDs in the same order.

~~~json
{"action":"clear","confirm_ids":[1,2]}
~~~

Exact-time changes, interpolation, live undo and writing to HLAE remain outside this preview.
