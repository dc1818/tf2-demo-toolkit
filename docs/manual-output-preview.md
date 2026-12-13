# Manual output preview (C06 and R04)

Run from the repository with a saved Director v7 session, the existing clip index, or both.

~~~powershell
python -B tools/manual_output_preview.py "D:\Clips" --session director_session.json --format "MOV - DNxHR" --takes 2 --index recorded_clip_index.ndjson
~~~

The preview prints JSON to stdout. It reads the specified inputs and lists direct children of the two proposed destination folders. It never opens media, follows paths supplied by the metadata, modifies settings, moves files or changes recorded status. Repeat --session to plan several sessions together. The default is one MP4 Standard take.

## Identifying recordings

The DirectorSession fields from build_director_session identify manual intent. A RecordingEntry identifies an automatic index entry, including the older recorded_utc timestamp spelling. Neither verifies media integrity. A shared candidate ID never combines the two sources. Ambiguous rows, unsupported schemas, malformed index lines and bare legacy paths stay unknown. A discarded session cannot be reconstructed from a filename alone. The optional recording_kind field in preview data must agree with the identified source.

For a future filter, offer Manual, Automatic and Unknown separately from recorded status. A manual session can have zero or many verified takes. Persist the session and individual take identities only in a separately versioned manifest after approval. Always use the existing automatic reconciliation and skip logic for batch status.

## Proposed destinations

* Encoded MP4, MOV and AVI takes go directly under Videos/Manual HLAE. Existing category subfolders remain untouched.
* JPG and TGA sequences each have a dedicated directory for the frames and audio. The preview proposes a directory per take. Today's manual finalizer groups loose files into one directory.
* Manual Sessions holds one folder per session for the Director JSON, camera path and recording log. The planner reserves that namespace even if only supporting data survived.
* The readable stem includes a bounded demo name, start tick and digest of session fields including the timestamped camera path. Numbered takes share the same stem. A case-insensitive collision on any requested take or support folder advances the whole group.

This is an offline proposal. A live writer would still need atomic reservation across processes, path-length checks, durable recovery and media validation. Live recording still uses manual_output_directory and finalize_manual_outputs unchanged. Tests use schema-based fixtures and temporary files.

~~~powershell
python -B -m unittest discover -s tools -p test_manual_output_preview.py -v
~~~
