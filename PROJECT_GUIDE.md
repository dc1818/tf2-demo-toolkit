# TF2 Demo Toolkit

A desktop tool for finding and recording clips from Team Fortress 2 demos. It parses `.dem` files, ranks possible highlights, and lets you preview or record the clips you want to keep.

I built this for working through demo collections without having to scrub through every match by hand. For shots that need a different angle, the manual MIRV workflow includes a Director overlay for placing and editing camera keyframes.

The application is written in Rust with a Slint interface. Parsing and candidate browsing work on Windows, Linux, and macOS. HLAE recording and manual MIRV sessions are Windows-only.

## What is Team Fortress 2?

[Team Fortress 2 (TF2)](https://store.steampowered.com/app/440/Team_Fortress_2/) is Valve's multiplayer first-person shooter. Players choose from nine character classes with different weapons and roles, then work together on objectives such as capturing control points or escorting a payload. Its movement, combat, and teamwork give players plenty of moments worth saving or reviewing.

TF2 can record matches as `.dem` files, usually called **demos**. These store game data that TF2 replays, rather than finished video. A **POV** demo records one player's perspective; a **SourceTV (STV)** demo records a spectator view of the match and can include multiple players. Demos use **ticks**, the game's simulation steps, to identify when events happened.

Turning a collection of demos into a highlight video usually means replaying matches, finding the right moments, and capturing each clip. TF2 Demo Toolkit reads those files, lists potential highlights such as sequences of kills, and helps you preview and record your selections. The Director adds controls for custom camera paths, so you can set up cinematic shots before recording footage for a video editor.

## Features

- Batch parsing with progress, time estimates, and a disk-space check before starting.
- Ranked candidates with kill ticks, player and map information, and tags for individual kills.
- Filters for class, map, server type, tags, score, and recorded status.
- Support for POV and STV demos, including bookmarks from `ds_mark`.
- Preview a selected clip in TF2 or record a batch with HLAE.
- MP4, MOV/DNxHR, AVI, TGA, and JPG output, with 60/120/240/480 FPS options.
- Manual camera paths with a keyframe timeline, editing controls, and XML save/load.
- Recording tracking to help avoid duplicate clips.
- Temporary recording profiles, TF2 configuration backups, and interrupted-session recovery.

Scores and tags are a way to narrow down the footage, not a substitute for watching it. Airshot detection and server-type classification use demo evidence and can still get things wrong.

## Getting started

### Download a ready-to-run package

Open [GitHub Releases](https://github.com/dc1818/tf2-demo-toolkit/releases) and choose a download for your computer. **Rust, Cargo, Visual Studio, Python, and .NET are not required.**

| Platform | Download | Start |
| --- | --- | --- |
| Windows x64 | `TF2-Demo-Toolkit-Windows-x64-Setup.exe` | Run the installer, then open Toolkit from the Start menu |
| Windows x64 portable | `TF2-Demo-Toolkit-Windows-x64-Portable.zip` | Extract everything and run `TF2_Demo_Toolkit.exe` |
| macOS Apple Silicon | `TF2-Demo-Toolkit-macOS-arm64.zip` | Unzip and open `TF2 Demo Toolkit.app` |
| macOS Intel | `TF2-Demo-Toolkit-macOS-x64.zip` | Unzip and open `TF2 Demo Toolkit.app` |
| Linux x64 | `TF2-Demo-Toolkit-Linux-x64.tar.gz` | Extract and run `./TF2_Demo_Toolkit.sh` |

Packages include Toolkit with integrated Director, the demo parser, and recording resources. Director opens automatically for Manual MIRV capture using the same Toolkit executable in a separate process; no separate Director executable is required. Keep portable package contents together. GitHub's **Source code** archives are for building the project yourself.

The filmstrip icon appears in the native window title bar and operating-system
launchers; the app's content header remains text-only. The Windows installer
offers an optional desktop shortcut. On Linux, extract the package to its final
location and run `./install-desktop.sh` to add Toolkit and its icon to your
application menu without administrator access. Rerun that script if you move
the folder. The macOS app bundle includes its Dock and Finder icon.

Linux requires glibc 2.35+ (Ubuntu 22.04 or newer or equivalent), a graphical X11/Wayland desktop, and graphics drivers. macOS packages require macOS 11 or newer. Beta downloads are not publisher-signed or Apple-notarized, so Windows SmartScreen or macOS may ask you to approve the app.

### Recording requirements

To preview or record demos, you need an installed copy of TF2 and the demo's map. HLAE recording also needs:

- [HLAE](https://www.advancedfx.org/download/) extracted with its hook files intact.
- [FFmpeg](https://ffmpeg.org/download.html) for encoded video output.
- Enough free space for the working captures as well as the finished clips.

Set the TF2 executable, HLAE executable, FFmpeg executable, and recording output folder in **Recording Settings**. For current 64-bit TF2 installations, select `tf_win64.exe`.

**Recording sessions are for offline demo playback only.** The helper launches TF2 with `-insecure` and `+sv_lan 1`. Do not join matchmaking or community servers from that instance. HLAE uses its normal game hook; the Director does not add another injected DLL.

## Find clips

For a SourceTV recording, enable **High Velocity tags (SourceTV)** in
**Set Options** before parsing. Search for **High Velocity** in Candidates
to see hitscan kills with corroborated movement of at least 600 units/s at
the shot. The option is off when you select a new demo batch. The tag is
shown on the qualifying kill tick and adds no score points.
[High Velocity evidence and command-line usage](docs/high-velocity.md)

The **Parse Demos** page guides you through **Select demos → Set options → Parse**. Choose or drag one or more files or a folder. Folder scans include subfolders, and the selected demo list shows what will be parsed. Export location, optional item schema, and performance controls appear only after selecting demos and continuing. Each option is explained, and Back preserves your choices. Performance starts at Normal for each new demo selection. Click the step headings to navigate; Parse stays disabled until the demos and export location pass pre-flight checks, while the item schema remains optional. Time and size estimates stay in the footer. The demo lists scroll inside their boxes while the page controls remain visible. The final review shows the selected files and settings; progress and the analysis log appear after parsing starts.

1. On **Parse Demos**, choose your demos or a folder, or drag them into the window.
2. Choose an export folder and performance profile. Review the time and space estimate before starting.
3. Open **Candidates** when analysis finishes.
4. Filter tags with comma-separated phrases to require every phrase (for example, `airshot, medic pick`). Matching ignores case, treats underscores and hyphens as spaces, and ignores empty comma entries. Without commas, the existing keyword search still works. Filters stay active when you click elsewhere. Filter the list and use **View Details** to inspect a candidate's kills, tags, and score breakdown.
5. Select one candidate and use **Preview Selected in TF2** to check the footage.

You can reopen an export with **Load Previously Parsed Export** instead of parsing the same demos again. Keep the original `.dem` files available: exports contain analysis, not a replacement for the footage.

POV demos only contain what was available to the recording player. STV demos can provide candidates from multiple players. Neither format guarantees that every player or event has enough data for every analysis rule.

## Record clips

**Recording Settings** opens as a guided flow: **Paths & output → Video & HUD → Encoding → Profile → MIRV shortcuts**. Click a step heading or use Back and Continue. Changes save automatically.

**New-user guide:** a one-time welcome offers a tour through demo selection, parse options and progress, candidate search/filters, all five recording settings tabs, and Preview / Manual Camera (MIRV) / Record Selected. Callouts follow the actual controls at desktop and compact window sizes. **Next** only explains or navigates; parsing and recording still require their normal app buttons and confirmations. Loading a previous export skips parsing.

In **Options**, **Start Guide** always starts at Parse Demos → Select Demos. **Skip** or Escape offers Pause or End; **Resume** continues a paused guide. **Show tooltips** separately controls everyday hover/focus help. **Reset Welcome for Next Launch** lets you test the first-launch screen without resetting paths, recording settings or selections. Existing installations will also receive the welcome once when upgrading to this guide version. Application Logs remain available inside Options.


Choose the format, resolution, FPS, and lead-in/outro in **Recording Settings**, then select candidates and use **Record with HLAE**.

The default is **MP4 - Standard**, using H.264 and AAC. Advanced encoding options include lossless AVI codecs, MP4 quality and compatibility controls, and DNxHR profiles. JPG quality is available when JPG output is selected.

Automatic recording uses the original POV camera, or the candidate's attacker in-eye view for STV demos. For a custom camera angle, use a manual MIRV session instead.

The helper checks recording space before starting, tracks completed outputs, and asks how to handle candidates that have already been recorded. If you choose to re-record, the old output is kept until its replacement finishes successfully.

### Output folders

Within the selected recording folder:

| Capture | Location |
| --- | --- |
| Automatic video | `Videos/<Primary Tag>/` |
| Automatic TGA/JPG sequence | `Image Sequences/<clip>/Frames/`, with WAV audio under `Audio/` |
| Manual MIRV capture | `Videos/Manual HLAE/<Primary Tag>/` |

Temporary captures and recovery files are kept separately from finished outputs. Successful batch sessions are cleaned up after finalization and TF2 restoration; interrupted sessions are retained for recovery.

## Manual MIRV and Director

Select exactly one candidate and click **Launch Manual MIRV Session**. TF2 loads the demo from tick 0, seeks forward in stages, and pauses at your selected lead-in. The HUD starts off.

Director opens a timeline above TF2 and a panel on the right. Use them to navigate frags, inspect keyframes, edit a selected keyframe, load a saved campath, or close TF2.

Default shortcuts:

| Key | Action |
| --- | --- |
| `[` | Advance about 0.25 seconds |
| `]` | Toggle HUD |
| `1` | Show shortcut help in the console |
| `2` | Go back about one second |
| `3` | Restart safely and return to the lead-in |
| `4` | Next frag, one second early; wraps to the first frag |
| `5` | Pause/resume |
| `6` | Enter MIRV camera and reset live FOV to the recording setting |
| `7` | Add keyframe |
| `8` | End manual input and enable campath playback |
| `9` / `0` | Start / stop recording |
| `-` | Print keyframes |
| `=` | Save campath XML |
| `F8` | Choose and load campath XML |
| `C` | Hide/show Director panel |
| `F11` | Switch focus between Director and TF2 |

Shortcuts can be changed in settings. Arrow keys are left available for MIRV camera movement.

A basic workflow is:

1. Press `6`, position the camera, and press `7`.
2. Advance the demo and repeat for the important moments.
3. Press `8`, then `3` to return to the lead-in, and `5` to preview.
4. Save the path with `=` when you are happy with it.
5. For recording, return to the lead-in with `3`, enable the path with `8`, then use **`5` → `9` → `0`**: resume, start recording, stop recording.
6. Close TF2 and let the helper finish processing the capture.

Editing a keyframe's FOV targets that keyframe's HLAE ID, not the whole path. Pressing `6` resets the live camera FOV without changing existing keyframes.

Same-session safe restarts keep the campath in memory. Saving creates an XML file; it does not automatically load that path in a future session. Use `F8` or the panel's load button to bring it back.

For detailed camera controls and POV troubleshooting, see the [manual HLAE camera guide](MANUAL_HLAE_CAMERA_GUIDE.md). Director's command delivery is described in [director/README.md](director/README.md).

### Manual launch options

**Manual Launch Options** accepts extra Source launch parameters such as `-high -nojoy` or `+mat_queue_mode 2`. The format checker rejects malformed input and options that conflict with the helper's offline settings, demo loading, or session controls.

A valid format does not mean an option is useful or supported by TF2. Leave this field empty unless you need a particular option.

## TF2 settings and recovery

Automatic HLAE and manual MIRV recording share the same profile backup and recovery system. Toolkit moves the original `tf/cfg` and `tf/custom` folders into the session backup, then creates a recording-only CFG from Recording Settings. Loose cosmetic files and cosmetic-only VPKs remain available in a working custom folder; user CFG/RC scripts and VPKs containing configuration scripts (including mastercomfig) are excluded. Recorded console commands in the demo are also disabled in the playback copy. Original binds, scripts, HUD/custom content, hitsounds, video settings, and the DX setting are restored after TF2 closes.

Before a normal Toolkit close completes, it stops the active recording's TF2 process and restores the original profile. Folder contents are checked against their pre-recording SHA-256 snapshots, alongside the existing DX-setting and file checks. If restoration or verification fails, Toolkit stays open with an error and retains recovery data for retry. Forced process termination or a power loss still uses interrupted-session recovery on the next launch. A restore retry preserves folders already returned to their original locations.

Keep the helper open while recording and finalizing. If TF2 crashes or a batch is interrupted, the helper tries to finalize usable captures and preserve unfinished work. Reopening the helper runs recovery for retained sessions.

Do not manually delete session backups while restoration or recovery is pending. Check the **Logs** page if recording, finalization, or restoration fails.

## Build from source

This section is for developers. To use the application, download a package from Releases above.

Install [Rust](https://rustup.rs/). The workspace requires Rust 1.88 or newer; GitHub Actions uses 1.88.0.

On Windows, the MSVC toolchain also needs Visual Studio Build Tools or Visual Studio Community with **Desktop development with C++** and a Windows SDK installed. VS Code alone does not provide `link.exe`.

```sh
git clone https://github.com/dc1818/tf2-demo-toolkit.git tf2-demo-toolkit
cd tf2-demo-toolkit
```

### Windows

Run `BUILD_RUST_APP.bat`. The script builds the workspace and packages TF2 Demo Toolkit with integrated Director, the parser, and recording resources in `dist/`.

### Linux and macOS

Run:

```sh
sh build_rust_app.sh
```

On Debian/Ubuntu, install the GUI dependency first:

```sh
sudo apt-get install libfontconfig1-dev
```

The desktop application builds on these platforms, but TF2/HLAE recording integration is Windows-only.

Existing installations keep their settings, recording history, and recovery data. The internal settings and backup folders retain their original names for compatibility.

### Checks

```sh
cargo check --workspace --all-targets
cargo test --workspace
```

GitHub Actions runs workspace checks and tests on Windows, Ubuntu, and macOS.

### Release maintenance

Every push to `main` runs [Downloadable releases](.github/workflows/release.yml), builds all four targets, checks the packaged executables, and publishes a uniquely versioned beta only when every platform passes. Version tags beginning with `v` and manual workflow runs use the same pipeline. Tagged releases initially remain prereleases so they can be reviewed before being marked stable.

The Windows MSVC runtime is statically linked through [.cargo/config.toml](.cargo/config.toml). Windows releases include a complete installer and portable ZIP. macOS packages are app bundles with checks against unbundled libraries. Linux packages include shared libraries and launchers, while relying on the documented host glibc and desktop requirements. SHA-256 checksums accompany each release.

When adding a native dependency, helper executable, or runtime asset, update [packaging/package.py](packaging/package.py) and the smoke checks before releasing. Keep runtime discovery relative to the installed application. Never require users to run a build script. Before promoting a beta to stable, test parsing and the relevant recording workflow on clean supported operating systems without development tools installed.

## Source layout

| Directory | Contents |
| --- | --- |
| `app/` | Desktop UI, analysis, filtering, recording, settings, and recovery |
| `parser/` | TF2 demo parser library and `export_all` binary |
| `director/` | MIRV Director companion and overlay UI |
| `app/ui/` | Slint components, theme, fonts, and class icons |
| `recording_resources_archive/` | Bundled recording resources |
| `.github/workflows/` | Cross-platform checks and release packaging |

The interface uses a TF2-inspired theme with full and compact layouts. The [Figma design](https://www.figma.com/design/Yr10mYuw4jcnQCMKuTPCH3) is available as a visual reference.

## Reporting issues

Use [GitHub Issues](https://github.com/dc1818/tf2-demo-toolkit/issues). Include the build or commit you used, the steps to reproduce the problem, the demo type (POV/STV), and any relevant logs. For recording problems, include your format, FPS, and HLAE version.

When possible, include a small demo that reproduces the issue. Remove private paths, player information, or anything else you do not want to share before uploading logs or demos.

## Credits and third-party assets

The parser is based on [demostf/parser](https://codeberg.org/demostf/parser) and is licensed under MIT or Apache-2.0. Recording assets come from the [Lawena Recording Tool](https://github.com/quanticc/lawena-recording-tool), with additional fonts and Valve class artwork used in the interface.

See [THIRD_PARTY_NOTICES.md](THIRD_PARTY_NOTICES.md) for asset credits and licensing details. HLAE and FFmpeg are separate downloads and are not bundled. This is a fan-made utility, not an official Valve tool.

### Data folders and manual-camera diagnostics

Toolkit stores local data and recording-session diagnostics in `%LOCALAPPDATA%\TF2 Demo Toolkit` on Windows. Settings use `%APPDATA%\TF2 Demo Toolkit`. On macOS/Linux, the platform's corresponding data, config, and cache directories use the same application name. The first launch migrates the former `TF2FragDemoHelper` folders, retaining settings, recorded status, and recoverable sessions. Conflicting folders are never overwritten. Close any older Toolkit instance before upgrading.

Generated game files use the `tf2_demo_toolkit_` prefix, including `tf/tf2_demo_toolkit_recording.log`, temporary CFGs, demo folders, and profile backups. Legacy recovery filenames remain supported for interrupted older recordings.

Preview, manual MIRV, and batch recording stage independent demo copies with recorded console commands disabled. This prevents the recorder's config reloads, graphics changes, and binds from overriding the playback profile while seeking. Network/gameplay packets, user-command packets, ticks, and packet offsets remain intact; the original demo is never edited. Staging requires space for full demo copies in the TF2 installation, and malformed or unsupported demos fail before launch. Session diagnostics report how many recorded console commands were neutralized.

Manual-camera sessions retain `manual_hlae_diagnostics.log`, `director_startup.log`, `director_telemetry.log`, and a snapshot of the TF2 console log under `Recording Sessions`. Director opens after the demo reaches its ready marker. If TF2 exits earlier, Toolkit reports that loading did not complete and keeps the logs. Toolkit's `crash.log` covers a Toolkit panic, not a native TF2 crash.

For a TF2 crash, check the Steam installation's `dumps` folder for a recent `crash_tf_win64.exe_*.dmp` matching the failed launch. A console log can show where loading stopped, but it does not contain the native exception and call stack needed to identify the crash fault. Keep the original demo and the session diagnostics alongside the dump when investigating.
