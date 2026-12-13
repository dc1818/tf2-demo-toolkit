# C04 offline demo dates

Run from the repository root with Python 3.10 or newer. This tool prints one JSON object per demo to stdout. It never modifies a demo or export, stores associations, launches TF2, or queries a service.

~~~powershell
python tools/demo_dates.py 'C:\demos'
python tools/demo_dates.py --identify 'C:\demos\example.dem'
python tools/demo_dates.py --filename-offset=-03:00 --associate FULL_SHA256 scrim 'Team A v Team B' 'S1' '2026-08-08T00:30:00+00:00' 'team log' 'C:\demos\example.dem'
~~~

Replace FULL_SHA256 with the digest from the second command. Supply an association only after verifying the event against your own records. Use match or scrim and a dash for an unknown season. Repeat --associate to retain competing accounts. A digest matches identical bytes even after a copy or rename. An edited file needs separate verification. The command rejects unmatched digests. Hashing reads entire files, so target individual demos when practical.

* modified_utc is the filesystem modification time. It never establishes a match date.
* filename_time is inferred only from exact YYYY-MM-DD_HH-MM-SS.dem names. The clock zone remains unknown unless supplied. Use separate runs for different UTC offsets, including seasonal clock changes.
* associations preserve the supplied start time with its signed offset and verification source. user_verified describes the caller's assertion. The program cannot independently verify an event.
* uncertain flags conflicting accounts, calendar disagreement, invalid timestamps or unexpectedly early modification times. An overnight match can legitimately span dates. With no filename offset, a calendar mismatch is only a possible conflict. Review warnings before using any date.

Directory scans include immediate demo files only. The command does not parse game events or infer team, player, POV or SourceTV identity. Native integration, persisted metadata and external lookups remain outside this prototype.

Run the fixture checks with `python -B -m unittest discover -s tools -p test_demo_dates.py`.
