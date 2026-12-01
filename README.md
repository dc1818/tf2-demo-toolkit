# TF2 Demo Toolkit

Find a highlight in a recorded Team Fortress 2 match without replaying the whole match. A TF2 demo (`.dem`) stores game events rather than video. The toolkit reads those events, lists moments worth a second look, and lets you jump back into TF2 to watch a clip before recording it.

**[Download a beta](https://github.com/dc1818/tf2-demo-toolkit/releases)** · [Recording guide](PROJECT_GUIDE.md#record-clips) · [Manual camera guide](MANUAL_HLAE_CAMERA_GUIDE.md)

## Find your first clip

1. Download the package for your computer from Releases. On Windows, use the x64 installer or extract the entire portable ZIP. You don't need Rust to run a packaged build.
2. Open **Parse Demos**, select a demo or folder, choose where to save the analysis, and start parsing. Keep the original demos: the export is an index, not a copy of the match.
3. Open **Candidates**. Filter by player class, map, or tags. For example, search for `airshot, medic pick` to find moments tagged with both. Open **View Details** to see which events contributed to the score.

You can parse and browse on Windows, Linux, or macOS. Rankings help you narrow the search; a tag isn't proof that the play happened exactly as classified.

## Preview and record

Previewing needs TF2 and the map used in the demo. For recording on Windows, set the TF2 and [HLAE](https://www.advancedfx.org/download/) paths in **Recording Settings**, then choose an output folder. Set the [FFmpeg](https://ffmpeg.org/download.html) path if you want encoded video. Preview your candidate, then use **Record with HLAE** to capture it. For a different camera angle, the Director lets you place keyframes along a timeline.

Use the recording session for offline demo playback only. It launches TF2 with `-insecure`; don't join matchmaking or community servers from that instance.

## Working on the toolkit

The project is written in Rust with a Slint desktop interface. The [parser](parser/) reads match events, the [app](app/) turns them into searchable candidates and manages recording, and the [Director](director/) handles camera paths.

To build, use Rust 1.88 or newer and follow the [platform instructions](PROJECT_GUIDE.md#build-from-source). Run `cargo test --workspace` for the tests.

[Platform requirements and downloads](PROJECT_GUIDE.md#getting-started) · [Settings and recovery](PROJECT_GUIDE.md#tf2-settings-and-recovery) · [Report an issue](https://github.com/dc1818/tf2-demo-toolkit/issues)

This is a fan-made utility. The parser is based on [demostf/parser](https://codeberg.org/demostf/parser); recording resources include work from the [Lawena Recording Tool](https://github.com/quanticc/lawena-recording-tool). See [third-party notices](THIRD_PARTY_NOTICES.md) for credits.
