# R05 emergency batch stop proposal

The [standalone Rust prototype](../app/src/batch_stop.rs) exercises the policy without installing a hotkey or changing live recording. Both the shortcut and timeout await approval.

## Integrated cooperative stop

The [batch recorder](../app/src/recording.rs) uses a [session-scoped stop control](../app/src/recording/cooperative_stop.rs). It finishes the active clip at its original end, keeps the existing flush window, and requests normal TF2 exit in place of each subsequent start. The final clip already has a scheduled quit. The control applies only after registration of the installed batch commands. A start that TF2 has already read can still run. There is no guarantee of an immediate stop while TF2 is stalled.

The recorder persists STOP_AFTER_CLIP.txt before replacing generated start commands. A modified command is preserved and the caller receives an error. Repeating the request retries outstanding files. Successfully armed requests are idempotent. The stop path does not apply the normal stall timeout or force the launcher to exit. Unconfirmed clips remain in the retained session for manual review. Automatic recovery skips these sessions to avoid indexing unfinished media. A launcher still active after five seconds of post-TF2 shutdown leaves a recovery pointer for later restoration.

The file-level test checks external edits, partial retry, unchanged end commands and retained recovery state. Live VDM execution, a stuck game, cross-pass transitions, long-running transfers and encoder exit still require verification in TF2. The immediate emergency interruption prototype below remains separate from this cooperative stop.

## Shortcut

Proposed only, **Alt+End** while a batch is active, with an equivalent Stop batch button. Register only for the lifetime of that batch, reject auto-repeat and unregister on every exit. If registration fails or binding information is unavailable, leave the shortcut disabled, explain the conflict and retain the button. Never rewrite user binds.

* [MirvShortcuts](../app/src/models.rs) defaults use 0 for manual stop, apostrophe for the Director fallback and F11 for overlay interaction. The test reads the defaults and checks for collisions. END is a supported custom key. Check all current shortcuts including the overlay before registration.
* [Recording profile generation](../app/src/recording.rs) writes CTRL, SHIFT, SPACE, ESCAPE and movement/console defaults. The fallback contains neither ALT nor END. Custom TF2 profiles can differ. Check effective bindings for both keys, including aliases and configuration loaded after startup. Reject unresolved profiles, either component already bound, or failed OS registration. The helper only checks normalized key names supplied by the caller. It cannot itself read live bindings or register the chord.

## Proposed integration

1. Atomically latch stop in the session and prevent every new launch, pass, seek and capture. Persist clip identity, phase and intent before issuing effects. Retain the existing manifest and previous verified output. Route events by session and clip, and recheck the latch on delayed callbacks. Repeated stop events must reuse the same controller.
2. Cancel pending launch or seek. Watch for late capture start until the session is quiescent. For active or late-starting capture, request the format-specific graceful end once using the existing recording_stop_cfg path. Mark the clip interrupted even if the file looks playable. If natural end was already issued at the planned boundary, wait for closure without a second end command.
3. Poll the monotonic deadline even when no markers arrive. Trial grace is 30 seconds from the stop request during capture or natural flush. At timeout preserve staging, mark recovery pending, and explain that the writer may still be active. No forced termination. Suppress normal stall/completion shutdown paths while draining. Preserve the isolated profile until process absence and writer closure are confirmed. Do not assume the encoded file can be salvaged.
4. A natural flush can progress only with positive writer closure evidence. An ongoing transfer may finish without a flush deadline. Keep the source until identity, format-specific completeness and final destination are verified by the existing finalizer. On failure retain the previous verified entry and recovery artifacts. Never treat a console end echo or process exit alone as proof. Repeated stops leave verified clips intact.
5. Recovery must read the interruption flag before normal recovery or indexing and quarantine interrupted output. After restart, treat unknown or unpersisted phase transitions as recoverable. Never compare a previous process's monotonic clock with a new one. Restore the recording profile only through the existing verified restoration flow.

## Validation

Run from the repository root in PowerShell.

```powershell
rustc --edition 2021 --test app/src/batch_stop.rs -o "$env:TEMP/batch-stop-tests.exe"
& "$env:TEMP/batch-stop-tests.exe"
```

Six tests cover the phase transitions, deadline boundary, late start, duplicate stop, verification and conflict handling. Live scheduler cancellation, logging, interrupted-manifest changes, OS registration, crash recovery and TF2/HLAE tests for both media formats remain open.
