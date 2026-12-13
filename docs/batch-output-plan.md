# Batch output planner (R01, R02, R03)

The native command previews batch settings and proposed names for every saved candidate. It writes only the requested new report. It does not launch TF2, create media directories, move files, change preferences, update the recording index or mark clips complete.

## Run in PowerShell

Run from the test build directory. Use an existing output root and a fresh report path. The input must be a trusted export because identity checks read the referenced demo files.

~~~powershell
.\TF2_Demo_Toolkit.exe --plan-batch "D:\Match exports\frag_candidates.ndjson" "D:\Recorded clips" "D:\Batch plan.json" mp4 "-nojoy -threads 4"
~~~

The last two arguments are optional. Formats are mp4 (default), mov, avi, jpg and tga. Supply custom arguments as one quoted string after the format. Omit that string for the current empty batch default.

## Reading the proposal

- **R01** uses independent batch options. The existing manual validator rejects managed options such as -novid, -w and +exec. The batch preview additionally accepts only -high, -nojoy, -threads 1 through 256, -language with a simple language name, and +mat_queue_mode from -1 through 2. A repeated option, control character, unknown command or invalid value rejects the request. The report shows normalized arguments. The existing recorder always supplies -novid. No custom flag is sent to TF2 yet.
- **R02** keeps the established recording key in JSON and its first 24 hexadecimal digits in each proposed name. A readable primary category up to 20 characters and the first cue tick precede the key. A clip without cues uses its saved start tick. Existing files and duplicate proposals get suffixes beginning with _2. A missing demo has no proposed path. Each report is a snapshot. A future recorder must reserve paths again when writing and publish identity metadata only after verified finalization.
- **R03** counts distinct valid victim user IDs in the saved kill list, independently of the number of cue ticks or tags. A repeated victim counts once. Folders are 0 victims, 1 victim, 2 victims and 3+ victims. An invalid ID or inconsistent total goes to Unknown. The established category rule picks the name even when several tags apply. Encoded files go under Videos in the proposal. JPG and TGA use one directory per sequence under Image Sequences.

## Remaining checks

Keep the existing recorder and discovery rules in place until the layout and options are approved. The current image sequence scanner expects direct children. Before enabling these paths, extend discovery for both layouts, validate moved and renamed artifacts against the existing index, and test replacement failures. Confirm actual argument delivery and audio/configuration restoration in a controlled launch before enabling batch customization.
