use crate::{
    models::{AppSettings, Candidate},
    preflight::{disk_space_for, format_bytes, require_disk_space},
};
mod image_sequence;
mod cooperative_stop;
pub use cooperative_stop::request_batch_stop;
use anyhow::{bail, Context, Result};
use chrono::Utc;
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::json;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeMap, BTreeSet, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::{self, BufRead, BufReader, Read, Seek, SeekFrom, Write},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::{Arc, OnceLock},
    thread,
    time::{Duration, Instant, SystemTime},
};
use tf2_mirv_director::{
    DirectorControl, DirectorCue, DirectorSession, DirectorShortcut, DIRECTOR_ACTION_FILE_PREFIX,
    DIRECTOR_ACTION_SLOTS, DIRECTOR_SESSION_SCHEMA,
    DIRECTOR_KEYFRAME_BEGIN_PREFIX, DIRECTOR_KEYFRAME_DIRTY_MARKER,
    DIRECTOR_KEYFRAME_END_PREFIX, DIRECTOR_LOAD_CAMPATH_REQUEST_MARKER,
    DIRECTOR_POLL_READY_MARKER, DIRECTOR_POLL_UNAVAILABLE_MARKER, DIRECTOR_TICK_MARKER_PREFIX,
    DIRECTOR_TICK_OFFSET_PREFIX,
};
use walkdir::WalkDir;
use zip::ZipArchive;

// Presentation state only; the recovery pointer remains the authority for safety.
#[derive(Clone, Copy, PartialEq)]
enum ConfigPhase { Original, Applying, Recording, Restoring, Restored, Attention }
static CONFIG_PHASE: Mutex<ConfigPhase> = Mutex::new(ConfigPhase::Original);
static RECORDING_INDEX_WRITER: Mutex<()> = Mutex::new(());

pub fn session_status(system: &mut sysinfo::System) -> (String, String, bool) {
    system.refresh_processes_specifics(sysinfo::ProcessesToUpdate::All, true,
        sysinfo::ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::OnlyIfNotSet));
    let tf2_open = system.processes().values().any(|process| {
        matches!(process.name().to_string_lossy().to_ascii_lowercase().as_str(),
            "tf.exe" | "tf_win64.exe" | "hl2.exe" | "hl2_linux" | "tf_linux64" | "tf_osx")
    });
    let phase = *CONFIG_PHASE.lock();
    let pointer = active_profile_path();
    let profile = match fs::read(&pointer) {
        Ok(bytes) => match serde_json::from_slice::<RecordingProfileSession>(&bytes) {
            Ok(profile) => Some(profile),
            Err(_) => return ("Config recovery needs attention".into(), "Cannot read recovery state".into(), true),
        },
        Err(error) if error.kind() == io::ErrorKind::NotFound => None,
        Err(_) => return ("Config recovery needs attention".into(), "Cannot read recovery state".into(), true),
    };
    let (config, warning) = config_status_label(phase, profile.is_some());
    let mut activity = if tf2_open { "TF2 open" } else { "TF2 closed" }.to_owned();
    if let Some(profile) = profile {
        let session = recording_sessions_root().join(&profile.session_id);
        if session.join("director_session.json").is_file() {
            // A live UI heartbeat avoids claiming that a spawned or crashed
            // companion has an open overlay. Old sessions cannot supply it.
            let director_session = session.join("director_session.json");
            let director_running = system.processes().values().any(|process|
                process.cmd().iter().any(|arg| Path::new(arg) == director_session));
            let heartbeat_age = session.join("director_overlay.heartbeat").metadata()
                .and_then(|meta| meta.modified()).ok()
                .and_then(|time| time.elapsed().ok());
            activity.push_str(" · ");
            activity.push_str(director_activity(tf2_open, director_running, heartbeat_age));
        }
    }
    (config.into(), activity, warning)
}

fn director_activity(tf2_open: bool, director_running: bool, heartbeat_age: Option<Duration>) -> &'static str {
    if !director_running { "Director overlay closed" }
    else if !tf2_open { "Director waiting for TF2" }
    else { match heartbeat_age {
        Some(age) if age < Duration::from_secs(4) => "Director overlay open",
        Some(_) => "Director not responding",
        None => "Director waiting for demo",
    } }
}

fn config_status_label(phase: ConfigPhase, pending_restore: bool) -> (&'static str, bool) {
    match (phase, pending_restore) {
        (ConfigPhase::Applying, _) => ("Applying recording settings config", false),
        (ConfigPhase::Restoring, _) => ("Restoring original config", false),
        (ConfigPhase::Attention, true) => ("Original config restoration required", true),
        (ConfigPhase::Recording, true) => ("Currently using recording settings config", false),
        (_, true) => ("Original config restoration pending", true),
        (ConfigPhase::Restored, false) => ("Original config restored", false),
        _ => ("Original config active", false),
    }
}

#[cfg(test)]
mod session_status_tests {
    use super::*;

    #[test]
    fn director_must_be_alive_and_responsive_to_report_open() {
        assert_eq!(director_activity(true, true, Some(Duration::ZERO)), "Director overlay open");
        assert_eq!(director_activity(true, false, Some(Duration::ZERO)), "Director overlay closed");
        assert_eq!(director_activity(true, true, None), "Director waiting for demo");
        assert_eq!(director_activity(false, true, None), "Director waiting for TF2");
        assert_eq!(director_activity(true, true, Some(Duration::from_secs(5))), "Director not responding");
    }

    #[test]
    fn pending_recovery_never_claims_original_settings_are_restored() {
        for phase in [ConfigPhase::Original, ConfigPhase::Restored] {
            assert_eq!(config_status_label(phase, true), ("Original config restoration pending", true));
        }
        assert_eq!(config_status_label(ConfigPhase::Recording, true), ("Currently using recording settings config", false));
        assert_eq!(config_status_label(ConfigPhase::Attention, true), ("Original config restoration required", true));
        assert_eq!(config_status_label(ConfigPhase::Restoring, true), ("Restoring original config", false));
        assert_eq!(config_status_label(ConfigPhase::Original, false), ("Original config active", false));
        assert_eq!(config_status_label(ConfigPhase::Restored, false), ("Original config restored", false));
    }
}

const PROFILE_FOLDER: &str = "tf2_demo_toolkit_recording";
const PROFILE_CFG: &str = "tf2_demo_toolkit_recording_profile.cfg";
const RESOURCE_CACHE_VERSION: &str = "bundled_resources_v2";
const RECORDING_FLUSH_TICKS: i64 = 133;
const VDM_ACTION_GAP_TICKS: i64 = 2;
const MANUAL_SEEK_STEP_TICKS: i64 = 15_000;
// Native preview only. Allow normal playback between each forward jump.
const PREVIEW_SEEK_SETTLE_TICKS: i64 = 67;
const PREVIEW_SEEK_STEPS: [Option<i64>; 4] = [Some(MANUAL_SEEK_STEP_TICKS), Some(5_000), Some(1_000), None];
const PREVIEW_STARTED_MARKER: &str = "TF2TK_PREVIEW_PLAYBACK_STARTED";
const PREVIEW_READY_MARKER: &str = "TF2TK_PREVIEW_READY";
// TF2 demos normally run at 66.666... ticks per second. The one-second
// workflow uses the nearest whole demo tick and is corrected by the next live
// HLAE marker as soon as playback advances.
const MANUAL_ONE_SECOND_TICKS: i64 = 67;
// Keep the HLAE curve alive across the full practical Source demo range. A
// clip-bounded curve cannot report ticks after a backwards seek crosses the
// selected lead-in or after the staged demo is reloaded.
const DIRECTOR_TELEMETRY_FIRST_TICK: i64 = 1;
const DIRECTOR_TELEMETRY_LAST_TICK: i64 = i32::MAX as i64 - 1;
const TF2_ABSENT_CONFIRMATIONS: u8 = 8;
const MAX_RECOVERY_DIRECTORY_ENTRIES: usize = 512;
const MAX_RECOVERY_SESSIONS_PER_STARTUP: usize = 32;
const MAX_RECOVERY_MANIFEST_BYTES: u64 = 8 * 1024 * 1024;
const MAX_RECOVERY_CLIPS_PER_SESSION: usize = 1_000;
const MAX_AUTOMATIC_RECOVERY_ATTEMPTS: u32 = 3;
const MAX_RECORDING_INDEX_BYTES: u64 = 64 * 1024 * 1024;
const MAX_RECORDING_INDEX_ENTRIES: usize = 500_000;
const RECOVERY_ATTEMPTS_FILE: &str = "automatic_recovery_attempts.txt";
const RECOVERY_DISABLED_FILE: &str = "AUTOMATIC_RECOVERY_DISABLED.txt";

#[derive(Clone)]
struct DemoSignatureCacheEntry {
    length: u64,
    modified: Option<SystemTime>,
    signature: String,
}

static DEMO_SIGNATURE_CACHE: OnceLock<Mutex<HashMap<PathBuf, DemoSignatureCacheEntry>>> =
    OnceLock::new();
static PORTABLE_DEMO_SIGNATURE_CACHE: OnceLock<Mutex<HashMap<PathBuf, DemoSignatureCacheEntry>>> =
    OnceLock::new();

#[derive(Clone, Debug, PartialEq, Eq)]
struct ManualLaunchToken {
    text: String,
    starts_quoted: bool,
}

fn tokenize_manual_launch_options(value: &str) -> Result<Vec<ManualLaunchToken>> {
    let mut quoted = false;
    let mut token = String::new();
    let mut token_started = false;
    let mut token_starts_quoted = false;
    let mut tokens = Vec::new();
    for character in value.chars() {
        match character {
            '"' => {
                if !token_started {
                    token_starts_quoted = true;
                }
                token_started = true;
                quoted = !quoted;
            }
            character if character.is_whitespace() && !quoted => {
                if token_started {
                    tokens.push(ManualLaunchToken {
                        text: std::mem::take(&mut token),
                        starts_quoted: token_starts_quoted,
                    });
                    token_started = false;
                    token_starts_quoted = false;
                }
            }
            character => {
                token_started = true;
                token.push(character);
            }
        }
    }
    if quoted {
        bail!("contains an unmatched double quote");
    }
    if token_started {
        tokens.push(ManualLaunchToken {
            text: token,
            starts_quoted: token_starts_quoted,
        });
    }
    Ok(tokens)
}

fn is_negative_number(token: &str) -> bool {
    token.starts_with('-') && token.len() > 1 && token.parse::<f64>().is_ok()
}

fn manual_launch_option_name(token: &str) -> &str {
    token.split_once('=').map(|(name, _)| name).unwrap_or(token)
}

fn validated_manual_launch_options(value: &str) -> Result<&str> {
    let value = value.trim();
    if value.len() > 1024 {
        bail!("must be 1024 characters or fewer");
    }
    if value.chars().any(|character| character.is_control()) || value.contains(';') {
        bail!("cannot contain control characters or semicolons");
    }

    let tokens = tokenize_manual_launch_options(value)?;
    let mut saw_option = false;
    for token in &tokens {
        let prefixed = !token.starts_quoted
            && !is_negative_number(&token.text)
            && (token.text.starts_with('-') || token.text.starts_with('+'));
        if prefixed {
            let name = manual_launch_option_name(&token.text);
            if name.starts_with("--") {
                bail!(
                    "'{name}' uses GNU-style '--'; Source launch options use one '-' or '+'"
                );
            }
            let option_name = &name[1..];
            if option_name.is_empty()
                || !option_name
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric() || matches!(character, '_' | '-'))
            {
                bail!("'{name}' is not a valid Source launch option or startup command");
            }
            saw_option = true;
        } else if !saw_option {
            bail!(
                "'{}' must begin with -option or +command; bare words are only allowed as values",
                token.text
            );
        }
    }

    const MANAGED_OPTIONS: &[&str] = &[
        "-steam",
        "-insecure",
        "-secure",
        "-enablefakeip",
        "-game",
        "-afxgame",
        "-novid",
        "-window",
        "-windowed",
        "-sw",
        "-startwindowed",
        "-noborder",
        "-fullscreen",
        "-full",
        "-console",
        "-no_texture_stream",
        "-w",
        "-width",
        "-h",
        "-height",
        "-dxlevel",
        "+connect",
        "+map",
        "+playdemo",
        "+sv_lan",
        "+mirv_pgl",
        "+exec",
        "+tf_delete_temp_files",
    ];
    if let Some(option) = tokens
        .iter()
        .filter(|token| !token.starts_quoted)
        .map(|token| manual_launch_option_name(&token.text).to_ascii_lowercase())
        .find(|token| MANAGED_OPTIONS.contains(&token.as_str()))
    {
        bail!(
            "'{option}' is managed by the Helper and cannot be overridden"
        );
    }
    Ok(value)
}

pub fn validate_manual_launch_options(value: &str) -> Result<()> {
    validated_manual_launch_options(value).map(|_| ())
}

fn manual_hlae_game_arguments(
    settings: &AppSettings,
    width: u32,
    height: u32,
    staged_demo: &str,
) -> Result<String> {
    let custom = validated_manual_launch_options(&settings.manual_hlae_launch_options)?;
    let custom = (!custom.is_empty()).then(|| format!("{custom} ")).unwrap_or_default();
    let dx_argument = if settings
        .dx_level
        .trim()
        .to_ascii_lowercase()
        .starts_with("default")
    {
        String::new()
    } else {
        format!(
            "-dxlevel {} ",
            settings.dx_level.split_whitespace().next().unwrap_or("98")
        )
    };
    Ok(format!(
        "-steam -insecure +sv_lan 1 -novid -window -noborder -console -no_texture_stream -afxGame tf {custom}-w {width} -h {height} {dx_argument}+tf_delete_temp_files 0 +exec tf2_demo_toolkit_offline.cfg +exec tf2_demo_toolkit_recording_profile.cfg +exec tf2_demo_toolkit_manual.cfg +playdemo {staged_demo}",
    ))
}

#[derive(Clone, Debug)]
pub enum RecordingProgress {
    Status(String),
    ClipStarted {
        candidate_id: String,
        current: usize,
        total: usize,
    },
    ClipCompleted {
        candidate_id: String,
        output_path: PathBuf,
    },
    Finished {
        completed: usize,
        failed: usize,
        session: Option<PathBuf>,
    },
    ManualFinished {
        output_path: PathBuf,
        session: Option<PathBuf>,
        problem: Option<String>,
    },
}

pub type RecordingProgressSink = Arc<dyn Fn(RecordingProgress) + Send + Sync>;

#[derive(Clone, Debug)]
pub struct ManualHlaeLaunch {
    pub target_tick: i64,
    pub output_path: PathBuf,
    pub session: PathBuf,
    pub director_session: PathBuf,
}

#[derive(Clone, Debug, Default)]
pub struct RecordingRecoveryReport {
    pub scanned_sessions: usize,
    pub recovered_clips: usize,
    pub indexed_clips: usize,
    pub removed_sessions: usize,
    pub retained_sessions: usize,
    pub deferred_sessions: usize,
    pub disabled_sessions: usize,
    pub errors: Vec<String>,
}

impl RecordingRecoveryReport {
    pub fn summary(&self) -> String {
        if self.scanned_sessions == 0
            && self.deferred_sessions == 0
            && self.disabled_sessions == 0
            && self.errors.is_empty()
        {
            return "No interrupted recording outputs needed recovery".into();
        }
        let mut summary = format!(
            "Recording recovery finished: {} session(s) checked, {} clip(s) finalized, {} existing output(s) indexed, {} completed session(s) cleaned up, {} session(s) retained",
            self.scanned_sessions,
            self.recovered_clips,
            self.indexed_clips,
            self.removed_sessions,
            self.retained_sessions,
        );
        if self.disabled_sessions > 0 {
            summary.push_str(&format!(
                "; {} damaged/repeatedly failing session(s) disabled from automatic recovery",
                self.disabled_sessions
            ));
        }
        if self.deferred_sessions > 0 {
            summary.push_str(&format!(
                "; {} additional session(s) deferred to a later launch",
                self.deferred_sessions
            ));
        }
        if !self.errors.is_empty() {
            summary.push_str(&format!(
                "; {} issue(s) remain in the retained session logs",
                self.errors.len()
            ));
        }
        summary
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct StoredRecordingManifest {
    output_format: String,
    ffmpeg_executable: PathBuf,
    game_directory: PathBuf,
    image_completion_version: Option<u32>,
    encoding: Option<StoredMp4Encoding>,
    avi_encoding: Option<StoredAviEncoding>,
    dnxhr_encoding: Option<StoredDnxhrEncoding>,
    clips: Vec<StoredRecordingClip>,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct StoredMp4Encoding {
    compatibility: String,
    video_codec: String,
    pixel_format: String,
    h264_profile: String,
    crf: u8,
    encoder_preset: String,
    audio_codec: String,
    audio_bitrate_kbps: u32,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct StoredAviEncoding {
    video_codec: String,
    pixel_format: String,
}

#[derive(Clone, Debug, Default, Deserialize, Serialize)]
#[serde(default)]
struct StoredDnxhrEncoding {
    profile: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EffectiveMp4Encoding {
    compatibility: String,
    video_codec: String,
    pixel_format: String,
    h264_profile: String,
    ffmpeg_profile: String,
    crf: Option<u8>,
    encoder_preset: Option<String>,
    audio_codec: String,
    audio_bitrate_kbps: u32,
    custom_hlae_preset: bool,
}

impl EffectiveMp4Encoding {
    fn summary(&self, resolution: &str, fps: u32) -> String {
        let quality = match (self.crf, self.encoder_preset.as_deref()) {
            (Some(crf), Some(preset)) => format!("Quality: CRF {crf}\nEncoder Preset: {preset}"),
            _ => "Quality: Existing HLAE afxFfmpeg preset".into(),
        };
        format!(
            "Video Encoding\n{} / {}\n{} @ {} FPS\nPixel Format: {}\n{}\nAudio: {} {} kbps\nCompatibility: {}",
            self.video_codec,
            self.h264_profile,
            resolution,
            fps,
            self.pixel_format,
            quality,
            self.audio_codec,
            self.audio_bitrate_kbps,
            self.compatibility,
        )
    }

    fn diagnostic(&self) -> String {
        let quality = match (self.crf, self.encoder_preset.as_deref()) {
            (Some(crf), Some(preset)) => {
                format!("[Recording] CRF: {crf}\n[Recording] Preset: {preset}")
            }
            _ => "[Recording] Quality: existing HLAE afxFfmpeg preset".into(),
        };
        format!(
            "[Recording] Encoder: libx264\n[Recording] H.264 Profile: {}\n[Recording] Pixel Format: {}\n{}\n[Recording] Audio: AAC {}k\n[Recording] Compatibility: {}",
            self.ffmpeg_profile,
            self.pixel_format,
            quality,
            self.audio_bitrate_kbps,
            self.compatibility,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EffectiveAviEncoding {
    display_codec: String,
    ffmpeg_codec: Option<String>,
    pixel_format: String,
    custom_hlae_preset: bool,
}

impl EffectiveAviEncoding {
    fn summary(&self, resolution: &str, fps: u32) -> String {
        format!(
            "Video Encoding\nAVI / {}\n{} @ {} FPS\nPixel Format: {}\nAudio: PCM 16-bit",
            self.display_codec, resolution, fps, self.pixel_format,
        )
    }

    fn diagnostic(&self) -> String {
        format!(
            "[Recording] Container: AVI\n[Recording] Encoder: {}\n[Recording] Pixel Format: {}\n[Recording] Audio: PCM s16le",
            self.ffmpeg_codec.as_deref().unwrap_or("existing HLAE afxFfmpegRaw preset"),
            self.pixel_format,
        )
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
struct EffectiveDnxhrEncoding {
    profile: String,
    ffmpeg_profile: String,
    pixel_format: String,
    bit_depth: u8,
}

impl EffectiveDnxhrEncoding {
    fn summary(&self, resolution: &str, fps: u32) -> String {
        format!(
            "Video Encoding\nAvid DNxHR {} / MOV\n{} @ {} FPS\nPixel Format: {} ({}-bit)\nAudio: PCM 16-bit\nEditing intermediate: very large files",
            self.profile, resolution, fps, self.pixel_format, self.bit_depth,
        )
    }

    fn diagnostic(&self) -> String {
        format!(
            "[Recording] Container: MOV\n[Recording] Encoder: dnxhd\n[Recording] DNxHR Profile: {}\n[Recording] Pixel Format: {} ({}-bit)\n[Recording] Audio: PCM s16le",
            self.ffmpeg_profile, self.pixel_format, self.bit_depth,
        )
    }
}

#[derive(Clone, Debug, Default, Deserialize)]
#[serde(default)]
struct StoredRecordingClip {
    order: usize,
    source_demo: String,
    candidate_id: String,
    recording_key: String,
    demo_content_signature: String,
    start_tick: i64,
    end_tick: i64,
    candidate_clip_start_tick: Option<i64>,
    candidate_clip_end_tick: Option<i64>,
    attacker_user_id: i64,
    recording_identifier: String,
    expected_output_path: PathBuf,
    actual_output_path: Option<PathBuf>,
    output_fingerprint: Option<String>,
    working_path: Option<PathBuf>,
    frames_path: Option<PathBuf>,
    audio_path: Option<PathBuf>,
    native_capture_base: String,
    replace_existing: bool,
}

#[derive(Clone, Debug)]
pub struct RecordingSpaceEstimate {
    pub clip_count: usize,
    pub duration_seconds: f64,
    pub frame_count: u64,
    pub final_output_bytes: u64,
    pub peak_working_bytes: u64,
    pub safety_headroom_bytes: u64,
    pub required_free_bytes: u64,
    pub available_free_bytes: u64,
    pub output_volume: PathBuf,
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub fps: u32,
    pub jpg_quality: u8,
    pub encoding_summary: Option<String>,
}

impl RecordingSpaceEstimate {
    pub fn has_enough_space(&self) -> bool {
        self.available_free_bytes >= self.required_free_bytes
    }

    pub fn ensure_space(&self, output: &Path) -> Result<()> {
        require_disk_space(output, self.required_free_bytes, "HLAE recording")?;
        Ok(())
    }

    pub fn summary(&self) -> String {
        let status = if self.has_enough_space() {
            "PASS"
        } else {
            "BLOCKED — insufficient free space"
        };
        let quality = if self.format == "JPG Image Sequence" {
            format!(" at quality {}", self.jpg_quality)
        } else {
            String::new()
        };
        let mut summary = format!(
            "Recording pre-flight ({status})\n{} clip(s), {:.1} seconds, {} frames\n{}x{} at {} FPS, {}{}\nEstimated finalized output: {}\nEstimated peak working use (including the largest in-progress encoded capture): {}\nSafety headroom (20%, minimum 1 GB): {}\nRequired free space: {}\nAvailable on {}: {}\nCompressed-video estimates vary with scene complexity.",
            self.clip_count,
            self.duration_seconds,
            format_number(self.frame_count),
            self.width,
            self.height,
            self.fps,
            self.format,
            quality,
            format_bytes(self.final_output_bytes as f64),
            format_bytes(self.peak_working_bytes as f64),
            format_bytes(self.safety_headroom_bytes as f64),
            format_bytes(self.required_free_bytes as f64),
            self.output_volume.display(),
            format_bytes(self.available_free_bytes as f64),
        );
        if let Some(encoding) = &self.encoding_summary {
            summary.push_str("\n\n");
            summary.push_str(encoding);
        }
        summary
    }
}

fn effective_mp4_encoding(settings: &AppSettings) -> Result<Option<EffectiveMp4Encoding>> {
    if !settings.recording_format.starts_with("MP4")
        || settings.recording_format.contains("Lossless")
    {
        return Ok(None);
    }
    let audio_bitrate_kbps = match settings.mp4_audio_bitrate_kbps {
        192 | 256 | 320 => settings.mp4_audio_bitrate_kbps,
        value => bail!("unsupported AAC bitrate: {value} kbps"),
    };
    let compatibility = settings.mp4_compatibility.as_str();
    if compatibility == "Maximum Color Quality" {
        return Ok(Some(EffectiveMp4Encoding {
            compatibility: compatibility.into(),
            video_codec: "H.264 / libx264".into(),
            pixel_format: "yuv444p".into(),
            h264_profile: "High 4:4:4 Predictive".into(),
            ffmpeg_profile: "high444".into(),
            crf: None,
            encoder_preset: None,
            audio_codec: "AAC".into(),
            audio_bitrate_kbps,
            custom_hlae_preset: false,
        }));
    }
    let (pixel_format, h264_profile, ffmpeg_profile, crf, encoder_preset) =
        if compatibility == "Custom" {
            if settings.mp4_video_codec != "H.264 / libx264" {
                bail!("unsupported MP4 video codec: {}", settings.mp4_video_codec);
            }
            if settings.mp4_audio_codec != "AAC" {
                bail!("unsupported MP4 audio codec: {}", settings.mp4_audio_codec);
            }
            let (profile_name, ffmpeg_name) = match settings.mp4_pixel_format.as_str() {
                "yuv420p" => ("High", "high"),
                "yuv422p" => ("High 4:2:2", "high422"),
                "yuv444p" => ("High 4:4:4 Predictive", "high444"),
                value => bail!("unsupported MP4 pixel format: {value}"),
            };
            if settings.mp4_h264_profile != profile_name {
                bail!(
                    "{} requires the {} H.264 profile",
                    settings.mp4_pixel_format,
                    profile_name
                );
            }
            if settings.mp4_crf > 35 {
                bail!("MP4 CRF must be between 0 and 35");
            }
            if !matches!(
                settings.mp4_encoder_preset.as_str(),
                "veryfast" | "faster" | "fast" | "medium" | "slow" | "slower"
            ) {
                bail!(
                    "unsupported x264 encoder preset: {}",
                    settings.mp4_encoder_preset
                );
            }
            (
                settings.mp4_pixel_format.as_str(),
                profile_name,
                ffmpeg_name,
                settings.mp4_crf,
                settings.mp4_encoder_preset.clone(),
            )
        } else if compatibility == "DaVinci Resolve / Universal" {
            ("yuv420p", "High", "high", 18, "medium".into())
        } else {
            bail!("unsupported MP4 compatibility preset: {compatibility}");
        };
    Ok(Some(EffectiveMp4Encoding {
        compatibility: compatibility.into(),
        video_codec: "H.264 / libx264".into(),
        pixel_format: pixel_format.into(),
        h264_profile: h264_profile.into(),
        ffmpeg_profile: ffmpeg_profile.into(),
        crf: Some(crf),
        encoder_preset: Some(encoder_preset),
        audio_codec: "AAC".into(),
        audio_bitrate_kbps,
        custom_hlae_preset: true,
    }))
}

fn effective_avi_encoding(settings: &AppSettings) -> Result<Option<EffectiveAviEncoding>> {
    if settings.recording_format != "AVI - Raw" {
        return Ok(None);
    }
    let encoding = match settings.avi_video_codec.as_str() {
        "Original HLAE Raw" => EffectiveAviEncoding {
            display_codec: "Uncompressed Raw (original preset)".into(),
            ffmpeg_codec: None,
            pixel_format: "HLAE Native".into(),
            custom_hlae_preset: false,
        },
        "FFV1 Lossless" => EffectiveAviEncoding {
            display_codec: "FFV1 Lossless".into(),
            ffmpeg_codec: Some("ffv1".into()),
            pixel_format: match settings.avi_pixel_format.as_str() {
                "bgr0" | "yuv422p" | "yuv444p" => settings.avi_pixel_format.clone(),
                value => bail!("unsupported FFV1 pixel format: {value}"),
            },
            custom_hlae_preset: true,
        },
        "HuffYUV Lossless" => EffectiveAviEncoding {
            display_codec: "HuffYUV Lossless".into(),
            ffmpeg_codec: Some("huffyuv".into()),
            pixel_format: match settings.avi_pixel_format.as_str() {
                "rgb24" | "yuv422p" => settings.avi_pixel_format.clone(),
                value => bail!("unsupported HuffYUV pixel format: {value}"),
            },
            custom_hlae_preset: true,
        },
        value => bail!("unsupported AVI video codec: {value}"),
    };
    if settings.avi_video_codec == "Original HLAE Raw"
        && settings.avi_pixel_format != encoding.pixel_format
    {
        bail!(
            "{} requires the {} pixel format",
            settings.avi_video_codec,
            encoding.pixel_format
        );
    }
    Ok(Some(encoding))
}

fn effective_dnxhr_encoding(settings: &AppSettings) -> Result<Option<EffectiveDnxhrEncoding>> {
    if settings.recording_format != "MOV - DNxHR" {
        return Ok(None);
    }
    let (ffmpeg_profile, pixel_format, bit_depth) = match settings.dnxhr_profile.as_str() {
        "LB" => ("dnxhr_lb", "yuv422p", 8),
        "SQ" => ("dnxhr_sq", "yuv422p", 8),
        "HQ" => ("dnxhr_hq", "yuv422p", 8),
        "HQX" => ("dnxhr_hqx", "yuv422p10le", 10),
        "444" => ("dnxhr_444", "gbrp10le", 10),
        value => bail!("unsupported DNxHR profile: {value}"),
    };
    Ok(Some(EffectiveDnxhrEncoding {
        profile: settings.dnxhr_profile.clone(),
        ffmpeg_profile: ffmpeg_profile.into(),
        pixel_format: pixel_format.into(),
        bit_depth,
    }))
}

fn effective_encoding_summary(
    settings: &AppSettings,
    resolution: &str,
    fps: u32,
) -> Result<Option<String>> {
    if let Some(encoding) = effective_mp4_encoding(settings)? {
        return Ok(Some(encoding.summary(resolution, fps)));
    }
    if let Some(encoding) = effective_avi_encoding(settings)? {
        return Ok(Some(encoding.summary(resolution, fps)));
    }
    if let Some(encoding) = effective_dnxhr_encoding(settings)? {
        return Ok(Some(encoding.summary(resolution, fps)));
    }
    Ok(None)
}

fn encoded_extension(settings: &AppSettings) -> &'static str {
    if settings.recording_format.contains("AVI") {
        "avi"
    } else if settings.recording_format == "MOV - DNxHR" {
        "mov"
    } else {
        "mp4"
    }
}

fn encoded_media_name(settings: &AppSettings) -> &'static str {
    match encoded_extension(settings) {
        "avi" => "video.avi",
        "mov" => "video.mov",
        _ => "video.mp4",
    }
}

fn encoded_muxing_name(settings: &AppSettings) -> &'static str {
    match encoded_extension(settings) {
        "avi" => "video_muxing.avi",
        "mov" => "video_muxing.mov",
        _ => "video_muxing.mp4",
    }
}

fn mp4_encoding_manifest(settings: &AppSettings) -> Option<StoredMp4Encoding> {
    settings
        .recording_format
        .starts_with("MP4")
        .then(|| StoredMp4Encoding {
            compatibility: settings.mp4_compatibility.clone(),
            video_codec: settings.mp4_video_codec.clone(),
            pixel_format: settings.mp4_pixel_format.clone(),
            h264_profile: settings.mp4_h264_profile.clone(),
            crf: settings.mp4_crf,
            encoder_preset: settings.mp4_encoder_preset.clone(),
            audio_codec: settings.mp4_audio_codec.clone(),
            audio_bitrate_kbps: settings.mp4_audio_bitrate_kbps,
        })
}

fn avi_encoding_manifest(settings: &AppSettings) -> Option<StoredAviEncoding> {
    (settings.recording_format == "AVI - Raw").then(|| StoredAviEncoding {
        video_codec: settings.avi_video_codec.clone(),
        pixel_format: settings.avi_pixel_format.clone(),
    })
}

fn dnxhr_encoding_manifest(settings: &AppSettings) -> Option<StoredDnxhrEncoding> {
    (settings.recording_format == "MOV - DNxHR").then(|| StoredDnxhrEncoding {
        profile: settings.dnxhr_profile.clone(),
    })
}

pub fn estimate_recording_space(
    candidates: &[Candidate],
    settings: &AppSettings,
) -> Result<RecordingSpaceEstimate> {
    if candidates.is_empty() {
        bail!("select one or more candidates");
    }
    crate::output_plan::options(&settings.batch_launch_options)
        .context("invalid batch launch options")?;
    if settings.recording_output_directory.as_os_str().is_empty() {
        bail!("choose a recording output location");
    }
    let (width, height) = parse_resolution(&settings.resolution);
    let fps = settings.capture_fps.max(1);
    let encoding_summary = effective_encoding_summary(settings, &settings.resolution, fps)?;
    let pixels = width as f64 * height as f64;
    let quality = settings.jpg_quality.clamp(1, 100) as f64;
    let bytes_per_frame = match settings.recording_format.as_str() {
        "JPG Image Sequence" => pixels * (0.025 + 0.0032 * quality),
        "TGA Image Sequence" => pixels * 3.0 + 18.0,
        "MP4 - Standard" => pixels * 0.01125,
        "MP4 - Compatible" => pixels * 0.00875,
        "MP4 - Lossless" => pixels * 1.25,
        "AVI - Raw" => pixels * 3.0,
        "MOV - DNxHR" => {
            let reference_bytes = match settings.dnxhr_profile.as_str() {
                "LB" => 188_416.0,
                "SQ" => 602_112.0,
                "HQ" | "HQX" => 909_312.0,
                "444" => 1_822_720.0,
                _ => 909_312.0,
            };
            reference_bytes * pixels / (1920.0 * 1080.0)
        }
        _ => pixels * 0.01125,
    };
    let image_sequence = settings.recording_format.contains("Image");
    let raw_audio_bytes_per_second = 48_000.0 * 2.0 * 2.0;
    let final_audio_bytes_per_second = if image_sequence
        || settings.recording_format.contains("AVI")
        || settings.recording_format == "MOV - DNxHR"
    {
        raw_audio_bytes_per_second
    } else {
        settings.mp4_audio_bitrate_kbps as f64 * 1_000.0 / 8.0
    };
    let mut duration_seconds = 0.0;
    let mut frame_count = 0u64;
    let mut final_output_bytes = 0u64;
    let mut largest_encoded_working_clip = 0u64;
    let mut clip_count = 0;
    for (_, candidate) in unique_recording_candidates(candidates.iter().enumerate()) {
        clip_count += 1;
        let (start, end) = clip_window(candidate, settings);
        let seconds = (end - start).max(1) as f64 / 66.666_666_7;
        let frames = (seconds * fps as f64).ceil().max(1.0) as u64;
        let video_bytes = (frames as f64 * bytes_per_frame).ceil() as u64;
        let raw_audio_bytes = (seconds * raw_audio_bytes_per_second).ceil() as u64;
        let final_audio_bytes = (seconds * final_audio_bytes_per_second).ceil() as u64;
        duration_seconds += seconds;
        frame_count = frame_count.saturating_add(frames);
        final_output_bytes = final_output_bytes
            .saturating_add(video_bytes)
            .saturating_add(final_audio_bytes);
        if !image_sequence {
            largest_encoded_working_clip =
                largest_encoded_working_clip.max(video_bytes.saturating_add(raw_audio_bytes));
        }
    }
    let metadata_allowance = 32 * 1024 * 1024 + clip_count as u64 * 64 * 1024;
    let peak_working_bytes = final_output_bytes
        .saturating_add(largest_encoded_working_clip)
        .saturating_add(metadata_allowance);
    let safety_headroom_bytes = (peak_working_bytes / 5).max(1024 * 1024 * 1024);
    let required_free_bytes = peak_working_bytes.saturating_add(safety_headroom_bytes);
    let disk = disk_space_for(&settings.recording_output_directory)?;
    Ok(RecordingSpaceEstimate {
        clip_count,
        duration_seconds,
        frame_count,
        final_output_bytes,
        peak_working_bytes,
        safety_headroom_bytes,
        required_free_bytes,
        available_free_bytes: disk.available_bytes,
        output_volume: disk.mount_point,
        format: settings.recording_format.clone(),
        width,
        height,
        fps,
        jpg_quality: settings.jpg_quality,
        encoding_summary,
    })
}

#[derive(Clone, Debug)]
struct PreparedClip {
    order: usize,
    candidate: Candidate,
    start_tick: i64,
    end_tick: i64,
    config_base: String,
    capture_base: String,
    recording_key: String,
    demo_signature: String,
    recording_identifier: String,
    working_path: Option<PathBuf>,
    final_output_path: PathBuf,
    frames_path: Option<PathBuf>,
    audio_path: Option<PathBuf>,
    replace_existing: bool,
}

#[derive(Default)]
struct RecordingMarkerState {
    batch_finished: bool,
    finalized_markers: usize,
    started_clips: HashSet<String>,
}

struct TemporaryPathGuard {
    paths: Vec<PathBuf>,
    armed: bool,
}

impl TemporaryPathGuard {
    fn new(paths: Vec<PathBuf>) -> Self {
        Self { paths, armed: true }
    }
    fn disarm(&mut self) {
        self.armed = false;
    }
}

impl Drop for TemporaryPathGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        for path in &self.paths {
            if path.is_dir() {
                let _ = fs::remove_dir_all(path);
            } else if path.is_file() {
                let _ = fs::remove_file(path);
            }
        }
    }
}

fn legacy_profile_folder() -> String { "tf2fragdemohelper_recording".into() }
fn legacy_profile_cfg() -> String { "tf2fragdemohelper_recording_profile.cfg".into() }
fn legacy_offline_cfg() -> String { "tf2fragdemohelper_offline.cfg".into() }

#[derive(Clone, Debug, Deserialize, Serialize)]
struct RecordingProfileSession {
    #[serde(default = "legacy_profile_folder")]
    profile_folder: String,
    #[serde(default = "legacy_profile_cfg")]
    profile_cfg: String,
    #[serde(default = "legacy_offline_cfg")]
    offline_cfg: String,
    session_id: String,
    game_directory: PathBuf,
    backup_directory: PathBuf,
    original_custom_existed: bool,
    original_profile_existed: bool,
    original_profile_cfg_existed: bool,
    isolated_custom: bool,
    #[serde(default)]
    clean_cfg: bool,
    #[serde(default)]
    original_cfg_fingerprint: Option<String>,
    #[serde(default)]
    original_custom_fingerprint: Option<String>,
    #[serde(default)]
    hlae_launcher: Option<(u32, u64)>, // PID and process start time; avoids killing a reused PID
    tf_process_name: String,
    #[serde(default)]
    original_config_existed: bool,
    #[serde(default)]
    original_video_existed: bool,
    #[serde(default)]
    original_offline_cfg_existed: bool,
    #[serde(default)]
    original_cfg_folder_existed: bool,
    #[serde(default)]
    original_cfg_overrides_existed: bool,
    #[serde(default)]
    hitsound_files: Vec<PathBuf>,
    #[serde(default)]
    dx_level_was_applied: bool,
    #[serde(default)]
    original_dx_level_existed: bool,
    #[serde(default)]
    original_dx_level_type: String,
    #[serde(default)]
    original_dx_level_data: String,
    #[serde(default)]
    temporary_paths: Vec<PathBuf>,
}

#[derive(Clone, Debug, Default, Deserialize, Eq, PartialEq, Serialize)]
#[serde(default)]
pub struct RecordingEntry {
    pub recording_key: String,
    pub candidate_id: String,
    pub demo_signature: String,
    pub clip_start_tick: i64,
    pub clip_end_tick: i64,
    pub output_path: PathBuf,
    pub output_fingerprint: String,
    #[serde(alias = "recorded_utc")]
    pub completed_utc: String,
}

#[derive(Clone)]
pub struct RecordingIndex {
    path: PathBuf,
    entries: HashMap<String, RecordingEntry>,
}

pub struct RecordingReconciliation(Vec<RecordingDiscovery>);

struct RecordingDiscovery {
    entry: RecordingEntry,
    expected: Option<RecordingEntry>,
    aliases: Vec<(String, Option<RecordingEntry>)>,
    token: String,
    output: Arc<RecordingOutputStamp>,
    found_by_name: bool,
}

struct RecordingOutputStamp(Vec<(PathBuf, OutputFileStamp)>);

#[derive(PartialEq, Eq)]
struct OutputFileStamp {
    is_directory: bool,
    len: u64,
    modified: SystemTime,
    created: Option<SystemTime>,
}

impl OutputFileStamp {
    fn read(path: &Path) -> io::Result<Self> {
        let metadata = fs::metadata(path)?;
        Ok(Self {
            is_directory: metadata.is_dir(),
            len: metadata.len(),
            modified: metadata.modified()?,
            created: metadata.created().ok(),
        })
    }
}

impl RecordingOutputStamp {
    fn read(path: &Path) -> Result<Arc<Self>> {
        let mut files = Vec::new();
        for entry in WalkDir::new(path).max_depth(3) {
            let path = entry?.into_path();
            let stamp = OutputFileStamp::read(&path)?;
            files.push((path, stamp));
        }
        Ok(Arc::new(Self(files)))
    }

    fn is_current(&self) -> bool {
        self.0
            .iter()
            .all(|(path, stamp)| OutputFileStamp::read(path).is_ok_and(|current| current == *stamp))
    }
}

/// One immutable view for the table, prompt count, and Yes/No batch selection.
/// Recheck indexed artifacts when the action starts: cached UI flags can outlive
/// a video that the user deleted or moved outside the application.
pub struct RecordingSelection {
    pub recorded: Vec<bool>,
    selected: Vec<(Candidate, bool)>,
}

fn unique_recording_candidates<'a>(
    candidates: impl Iterator<Item = (usize, &'a Candidate)> + 'a,
) -> impl Iterator<Item = (usize, &'a Candidate)> + 'a {
    let mut seen = HashMap::<(&str, &str), Vec<&Candidate>>::new();
    candidates.filter(move |(_, candidate)| {
        // IDs can repeat in legacy exports. Compare the full row within each
        // ID and source demo to preserve different perspectives and evidence.
        let matching_ids = seen
            .entry((&candidate.source_demo, &candidate.candidate_id))
            .or_default();
        if matching_ids.contains(candidate) {
            return false;
        }
        matching_ids.push(candidate);
        true
    })
}

impl RecordingSelection {
    pub fn recorded_count(&self) -> usize {
        self.selected.iter().filter(|(_, recorded)| *recorded).count()
    }

    pub fn candidates(&self, skip_recorded: bool) -> Vec<Candidate> {
        self.selected.iter()
            .filter(|(_, recorded)| !skip_recorded || !*recorded)
            .map(|(candidate, _)| candidate.clone())
            .collect()
    }

    pub fn same_selected_recordings(&self, other: &Self) -> bool {
        self.selected == other.selected
    }
}

impl RecordingIndex {
    pub fn empty() -> Self {
        Self {
            path: index_path(),
            entries: HashMap::new(),
        }
    }

    pub fn load() -> Self {
        let path = index_path();
        Self::load_from_path(
            &path,
            MAX_RECORDING_INDEX_BYTES,
            MAX_RECORDING_INDEX_ENTRIES,
        )
    }

    pub(super) fn load_from_path(path: &Path, max_bytes: u64, max_entries: usize) -> Self {
        Self::read_from_path(path, max_bytes, max_entries).0
    }

    fn read_from_path(path: &Path, max_bytes: u64, max_entries: usize) -> (Self, bool) {
        // A retained or corrupted index must never allocate without a bound or
        // delay startup indefinitely. A partial read is unsafe for conditional writes.
        let mut index = Self {
            path: path.to_path_buf(),
            entries: HashMap::new(),
        };
        let file = match File::open(path) {
            Ok(file) => file,
            Err(error) => return (index, error.kind() == io::ErrorKind::NotFound),
        };
        let within_byte_limit = file.metadata().is_ok_and(|metadata| metadata.len() <= max_bytes);
        let mut lines = BufReader::new(file.take(max_bytes.saturating_add(1))).lines();
        for line in lines.by_ref().take(max_entries) {
            let Ok(line) = line else {
                return (index, false);
            };
            if let Ok(entry) = serde_json::from_str::<RecordingEntry>(&line) {
                index.entries.insert(entry.recording_key.clone(), entry);
            }
        }
        (index, within_byte_limit && lines.next().is_none())
    }

    /// Fast UI-facing status lookup.  It deliberately does not walk the output directory:
    /// walking it once for every candidate made large exported batches appear to freeze.
    /// A single background reconciliation pass handles outputs that have not yet been indexed.
    pub fn is_recorded_indexed(&self, candidate: &Candidate) -> bool {
        let keys = recording_keys(candidate);
        let expected_token = keys[0].as_deref().map(recording_key_token);
        keys.iter().flatten().any(|key| {
            self.entries
                .get(key)
                .is_some_and(|entry| indexed_output_matches(entry, expected_token))
        })
    }

    pub fn selection_snapshot(&self, candidates: &[Candidate], selected: &[bool]) -> RecordingSelection {
        let recorded: Vec<_> = candidates.iter().map(|candidate| self.is_recorded_indexed(candidate)).collect();
        let selected = unique_recording_candidates(
            candidates.iter().enumerate()
                .filter(|(index, _)| selected.get(*index).copied().unwrap_or(false)),
        )
        .map(|(index, candidate)| (candidate.clone(), recorded[index]))
        .collect();
        RecordingSelection { recorded, selected }
    }

    /// Existing helper-owned outputs for a candidate. Used only for an
    /// explicitly confirmed re-record, and only deleted after the replacement
    /// has finalized and been indexed successfully.
    fn existing_outputs(&self, candidate: &Candidate) -> Vec<PathBuf> {
        let mut outputs = HashSet::new();
        let keys = recording_keys(candidate);
        let expected_token = keys[0].as_deref().map(recording_key_token);
        for key in keys.iter().flatten() {
            if let Some(entry) = self.entries.get(key) {
                if indexed_output_matches(entry, expected_token) {
                    outputs.insert(entry.output_path.clone());
                }
            }
        }
        outputs.into_iter().collect()
    }

    /// Scan once and stage associations from this snapshot without writing the index.
    pub fn scan_output_root(&self, candidates: &[Candidate], root: &Path) -> RecordingReconciliation {
        if !root.is_dir() {
            return RecordingReconciliation(Vec::new());
        }
        let outputs = final_recording_outputs(root);
        let mut discoveries = HashMap::new();
        let identities: Vec<_> = candidates.iter().map(recording_keys).collect();
        let mut legacy_by_portable = HashMap::<&str, HashSet<&str>>::new();
        let mut portable_by_legacy = HashMap::<&str, HashSet<&str>>::new();
        for [portable, legacy] in &identities {
            if let (Some(portable), Some(legacy)) = (portable.as_deref(), legacy.as_deref()) {
                legacy_by_portable.entry(portable).or_default().insert(legacy);
                portable_by_legacy.entry(legacy).or_default().insert(portable);
            }
        }

        for (candidate, [key, legacy]) in candidates.iter().zip(&identities) {
            let Some(key) = key.as_deref() else {
                continue;
            };
            let token = recording_key_token(key);
            let aliases = legacy.iter().map(|key| (key.clone(), self.entries.get(key).cloned()));
            if discoveries.contains_key(key)
                || std::iter::once(key)
                    .chain(legacy.as_deref())
                    .filter_map(|key| self.entries.get(key))
                    .any(|entry| indexed_output_matches(entry, Some(token)))
            {
                continue;
            }
            let candidate_id = sanitize(&candidate.candidate_id).to_lowercase();
            let old_ticks = format!("t{}-{}", candidate.clip_start_tick, candidate.clip_end_tick);
            if let Some(output) = outputs.iter().find(|path| {
                let name = recording_output_name(path);
                // Explicit content identity outranks the legacy name/tick fallback.
                // Otherwise identical candidate IDs in two demos claim each other's clips.
                recording_token_matches(&name, token).unwrap_or_else(|| {
                    name.contains(&candidate_id) && name.contains(&old_ticks)
                })
            }) {
                if let (Ok(observed), Ok(entry)) = (
                    RecordingOutputStamp::read(output),
                    Self::candidate_entry(candidate, output.clone(), None),
                ) {
                    if entry.recording_key != key {
                        continue;
                    }
                    discoveries.insert(
                        key.to_owned(),
                        RecordingDiscovery {
                            entry,
                            expected: self.entries.get(key).cloned(),
                            aliases: aliases.collect(),
                            token: token.to_owned(),
                            output: observed,
                            found_by_name: true,
                        },
                    );
                }
            }
        }

        let mut missing: Vec<_> = self
            .entries
            .values()
            .filter(|entry| {
                !discoveries.contains_key(&entry.recording_key)
                    && !entry.output_fingerprint.is_empty()
                    && !output_still_exists(&entry.output_path)
            })
            .collect();
        if !missing.is_empty() {
            let mut matching_outputs: HashMap<&str, Vec<(&PathBuf, Arc<RecordingOutputStamp>)>> = missing.iter()
                .map(|entry| (entry.output_fingerprint.as_str(), Vec::new()))
                .collect();
            for output in &outputs {
                let Ok(observed) = RecordingOutputStamp::read(output) else {
                    continue;
                };
                if let Ok(fingerprint) = output_fingerprint(output) {
                    if let Some(matches) = matching_outputs.get_mut(fingerprint.as_str()) {
                        matches.push((output, observed));
                    }
                }
            }
            // When both keys need reconciliation, try their portable association first.
            missing.sort_by_key(|entry| portable_by_legacy.contains_key(entry.recording_key.as_str()));
            for previous in missing {
                let key = previous.recording_key.as_str();
                let (portable, aliases) = if let Some(portable) = portable_by_legacy.get(key) {
                    let mut keys = portable.iter().copied();
                    let (Some(portable_key), None) = (keys.next(), keys.next()) else {
                        continue;
                    };
                    (portable_key, Some(portable))
                } else {
                    (key, legacy_by_portable.get(key))
                };
                let token = recording_key_token(portable);
                let aliases: Vec<_> = aliases.into_iter().flatten()
                    .map(|key| ((*key).to_owned(), self.entries.get(*key).cloned()))
                    .collect();
                if aliases.iter().any(|(key, entry)| {
                    discoveries.contains_key(key)
                        || entry.as_ref().is_some_and(|entry| indexed_output_matches(entry, Some(token)))
                }) {
                    continue;
                }
                let mut eligible = matching_outputs[previous.output_fingerprint.as_str()]
                    .iter()
                    .filter(|(path, _)| {
                        recording_token_matches(&recording_output_name(path), token).unwrap_or(true)
                    });
                if let (Some((path, observed)), None) = (eligible.next(), eligible.next()) {
                    let mut entry = previous.clone();
                    entry.output_path = (*path).clone();
                    discoveries.insert(
                        key.to_owned(),
                        RecordingDiscovery {
                            entry,
                            expected: Some(previous.clone()),
                            aliases,
                            token: token.to_owned(),
                            output: observed.clone(),
                            found_by_name: false,
                        },
                    );
                }
            }
        }
        RecordingReconciliation(discoveries.into_values().collect())
    }

    /// The caller holds the current export/output context through this commit.
    pub fn commit_reconciliation(&mut self, reconciliation: RecordingReconciliation) -> usize {
        if reconciliation.0.is_empty() {
            return 0;
        }
        let _writer = RECORDING_INDEX_WRITER.lock();
        let (mut latest, complete) =
            Self::read_from_path(&self.path, MAX_RECORDING_INDEX_BYTES, MAX_RECORDING_INDEX_ENTRIES);
        if !complete {
            return 0;
        }

        let mut added = 0;
        for discovery in reconciliation.0 {
            let key = &discovery.entry.recording_key;
            let current = latest.entries.get(key);
            let token = Some(discovery.token.as_str());
            if current != discovery.expected.as_ref()
                || current.is_some_and(|entry| indexed_output_matches(entry, token))
                || discovery.aliases.iter().any(|(key, expected)| {
                    let current = latest.entries.get(key);
                    current != expected.as_ref()
                        || current.is_some_and(|entry| indexed_output_matches(entry, token))
                })
                || !discovery.output.is_current()
                || !indexed_output_matches(&discovery.entry, token)
            {
                continue;
            }
            if latest.append_entry(discovery.entry).is_ok() && discovery.found_by_name {
                added += 1;
            }
        }
        *self = latest;
        added
    }

    #[cfg(test)]
    fn reconcile_output_root(&mut self, candidates: &[Candidate], root: &Path) -> usize {
        let reconciliation = self.scan_output_root(candidates, root);
        self.commit_reconciliation(reconciliation)
    }

    #[cfg(test)]
    fn register(&mut self, candidate: &Candidate, output: PathBuf) -> Result<()> {
        self.register_with_fingerprint(candidate, output, None)
    }

    fn register_with_fingerprint(
        &mut self,
        candidate: &Candidate,
        output: PathBuf,
        fingerprint: Option<String>,
    ) -> Result<()> {
        self.store_entry(Self::candidate_entry(candidate, output, fingerprint)?)
    }

    fn candidate_entry(
        candidate: &Candidate,
        output: PathBuf,
        fingerprint: Option<String>,
    ) -> Result<RecordingEntry> {
        let key = recording_key(candidate)?;
        Ok(RecordingEntry {
            recording_key: key,
            candidate_id: candidate.candidate_id.clone(),
            demo_signature: portable_demo_signature(Path::new(&candidate.source_demo))?,
            clip_start_tick: candidate.clip_start_tick,
            clip_end_tick: candidate.clip_end_tick,
            output_fingerprint: fingerprint
                .unwrap_or_else(|| output_fingerprint(&output).unwrap_or_default()),
            output_path: output,
            completed_utc: Utc::now().to_rfc3339(),
        })
    }

    fn register_recovered(
        &mut self,
        clip: &PreparedClip,
        output: PathBuf,
        fingerprint: String,
    ) -> Result<()> {
        if clip.recording_key.trim().is_empty() {
            bail!("the retained clip has no recording key");
        }
        let entry = RecordingEntry {
            recording_key: clip.recording_key.clone(),
            candidate_id: clip.candidate.candidate_id.clone(),
            demo_signature: clip.demo_signature.clone(),
            clip_start_tick: clip.candidate.clip_start_tick,
            clip_end_tick: clip.candidate.clip_end_tick,
            output_path: output,
            output_fingerprint: fingerprint,
            completed_utc: Utc::now().to_rfc3339(),
        };
        self.store_entry(entry)
    }

    fn store_entry(&mut self, entry: RecordingEntry) -> Result<()> {
        let _writer = RECORDING_INDEX_WRITER.lock();
        self.append_entry(entry)
    }

    // Both normal writes and conditional reconciliation commits hold the writer lock.
    fn append_entry(&mut self, entry: RecordingEntry) -> Result<()> {
        let mut line = serde_json::to_vec(&entry)?;
        line.push(b'\n');
        if let Some(parent) = self.path.parent() {
            fs::create_dir_all(parent)?;
        }
        let mut output = OpenOptions::new()
            .create(true)
            .read(true)
            .append(true)
            .open(&self.path)?;
        if output.metadata()?.len() > 0 {
            output.seek(SeekFrom::End(-1))?;
            let mut last = [0];
            output.read_exact(&mut last)?;
            if last[0] != b'\n' {
                line.insert(0, b'\n');
            }
        }
        output.write_all(&line)?;
        self.entries.insert(entry.recording_key.clone(), entry);
        Ok(())
    }
}

pub fn preview_candidate(candidate: &Candidate, settings: &AppSettings) -> Result<i64> {
    if !cfg!(target_os = "windows") {
        bail!("TF2 demo preview is currently available only where the native TF2 client is installed");
    }
    let tf2 = settings.tf2_executable.as_path();
    if !tf2.is_file() {
        bail!("select tf_win64.exe in Settings");
    }
    validate_tf2_executable(tf2)?;
    let source = Path::new(&candidate.source_demo);
    if !source.is_file() {
        bail!("the selected candidate's original demo is missing: {}", source.display());
    }
    let tf_process_name = tf2.file_name().and_then(|name| name.to_str()).unwrap_or("tf_win64.exe").to_owned();
    if windows_process_is_running(&tf_process_name)
        || windows_process_is_running("tf.exe")
        || windows_process_is_running("tf_win64.exe")
    {
        bail!("close TF2 before previewing a candidate so the new demo and VDM seek are not ignored");
    }

    let game = tf2_game_directory(tf2)?;
    let demo_directory = game.join("demos/tf2_demo_toolkit");
    fs::create_dir_all(&demo_directory)?;
    for entry in fs::read_dir(&demo_directory)? {
        let path = entry?.path();
        let is_stale_vdm = path.extension().and_then(|value| value.to_str()).is_some_and(|value| value.eq_ignore_ascii_case("vdm"))
            && path.file_stem().and_then(|value| value.to_str()).is_some_and(|value| value.starts_with("tf2_demo_toolkit_temp_"));
        if is_stale_vdm {
            let _ = fs::remove_file(path);
        }
    }

    let source_stem = sanitize(source.file_stem().and_then(|value| value.to_str()).unwrap_or("candidate_demo"));
    let signature = demo_signature(source)?;
    let signature_prefix = signature.get(..12).unwrap_or(&signature);
    let staged_name = format!("tf2_demo_toolkit_temp_{source_stem}_{signature_prefix}.dem");
    let staged_path = demo_directory.join(&staged_name);
    crate::demo_playback::stage_playback_demo(source, &staged_path)
        .with_context(|| format!("could not stage {} for TF2 preview", source.display()))?;
    let staged_relative = format!("demos/tf2_demo_toolkit/{staged_name}");

    let (target_tick, _) = clip_window(candidate, settings);
    let playback_vdm = staged_path.with_extension("vdm");
    let cfg = game.join("cfg").join("tf2_demo_toolkit_preview.cfg");
    let previous_preview_cfg = fs::read(&cfg).ok();
    // Each launch has a separate preserved log, so a previous preview cannot
    // authorize retry or suppress retry for this attempt.
    let log_prefix = format!("tf2tk_preview_{}", Utc::now().timestamp_millis());
    let prepare_attempt = |attempt: usize| {
        write_preview_attempt(candidate, target_tick, attempt, &playback_vdm, &cfg, &game, &log_prefix)
    };
    let first_log = match prepare_attempt(0) {
        Ok(log) => log,
        Err(error) => {
            let _ = fs::remove_file(&playback_vdm);
            let _ = fs::remove_file(&staged_path);
            match &previous_preview_cfg {
                Some(bytes) => { let _ = fs::write(&cfg, bytes); }
                None => { let _ = fs::remove_file(&cfg); }
            }
            return Err(error);
        }
    };
    let working_directory = game.parent().filter(|path| path.is_dir()).unwrap_or(game.as_path());
    let mut launch = Command::new(tf2);
    launch.current_dir(working_directory)
        .args(["-insecure", "-novid", "-console", "-game"])
        .arg(&game)
        .args(["+sv_lan", "1", "+exec", "tf2_demo_toolkit_preview.cfg", "+playdemo"])
        .arg(&staged_relative);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        launch.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = fs::remove_file(&playback_vdm);
            let _ = fs::remove_file(&staged_path);
            match &previous_preview_cfg {
                Some(bytes) => { let _ = fs::write(&cfg, bytes); }
                None => { let _ = fs::remove_file(&cfg); }
            }
            return Err(error).with_context(|| format!(
                "could not launch TF2 from {} with game directory {}",
                tf2.display(), game.display()
            ));
        }
    };
    let candidate = candidate.clone();
    thread::spawn(move || {
        let mut log = first_log;
        for attempt in 0..PREVIEW_SEEK_STEPS.len() {
            let exit = child.wait();
            thread::sleep(Duration::from_millis(2500));
            // A new TF2 process must never be interrupted or joined by a retry.
            let other_process = windows_process_is_running(&tf_process_name)
                || windows_process_is_running("tf.exe")
                || windows_process_is_running("tf_win64.exe");
            let (started, ready) = preview_log_markers(&log);
            if !preview_should_retry(attempt, exit.as_ref().is_ok_and(|status| !status.success()), started, ready)
                || other_process
            {
                break;
            }
            // Only an abnormal exit while still reaching the requested
            // preview tick authorizes a retry. Ordinary quits do not restart TF2.
            match write_preview_attempt(&candidate, target_tick, attempt + 1, &playback_vdm, &cfg, &game, &log_prefix) {
                Ok(next_log) => log = next_log,
                Err(error) => {
                    eprintln!("TF2 preview retry preparation failed: {error:#}");
                    break;
                }
            }
            match launch.spawn() {
                Ok(next_child) => child = next_child,
                Err(error) => {
                    eprintln!("TF2 preview retry launch failed: {error}");
                    break;
                }
            }
        }
        while windows_process_is_running(&tf_process_name)
            || windows_process_is_running("tf.exe")
            || windows_process_is_running("tf_win64.exe")
        {
            thread::sleep(Duration::from_secs(1));
        }
        let _ = fs::remove_file(playback_vdm);
        let _ = fs::remove_file(staged_path);
        match previous_preview_cfg {
            Some(bytes) => { let _ = fs::write(cfg, bytes); }
            None => { let _ = fs::remove_file(cfg); }
        }
    });
    Ok(target_tick)
}

fn director_display_tag(tag: &str) -> String {
    if tag.trim() == "confirmed_airshot" { return "Airshot".into(); }
    tag.trim().replace(['_', '-'], " ")
}

fn manual_output_directory(root: &Path, candidate: &Candidate) -> PathBuf {
    root.join("Videos")
        .join("Manual HLAE")
        .join(candidate_output_category(candidate))
}

fn build_director_session(
    candidate: &Candidate,
    target_tick: i64,
    end_tick: i64,
    output_directory: &Path,
    campath_file: &Path,
    telemetry_log: &Path,
    command_cfg_directory: &Path,
    settings: &AppSettings,
    control: DirectorControl,
) -> DirectorSession {
    let mut victims_by_tick = BTreeMap::<i64, BTreeSet<String>>::new();
    for kill in &candidate.kills {
        let Some(tick) = kill
            .get("demo_tick")
            .or_else(|| kill.get("tick"))
            .and_then(serde_json::Value::as_i64)
        else {
            continue;
        };
        if let Some(name) = kill
            .get("victim_name")
            .and_then(serde_json::Value::as_str)
            .map(str::trim)
            .filter(|name| !name.is_empty())
        {
            victims_by_tick.entry(tick).or_default().insert(name.into());
        }
    }

    let mut cue_ticks = candidate.point_of_kill_ticks.clone();
    cue_ticks.extend(candidate.tick_tags.iter().map(|group| group.demo_tick));
    cue_ticks.sort_unstable();
    cue_ticks.dedup();
    let cues = cue_ticks
        .into_iter()
        .enumerate()
        .map(|(index, tick)| DirectorCue {
            tick,
            label: format!("FRAG CUE {}", index + 1),
            tags: candidate
                .tick_tags
                .iter()
                .find(|group| group.demo_tick == tick)
                .map(|group| {
                    group
                        .tags
                        .iter()
                        .map(|tag| director_display_tag(tag))
                        .collect()
                })
                .unwrap_or_default(),
            victims: victims_by_tick
                .remove(&tick)
                .map(|names| names.into_iter().collect())
                .unwrap_or_default(),
        })
        .collect();

    let mut shortcuts = settings.mirv_shortcuts.clone();
    shortcuts.normalize();
    let shortcuts = [
        ("advance_time", &shortcuts.advance_time, "Advance 0.25 sec"),
        ("toggle_hud", &shortcuts.toggle_hud, "Toggle HUD"),
        ("show_help", &shortcuts.show_help, "Show controls"),
        ("back_one_second", &shortcuts.back_one_second, "Back 1 sec"),
        ("safe_restart", &shortcuts.safe_restart, "Safe clip restart"),
        ("next_kill_tick", &shortcuts.next_kill_tick, "Next frag (1 sec early)"),
        ("pause_resume", &shortcuts.pause_resume, "Pause / resume"),
        ("enter_camera", &shortcuts.enter_camera, "MIRV camera"),
        ("add_keyframe", &shortcuts.add_keyframe, "Add keyframe"),
        ("play_campath", &shortcuts.play_campath, "Play campath"),
        (
            "draw_campath",
            &shortcuts.draw_campath,
            "Show / hide campath + IDs",
        ),
        ("start_recording", &shortcuts.start_recording, "Start recording"),
        ("stop_recording", &shortcuts.stop_recording, "Stop recording"),
        (
            "print_keyframes",
            &shortcuts.print_keyframes,
            "Refresh keyframe markers",
        ),
        ("save_campath", &shortcuts.save_campath, "Save campath XML"),
        ("load_campath", &shortcuts.load_campath, "Load campath XML"),
        (
            "execute_director_action",
            &shortcuts.execute_director_action,
            "Emergency action fallback",
        ),
        (
            "overlay_panel_toggle",
            &shortcuts.overlay_panel_toggle,
            "Hide / show overlay",
        ),
        (
            "overlay_interaction_toggle",
            &shortcuts.overlay_interaction_toggle,
            "Focus Director / return to TF2",
        ),
    ]
    .into_iter()
    .map(|(id, key, label)| DirectorShortcut {
        id: id.into(),
        key: key.clone(),
        label: label.into(),
    })
    .collect();

    DirectorSession {
        guide_directory: Some(crate::paths::config_root().join("Director Guide")),
        schema_version: DIRECTOR_SESSION_SCHEMA,
        candidate_id: candidate.candidate_id.clone(),
        demo_file: Path::new(&candidate.source_demo)
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or(&candidate.source_demo)
            .to_owned(),
        map_name: candidate.map_name.clone(),
        start_tick: target_tick,
        end_tick,
        cues,
        whole_candidate_tags: candidate
            .sequence_tags
            .iter()
            .map(|tag| director_display_tag(tag))
            .collect(),
        shortcuts,
        campath_file: campath_file.to_owned(),
        output_directory: output_directory.to_owned(),
        telemetry_log: telemetry_log.to_owned(),
        telemetry_marker_prefix: DIRECTOR_TICK_MARKER_PREFIX.into(),
        command_cfg_directory: command_cfg_directory.to_owned(),
        control,
    }
}

fn write_director_session(
    candidate: &Candidate,
    target_tick: i64,
    end_tick: i64,
    output_directory: &Path,
    campath_file: &Path,
    session_path: &Path,
    telemetry_log: &Path,
    command_cfg_directory: &Path,
    settings: &AppSettings,
    control: DirectorControl,
) -> Result<PathBuf> {
    let session = build_director_session(
        candidate,
        target_tick,
        end_tick,
        output_directory,
        campath_file,
        telemetry_log,
        command_cfg_directory,
        settings,
        control,
    );
    session.validate()?;
    fs::write(session_path, serde_json::to_vec_pretty(&session)?)
        .with_context(|| format!("could not write Director session {}", session_path.display()))?;
    Ok(session_path.to_owned())
}

fn launch_director_companion(session_path: &Path) -> Result<Option<std::process::Child>> {
    let current = std::env::current_exe().context("could not locate the helper executable")?;
    let log = File::create(session_path.with_file_name("director_startup.log"))?;
    // Reuse the running executable, including renamed portable installations.
    // A separate process keeps the Director's event loop independent of Toolkit.
    let child = Command::new(&current)
        .arg("--director")
        .arg(session_path)
        .stdout(Stdio::from(log.try_clone()?))
        .stderr(Stdio::from(log))
        .spawn()
        .with_context(|| format!("could not launch Director mode in {}", current.display()))?;
    Ok(Some(child))
}

fn close_director_companion(child: &mut Option<std::process::Child>) {
    let Some(mut director) = child.take() else {
        return;
    };
    if director.try_wait().ok().flatten().is_none() {
        let _ = director.kill();
        let _ = director.wait();
    }
}

pub fn launch_manual_hlae_candidate(
    candidate: &Candidate,
    settings: &AppSettings,
    progress: Option<RecordingProgressSink>,
) -> Result<ManualHlaeLaunch> {
    if !cfg!(target_os = "windows") {
        bail!("manual HLAE camera playback is Windows-only");
    }
    recover_interrupted_profile()?;
    if !settings.tf2_executable.is_file() {
        bail!("select tf_win64.exe in Settings");
    }
    if !settings.hlae_executable.is_file() {
        bail!("select hlae.exe in Settings");
    }
    validate_tf2_executable(&settings.tf2_executable)?;
    validate_named_executable(&settings.hlae_executable, &["hlae.exe"], "HLAE")?;
    if !settings.recording_format.contains("Image") {
        if !settings.ffmpeg_executable.is_file() {
            bail!("select ffmpeg.exe before using the manual recording hotkey with an encoded format");
        }
        validate_named_executable(&settings.ffmpeg_executable, &["ffmpeg.exe"], "FFmpeg")?;
    }
    validate_selected_encoder(settings)?;
    let source = Path::new(&candidate.source_demo);
    if !source.is_file() {
        bail!("the selected candidate's original demo is missing: {}", source.display());
    }

    let game = tf2_game_directory(&settings.tf2_executable)?;
    let hlae_root = settings
        .hlae_executable
        .parent()
        .context("could not find the HLAE directory")?;
    let x64 = settings
        .tf2_executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("tf_win64.exe"));
    let hook = if x64 {
        hlae_root.join("x64/AfxHookSource.dll")
    } else {
        hlae_root.join("AfxHookSource.dll")
    };
    if !hook.is_file() {
        bail!("required HLAE hook is missing: {}", hook.display());
    }
    let tf_process_name = settings
        .tf2_executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tf_win64.exe")
        .to_owned();
    if windows_process_is_running(&tf_process_name)
        || windows_process_is_running("tf.exe")
        || windows_process_is_running("tf_win64.exe")
    {
        bail!("close TF2 before launching the isolated manual HLAE session");
    }

    fs::create_dir_all(&settings.recording_output_directory)?;
    let session = recording_sessions_root().join(format!(
        "tf2_demo_toolkit_manual_{}",
        Utc::now().format("%Y%m%d_%H%M%S_%3f")
    ));
    fs::create_dir_all(&session)?;
    let session_name = session
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tf2_demo_toolkit_manual")
        .to_owned();
    let diagnostic_log = session.join("manual_hlae_diagnostics.log");
    let staged_root = game
        .join("demos/tf2_demo_toolkit_manual")
        .join(&session_name);
    fs::create_dir_all(&staged_root)?;
    // Session diagnostics survive failed launches; only staged game files are temporary.
    let mut staging_guard = TemporaryPathGuard::new(vec![staged_root.clone()]);

    let demo_stem = sanitize(
        source
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("candidate_demo"),
    );
    let candidate_name = sanitize(if candidate.candidate_id.trim().is_empty() {
        "candidate"
    } else {
        &candidate.candidate_id
    });
    let staged_name = format!("{demo_stem}__{candidate_name}.dem");
    let staged_path = staged_root.join(&staged_name);
    let playback_stats = crate::demo_playback::stage_playback_demo(source, &staged_path)
        .with_context(|| format!("could not stage {}", source.display()))?;
    log_recording_diagnostic(&diagnostic_log, format!(
        "Staged independent playback copy; neutralized {} recorded console commands (original demo unchanged)",
        playback_stats.console_commands_neutralized,
    ));
    let (target_tick, end_tick) = clip_window(candidate, settings);
    fs::write(
        staged_path.with_extension("vdm"),
        manual_hlae_vdm_text(candidate, target_tick),
    )?;
    let staged_relative = format!(
        "demos/tf2_demo_toolkit_manual/{session_name}/{staged_name}"
    );

    let output_path = manual_output_directory(&settings.recording_output_directory, candidate);
    fs::create_dir_all(&output_path)?;
    let recording_identifier = format!(
        "{demo_stem}__{candidate_name}__t{target_tick}-{end_tick}__{}",
        Utc::now().format("%Y%m%d_%H%M%S_%3f")
    );
    let recording_working = session.join("manual_capture");
    fs::create_dir_all(&recording_working)?;
    let campath_file = output_path.join(format!("{recording_identifier}__camera_path.xml"));
    let telemetry_log = game.join("tf2_demo_toolkit_recording.log");
    let cfg_root = game.join("cfg");
    let _ = fs::remove_file(&telemetry_log);
    let director_session = write_director_session(
        candidate,
        target_tick,
        end_tick,
        &output_path,
        &campath_file,
        &session.join("director_session.json"),
        &telemetry_log,
        &cfg_root,
        settings,
        DirectorControl::CfgMailbox,
    )?;
    let launch_log = session.join("hlae_launch.log");
    let launch_log_file = File::create(&launch_log)?;
    let mut profile = stage_recording_profile(
        &game,
        &session_name,
        &tf_process_name,
        settings,
        vec![staged_root.clone()],
    )
    .context("could not stage the temporary TF2/HLAE profile")?;

    let cfg_result = (|| -> Result<()> {
        fs::write(
            cfg_root.join("tf2_demo_toolkit_manual.cfg"),
            manual_hotkey_cfg(
                candidate,
                target_tick,
                &staged_relative,
                settings,
            ),
        )?;
        fs::write(
            cfg_root.join("tf2_demo_toolkit_manual_start.cfg"),
            manual_recording_start_cfg(settings, &recording_working),
        )?;
        fs::write(
            cfg_root.join("tf2_demo_toolkit_manual_stop.cfg"),
            manual_recording_stop_cfg(settings),
        )?;
        fs::write(
            cfg_root.join("tf2_demo_toolkit_manual_save.cfg"),
            format!(
                "mirv_campath save \"{}\"\necho TF2FRAG_MANUAL_CAMPATH_SAVED\ntf2frag_manual_sync_keyframes\n",
                campath_file.display().to_string().replace('\\', "/")
            ),
        )?;
        for slot in 0..DIRECTOR_ACTION_SLOTS {
            fs::write(
                cfg_root.join(format!("{DIRECTOR_ACTION_FILE_PREFIX}_{slot:02}.cfg")),
                "// Waiting for a TF2 Demo Director action.\n",
            )?;
        }
        Ok(())
    })();
    if let Err(error) = cfg_result {
        let _ = restore_recording_profile(&profile);
        return Err(error).context("could not install the temporary manual HLAE hotkeys");
    }

    let (width, height) = parse_resolution(&settings.resolution);
    let game_arguments = match manual_hlae_game_arguments(
        settings,
        width,
        height,
        &staged_relative,
    ) {
        Ok(arguments) => arguments,
        Err(error) => {
            let _ = restore_recording_profile(&profile);
            return Err(error).context("invalid custom manual HLAE launch options");
        }
    };
    let diagnostic_arguments = &game_arguments;
    log_recording_diagnostic(
        &diagnostic_log,
        format!(
            "Manual HLAE session prepared; target tick {target_tick}; last requested tick {end_tick}; output {}; TF2-native CFG polling direct control with acknowledged input fallback; command line: {diagnostic_arguments}",
            output_path.display(),
        ),
    );
    let launch_log_stdout = match launch_log_file.try_clone() {
        Ok(file) => file,
        Err(error) => {
            let _ = restore_recording_profile(&profile);
            return Err(error).context("could not prepare the HLAE launch log");
        }
    };
    let mut launch = Command::new(&settings.hlae_executable);
    launch
        .current_dir(hlae_root)
        .args(["-customLoader", "-autoStart", "-noGui", "-programPath"])
        .arg(&settings.tf2_executable)
        .arg("-cmdLine")
        .arg(game_arguments)
        .arg("-hookDllPath")
        .arg(hook)
        .stdout(Stdio::from(launch_log_stdout))
        .stderr(Stdio::from(launch_log_file));
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        launch.creation_flags(CREATE_NO_WINDOW);
    }
    let mut child = match launch.spawn() {
        Ok(child) => child,
        Err(error) => {
            let _ = restore_recording_profile(&profile);
            return Err(error).context("could not launch TF2 through HLAE");
        }
    };
    track_hlae_launcher(&mut profile, &mut child)?;
    let mut director_child = match launch_director_companion(&director_session) {
        Ok(child) => child,
        Err(error) => {
            log_recording_diagnostic(
                &diagnostic_log,
                format!("WARNING: TF2 Demo Director did not open: {error:#}"),
            );
            None
        }
    };

    let monitor_log = diagnostic_log.clone();
    let monitor_output = output_path.clone();
    let monitor_session = session.clone();
    let monitor_progress = progress.clone();
    let monitor_settings = settings.clone();
    let monitor_recording_working = recording_working.clone();
    let monitor_recording_identifier = recording_identifier.clone();
    staging_guard.disarm();
    thread::spawn(move || {
        let mut profile = profile;
        if let Some(sink) = &monitor_progress {
            sink(RecordingProgress::Status(format!(
                "Loading manual HLAE demo toward tick {target_tick}; waiting for TF2"
            )));
        }
        let startup_deadline = Instant::now() + Duration::from_secs(90);
        let mut tf2_seen = false;
        let mut launcher_exit_reported = false;
        while Instant::now() < startup_deadline {
            if windows_process_state(&profile.tf_process_name) == Some(true) {
                tf2_seen = true;
                break;
            }
            if !launcher_exit_reported {
                if let Ok(Some(status)) = child.try_wait() {
                    launcher_exit_reported = true;
                    log_recording_diagnostic(&monitor_log, format!(
                        "HLAE launcher exited ({status}); still waiting for the TF2 process"
                    ));
                }
            }
            thread::sleep(Duration::from_millis(250));
        }
        if tf2_seen {
            let mut absent_confirmations = 0u8;
            let mut director_exit_reported = false;
            while absent_confirmations < TF2_ABSENT_CONFIRMATIONS {
                match windows_process_state(&profile.tf_process_name) {
                    Some(true) | None => absent_confirmations = 0,
                    Some(false) => {
                        absent_confirmations += 1;
                    }
                }
                if !director_exit_reported {
                    if let Some(process) = director_child.as_mut() {
                        if let Ok(Some(status)) = process.try_wait() {
                            director_exit_reported = true;
                            log_recording_diagnostic(&monitor_log, format!(
                                "Director exited while monitoring TF2: {status}; see director_startup.log"
                            ));
                        }
                    }
                }
                thread::sleep(Duration::from_millis(500));
            }
        } else {
            log_recording_diagnostic(
                &monitor_log,
                "WARNING: TF2 was not observed after the HLAE launch",
            );
        }
        close_director_companion(&mut director_child);
        wait_for_hlae_shutdown(&mut child, &monitor_log);
        // Snapshot TF2's own log before a later launch replaces it.
        if let Err(error) = fs::copy(&telemetry_log, monitor_session.join("tf2_demo_toolkit_recording.log")) {
            log_recording_diagnostic(&monitor_log, format!("Could not snapshot TF2 console log: {error}"));
        }
        let demo_ready = fs::read_to_string(&telemetry_log).unwrap_or_default()
            .contains("TF2FRAG_MANUAL_PAUSED_AT_START");
        log_recording_diagnostic(&monitor_log, if demo_ready {
            "TF2 session ended after reaching the requested demo position"
        } else {
            "TF2 exited or failed to start before the demo-ready marker; overlay was waiting for demo load. This may be a game crash or an early close."
        });
        let finalization_error = finalize_manual_outputs(
            &monitor_recording_working,
            &monitor_output,
            &monitor_recording_identifier,
            &monitor_settings,
            &monitor_log,
        )
        .err();
        if let Some(error) = &finalization_error {
            log_recording_diagnostic(
                &monitor_log,
                format!("ERROR: manual output finalization failed: {error:#}"),
            );
            profile
                .temporary_paths
                .retain(|path| path != &monitor_session);
        }
        log_recording_diagnostic(&monitor_log, "TF2 closed; restoring the original TF2 profile");
        let restoration_error = restore_recording_profile(&profile).err();
        let problem = restoration_error.as_ref().map(|e| format!("TF2 settings restoration needs attention: {e}"))
            .or_else(|| finalization_error.as_ref().map(|e| format!("Capture finalization failed: {e}")))
            .or_else(|| (!demo_ready).then(|| "TF2 closed before the demo finished loading; Director never received the ready marker".into()));
        if let Some(error) = restoration_error {
            log_recording_diagnostic(&monitor_log, format!("ERROR: restore failed: {error}"));
            let _ = fs::write(
                profile.backup_directory.join("RESTORE_REQUIRED.txt"),
                error.to_string(),
            );
        }
        if finalization_error.is_none() {
            let _ = fs::remove_dir_all(&monitor_recording_working);
        }
        if let Some(sink) = &monitor_progress {
            sink(RecordingProgress::ManualFinished {
                output_path: monitor_output,
                session: Some(monitor_session),
                problem,
            });
        }
    });

    Ok(ManualHlaeLaunch {
        target_tick,
        output_path,
        session,
        director_session,
    })
}

pub fn prepare_hlae_batch(candidates: &[Candidate], settings: &AppSettings) -> Result<PathBuf> {
    if !cfg!(target_os = "windows") {
        bail!("HLAE recording is Windows-only; parsing, analysis, filtering, and export viewing remain cross-platform");
    }
    if candidates.is_empty() {
        bail!("select one or more candidates");
    }
    if !settings.hlae_executable.is_file() {
        bail!("select hlae.exe in Settings");
    }
    if !settings.tf2_executable.is_file() {
        bail!("select tf_win64.exe in Settings");
    }
    validate_named_executable(&settings.hlae_executable, &["hlae.exe"], "HLAE")?;
    validate_tf2_executable(&settings.tf2_executable)?;
    if !settings.recording_format.contains("Image") && !settings.ffmpeg_executable.is_file() {
        bail!("select ffmpeg.exe before encoded video recording");
    }
    if !settings.recording_format.contains("Image") {
        validate_named_executable(&settings.ffmpeg_executable, &["ffmpeg.exe"], "FFmpeg")?;
    }
    validate_selected_encoder(settings)?;
    let estimate = estimate_recording_space(candidates, settings)?;
    estimate.ensure_space(&settings.recording_output_directory)?;
    fs::create_dir_all(&settings.recording_output_directory)?;
    let sessions_root = recording_sessions_root();
    let output_disk = disk_space_for(&settings.recording_output_directory)?;
    let session_disk = disk_space_for(&sessions_root)?;
    if output_disk.mount_point != session_disk.mount_point {
        let session_working_bytes = estimate
            .peak_working_bytes
            .saturating_sub(estimate.final_output_bytes);
        let session_headroom = (session_working_bytes / 5).max(1024 * 1024 * 1024);
        require_disk_space(
            &sessions_root,
            session_working_bytes.saturating_add(session_headroom),
            "HLAE recording session data",
        )?;
    }
    fs::create_dir_all(&sessions_root)?;
    let session = sessions_root.join(format!(
        "tf2_demo_toolkit_batch_{}",
        Utc::now().format("%Y%m%d_%H%M%S_%3f")
    ));
    if settings.recording_format.contains("Image") {
        fs::create_dir(&session)?;
    } else {
        fs::create_dir_all(&session)?;
    }
    fs::write(session.join("offline_safety.cfg"), offline_cfg().as_bytes())?;
    fs::write(
        session.join("tf2_demo_toolkit_recording_profile.cfg"),
        recording_profile_cfg(settings),
    )?;
    Ok(session)
}

pub fn launch_hlae_batch(
    candidates: &[Candidate],
    settings: &AppSettings,
    replace_existing: bool,
    progress: Option<RecordingProgressSink>,
) -> Result<PathBuf> {
    let custom = batch_option_prefix(&settings.batch_launch_options)?;
    recover_interrupted_profile()?;
    let session = prepare_hlae_batch(candidates, settings)?;
    let diagnostic_log = session.join("hlae_recording_diagnostics.log");
    log_recording_diagnostic(&diagnostic_log, "Recording session created");
    if let Ok(estimate) = estimate_recording_space(candidates, settings) {
        let _ = fs::write(
            session.join("RECORDING_PRE_FLIGHT_ESTIMATE.txt"),
            format!("{}\n", estimate.summary()),
        );
        log_recording_diagnostic(&diagnostic_log, estimate.summary().replace('\n', " | "));
    }
    let game = tf2_game_directory(&settings.tf2_executable)?;
    let hlae_root = settings
        .hlae_executable
        .parent()
        .context("could not find the HLAE directory")?;
    let x64 = settings
        .tf2_executable
        .file_name()
        .and_then(|name| name.to_str())
        .is_some_and(|name| name.eq_ignore_ascii_case("tf_win64.exe"));
    let hook = if x64 {
        hlae_root.join("x64/AfxHookSource.dll")
    } else {
        hlae_root.join("AfxHookSource.dll")
    };
    if !hook.is_file() {
        log_recording_diagnostic(
            &diagnostic_log,
            format!("ERROR: required HLAE hook is missing: {}", hook.display()),
        );
        bail!("required HLAE hook is missing: {}", hook.display());
    }

    let tf_process_name = settings
        .tf2_executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("tf_win64.exe");
    if windows_process_is_running(tf_process_name) {
        log_recording_diagnostic(
            &diagnostic_log,
            "ERROR: TF2 was already running; recording was not started",
        );
        bail!("close TF2 before starting an isolated recording session");
    }

    let session_name = session
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("rust_session");
    let image_log = settings.recording_format.contains("Image")
        .then(|| image_sequence::log_name(&session))
        .transpose()?;
    let recording_log = game.join(image_log.as_deref().unwrap_or("tf2_demo_toolkit_recording.log"));
    if image_log.is_some() {
        anyhow::ensure!(!recording_log.exists(), "image recording log already exists");
    }
    let staged_root = game
        .join("demos/tf2_demo_toolkit_batch")
        .join(session_name);
    // Generate outside the player's cfg so the original snapshot contains
    // only their files, including when tf/cfg did not exist before recording.
    let cfg_root = session.join("batch_cfg");
    fs::create_dir_all(&staged_root)?;
    fs::create_dir_all(&cfg_root)?;
    let mut staging_guard = TemporaryPathGuard::new(vec![staged_root.clone(), cfg_root.clone()]);

    let mut by_demo: BTreeMap<PathBuf, Vec<(usize, Candidate)>> = BTreeMap::new();
    for (order, candidate) in candidates.iter().cloned().enumerate() {
        let source = PathBuf::from(&candidate.source_demo);
        if source.is_file() {
            by_demo
                .entry(source)
                .or_default()
                .push((order + 1, candidate));
        }
    }
    if by_demo.is_empty() {
        log_recording_diagnostic(
            &diagnostic_log,
            "ERROR: no selected candidates referenced an existing demo",
        );
        bail!("none of the selected candidates reference an existing demo");
    }

    let unique_demo_count = by_demo.len();
    let mut groups = Vec::new();
    for (source, mut clips) in by_demo {
        clips.sort_by_key(|(_, candidate)| clip_window(candidate, settings).0);
        for pass in split_recording_passes(&clips, settings) {
            groups.push((source.clone(), pass));
        }
    }
    let prepared_clips = prepare_recording_clips(
        candidates,
        session_name,
        &session,
        settings,
        replace_existing,
    )
    .context("could not prepare the recording working paths")?;
    let prepared_by_order = prepared_clips
        .iter()
        .map(|clip| (clip.order, clip))
        .collect::<HashMap<_, _>>();
    write_recording_manifest(&session, &prepared_clips, settings, &game, "Pending", None)?;
    let mut staged_relatives = Vec::new();
    for (demo_index, (source, clips)) in groups.iter().enumerate() {
        let stem = sanitize(
            source
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("demo"),
        );
        let staged_name = format!("{:03}_{stem}.dem", demo_index + 1);
        let staged = staged_root.join(&staged_name);
        let playback_stats = crate::demo_playback::stage_playback_demo(source, &staged)
            .with_context(|| format!("could not stage {}", source.display()))?;
        log_recording_diagnostic(&diagnostic_log, format!(
            "Staged independent playback copy of {}; neutralized {} recorded console commands (original demo unchanged)",
            source.display(), playback_stats.console_commands_neutralized,
        ));
        let relative = format!("demos/tf2_demo_toolkit_batch/{session_name}/{staged_name}");
        staged_relatives.push(relative);
        let first_window = clips
            .first()
            .map(|(_, candidate)| clip_window(candidate, settings));
        let last_window = clips
            .last()
            .map(|(_, candidate)| clip_window(candidate, settings));
        log_recording_diagnostic(
            &diagnostic_log,
            format!(
                "Playback pass {}/{}: {} candidate(s) from {} (first window {:?}, last window {:?})",
                demo_index + 1,
                groups.len(),
                clips.len(),
                source.display(),
                first_window,
                last_window
            ),
        );

        for (order, candidate) in clips {
            let base = format!(
                "{:03}_{}_t{}-{}",
                order,
                sanitize(&candidate.candidate_id),
                candidate.clip_start_tick,
                candidate.clip_end_tick
            );
            let prepared = prepared_by_order
                .get(order)
                .context("recording clip preparation did not match the demo queue")?;
            let start_cfg = recording_start_cfg(prepared, settings);
            fs::write(cfg_root.join(format!("{base}_start.cfg")), start_cfg)?;
            fs::write(
                cfg_root.join(format!("{base}_stop.cfg")),
                recording_stop_cfg(settings, prepared),
            )?;
        }
    }

    for (demo_index, (_, clips)) in groups.iter().enumerate() {
        let staged = staged_root.join(
            Path::new(&staged_relatives[demo_index])
                .file_name()
                .unwrap(),
        );
        let next = staged_relatives.get(demo_index + 1).cloned();
        let vdm = vdm_text(clips, session_name, next.as_deref(), settings)
            .context("could not build the recording VDM")?;
        fs::write(staged.with_extension("vdm"), vdm)
            .context("could not write the recording VDM")?;
    }

    let (width, height) = parse_resolution(&settings.resolution);
    let dx_argument = if settings
        .dx_level
        .trim()
        .to_ascii_lowercase()
        .starts_with("default")
    {
        String::new()
    } else {
        format!(
            "-dxlevel {} ",
            settings.dx_level.split_whitespace().next().unwrap_or("98")
        )
    };
    let log_argument = image_log.as_ref().map_or_else(String::new, |log| format!("+con_logfile {log} "));
    let game_arguments = format!(
        "-steam -insecure +sv_lan 1 -novid -window -noborder -console -no_texture_stream -afxGame tf {custom}-w {width} -h {height} {dx_argument}+tf_delete_temp_files 0 +exec tf2_demo_toolkit_offline.cfg +exec tf2_demo_toolkit_recording_profile.cfg {log_argument}+playdemo {}",
        staged_relatives[0]
    );
    let encoding_log = match effective_mp4_encoding(settings)? {
        Some(encoding) => {
            let hlae_command = hlae_custom_mp4_preset_command(&encoding)
                .unwrap_or_else(|| "mirv_streams record screen settings afxFfmpeg".into());
            format!(
                "{}\n[Recording] HLAE FFmpeg command: {hlae_command}",
                encoding.diagnostic()
            )
        }
        None if settings.recording_format == "MOV - DNxHR" => {
            let encoding =
                effective_dnxhr_encoding(settings)?.context("DNxHR settings are missing")?;
            let hlae_command = hlae_custom_dnxhr_preset_command(&encoding);
            format!(
                "{}\n[Recording] HLAE FFmpeg command: {hlae_command}",
                encoding.diagnostic()
            )
        }
        None if settings.recording_format.contains("AVI") => {
            let encoding = effective_avi_encoding(settings)?.context("AVI settings are missing")?;
            let hlae_command = hlae_custom_avi_preset_command(&encoding)
                .unwrap_or_else(|| "mirv_streams record screen settings afxFfmpegRaw".into());
            format!(
                "{}\n[Recording] HLAE FFmpeg command: {hlae_command}",
                encoding.diagnostic()
            )
        }
        None if settings.recording_format.contains("Lossless") => {
            "[Recording] Encoder: existing lossless HLAE preset afxFfmpegLosslessBest".into()
        }
        None => "[Recording] Encoder: native TF2 image sequence".into(),
    };
    log_recording_diagnostic(&diagnostic_log, format!(
        "Prepared offline launch\nTF2 executable: {}\nHLAE executable: {}\nGame directory: {}\nHook DLL: {}\nHLAE options: -customLoader -autoStart -noGui -programPath <TF2> -cmdLine <shown below> -hookDllPath <hook DLL>\nCandidates: {}\nUnique demos: {}\nPlayback passes: {}\nFormat: {} at {} FPS\n{}\nInitial staged demo: {}\nTF2 command line: {}",
        settings.tf2_executable.display(), settings.hlae_executable.display(), game.display(), hook.display(), candidates.len(), unique_demo_count, groups.len(), settings.recording_format, settings.capture_fps, encoding_log, staged_relatives[0], game_arguments
    ));
    let mut profile = stage_recording_profile(
        game.as_path(),
        session_name,
        tf_process_name,
        settings,
        vec![staged_root.clone()],
    )
    .context("could not stage the temporary TF2 recording profile")?;
    if let Err(error) = copy_directory(&cfg_root, &game.join("cfg/tf2_demo_toolkit_batch").join(session_name)) {
        let restoration = restore_recording_profile(&profile);
        return Err(error).context(format!("could not install batch commands; profile restoration: {restoration:?}"));
    }
    log_recording_diagnostic(
        &diagnostic_log,
        format!(
            "Recording profile staged; original TF2 files are backed up in {}",
            profile.backup_directory.display()
        ),
    );
    if image_log.is_none() {
        let _ = fs::remove_file(&recording_log);
    }
    let launch_log = session.join("hlae_launch.log");
    let launch_log_file = File::create(&launch_log)?;
    let mut launch = Command::new(&settings.hlae_executable);
    launch
        .current_dir(hlae_root)
        .args(["-customLoader", "-autoStart", "-noGui", "-programPath"])
        .arg(&settings.tf2_executable)
        .arg("-cmdLine")
        .arg(game_arguments)
        .arg("-hookDllPath")
        .arg(hook)
        .stdout(Stdio::from(launch_log_file.try_clone()?))
        .stderr(Stdio::from(launch_log_file));
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        launch.creation_flags(CREATE_NO_WINDOW);
    }
    let stop_guard = match cooperative_stop::register(
        &session, game.join("cfg/tf2_demo_toolkit_batch").join(session_name),
        prepared_clips.iter().map(|clip| format!("{}_start.cfg", clip.config_base)).collect(),
    ) {
        Ok(active) => active,
        Err(error) => {
            let restore = restore_recording_profile(&profile);
            return Err(error).context(format!("could not register batch stop control. Restore: {restore:?}"));
        }
    };
    let launch_result = launch.spawn();
    let mut child = match launch_result {
        Ok(child) => {
            log_recording_diagnostic(
                &diagnostic_log,
                format!(
                    "HLAE process started with PID {}. Console output is in {}",
                    child.id(),
                    launch_log.display()
                ),
            );
            if let Some(sink) = &progress {
                sink(RecordingProgress::Status(format!(
                    "HLAE started; recording {} selected clip(s)",
                    prepared_clips.len()
                )));
            }
            child
        }
        Err(error) => {
            log_recording_diagnostic(
                &diagnostic_log,
                format!("ERROR: HLAE process could not start: {error}"),
            );
            let _ = restore_recording_profile(&profile);
            return Err(error.into());
        }
    };
    track_hlae_launcher(&mut profile, &mut child)?;
    let finalizer_settings = settings.clone();
    let finalizer_session = session.clone();
    let finalizer_game = game.clone();
    staging_guard.disarm();
    thread::spawn(move || {
        if let Some(sink) = &progress {
            sink(RecordingProgress::Status(
                "Recording active — waiting for TF2 batch completion".into(),
            ));
        }
        let (completed, failed) = finalize_recording_session(
            &mut child,
            &profile.tf_process_name,
            &recording_log,
            &finalizer_game,
            &finalizer_session,
            &prepared_clips,
            &finalizer_settings,
            progress.as_ref(),
            &diagnostic_log,
        );
        drop(stop_guard);
        if let Some(sink) = &progress {
            sink(RecordingProgress::Status("Archiving recording logs".into()));
        }
        if recording_log.is_file() {
            match fs::copy(&recording_log, finalizer_session.join("tf2_console.log")) {
                Ok(_) => {
                    let _ = fs::remove_file(&recording_log);
                }
                Err(error) => log_recording_diagnostic(
                    &diagnostic_log,
                    format!("WARNING: could not archive TF2 console log: {error}"),
                ),
            }
        }
        if let Some(sink) = &progress {
            sink(RecordingProgress::Status("Restoring TF2 files".into()));
        }
        let restore_result = if cooperative_stop::requested(&finalizer_session)
            && !matches!(child.try_wait(), Ok(Some(_)))
        {
            *CONFIG_PHASE.lock() = ConfigPhase::Attention;
            Err(anyhow::anyhow!("HLAE shutdown unconfirmed after stop. Close HLAE and use profile recovery"))
        } else {
            restore_recording_profile(&profile)
        };
        let restore_succeeded = if let Err(error) = restore_result {
            log_recording_diagnostic(&diagnostic_log, format!("ERROR: restore failed: {error}"));
            let _ = fs::write(
                profile.backup_directory.join("RESTORE_REQUIRED.txt"),
                error.to_string(),
            );
            false
        } else {
            log_recording_diagnostic(
                &diagnostic_log,
                "Restore verification passed; original TF2 files were restored",
            );
            true
        };
        let session_for_logs = if completed == prepared_clips.len()
            && failed == 0
            && restore_succeeded
        {
            match remove_completed_recording_session(&finalizer_session) {
                Ok(()) => None,
                Err(error) => {
                    log_recording_diagnostic(
                        &diagnostic_log,
                        format!("WARNING: completed session data could not be removed: {error}"),
                    );
                    Some(finalizer_session.clone())
                }
            }
        } else {
            Some(finalizer_session.clone())
        };
        if let Some(sink) = &progress {
            sink(RecordingProgress::Finished {
                completed,
                failed,
                session: session_for_logs,
            });
        }
    });
    Ok(session)
}

pub fn recover_interrupted_profile() -> Result<bool> {
    restore_retained_profile(&active_profile_path(), false)
}

pub(crate) fn ensure_profile_inactive(pointer: &Path) -> Result<()> {
    if pointer.is_file() {
        let profile: RecordingProfileSession = serde_json::from_slice(&fs::read(pointer)?)
            .context("the previous recording recovery file is invalid")?;
        if windows_process_state(&profile.tf_process_name) != Some(false) {
            bail!("Close the previous TF2 recording session before migrating Toolkit's data folders");
        }
    }
    Ok(())
}

/// Match the previous application's FormClosing behavior: if the helper is
/// closed during recording, stop the TF2 instance launched for that session
/// and restore the original custom files and configuration before exiting.
pub fn shutdown_active_recording() -> Result<bool> {
    restore_retained_profile(&active_profile_path(), true)
}

fn restore_retained_profile(pointer: &Path, closing_toolkit: bool) -> Result<bool> {
    let bytes = match fs::read(pointer) {
        Ok(bytes) => bytes,
        // The TF2-exit monitor may already have finished restoring.
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(error) => return Err(error.into()),
    };
    let profile: RecordingProfileSession = serde_json::from_slice(&bytes)
        .context("the recording recovery file is invalid")?;
    if !closing_toolkit && windows_process_is_running(&profile.tf_process_name) {
        bail!("a TF2 recording session is still active; close TF2 before reopening the helper");
    }
    // A close during loading must also stop the launcher, otherwise it could
    // start TF2 after we have put the player's original profile back.
    stop_hlae_launcher(&profile)?;
    if closing_toolkit && windows_process_is_running(&profile.tf_process_name) {
        stop_windows_process(&profile.tf_process_name)?;
        for _ in 0..20 {
            if !windows_process_is_running(&profile.tf_process_name) {
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
        if windows_process_is_running(&profile.tf_process_name) {
            bail!(
                "TF2 did not close; original recording files remain safely backed up in {}",
                profile.backup_directory.display()
            );
        }
    }
    if let Err(error) = restore_recording_profile_with_status(&profile, pointer) {
        let _ = fs::write(
            profile.backup_directory.join("RESTORE_REQUIRED.txt"),
            error.to_string(),
        );
        return Err(error);
    }
    Ok(true)
}

fn stage_recording_profile(
    game: &Path,
    session_id: &str,
    tf_process_name: &str,
    settings: &AppSettings,
    temporary_paths: Vec<PathBuf>,
) -> Result<RecordingProfileSession> {
    *CONFIG_PHASE.lock() = ConfigPhase::Applying;
    let result = stage_recording_profile_at(game, session_id, tf_process_name, settings, temporary_paths, &active_profile_path());
    *CONFIG_PHASE.lock() = if result.is_ok() { ConfigPhase::Recording }
        else if active_profile_path().exists() { ConfigPhase::Attention }
        else { ConfigPhase::Original };
    result
}

fn stage_recording_profile_at(
    game: &Path,
    session_id: &str,
    tf_process_name: &str,
    settings: &AppSettings,
    temporary_paths: Vec<PathBuf>,
    pointer: &Path,
) -> Result<RecordingProfileSession> {
    // Keep an old console log available under the current product name.
    let legacy_log = game.join("tf2fragdemohelper_recording.log");
    if legacy_log.is_file() {
        let destination = game.join(format!("tf2_demo_toolkit_recording_legacy_{}.log", Utc::now().timestamp_millis()));
        fs::rename(legacy_log, destination)?;
    }
    let custom = game.join("custom");
    let cfg_folder = game.join("cfg");
    let cfg = game.join("cfg").join(PROFILE_CFG);
    let backup = game.join("tf2_demo_toolkit_backups").join(session_id);
    let cfg_folder_backup = backup.join("cfg_original");
    let custom_backup = backup.join("custom_original");
    let profile = custom.join(PROFILE_FOLDER);
    let cfg_backup = backup.join(PROFILE_CFG);
    let config = game.join("cfg").join("config.cfg");
    let config_backup = backup.join("config.cfg");
    let video = game.join("cfg").join("video.txt");
    let video_backup = backup.join("video.txt");
    let offline_config_path = game.join("cfg").join("tf2_demo_toolkit_offline.cfg");
    let offline_cfg_backup = backup.join("tf2_demo_toolkit_offline.cfg");
    fs::create_dir_all(&backup)?;
    let hitsound_files = backup_hitsound_files(&custom, &backup.join("hitsounds_original"))?;
    let (
        dx_level_was_applied,
        original_dx_level_existed,
        original_dx_level_type,
        original_dx_level_data,
    ) = capture_dx_level(&settings.dx_level)?;
    let session = RecordingProfileSession {
        profile_folder: PROFILE_FOLDER.into(),
        profile_cfg: PROFILE_CFG.into(),
        offline_cfg: "tf2_demo_toolkit_offline.cfg".into(),
        session_id: session_id.to_owned(),
        game_directory: game.to_path_buf(),
        backup_directory: backup,
        original_custom_existed: custom.is_dir(),
        original_profile_existed: profile.is_dir(),
        original_profile_cfg_existed: cfg.is_file(),
        // Reuse whole-folder recovery while leaving user configuration providers
        // outside TF2's search paths for both manual and automatic recording.
        isolated_custom: true,
        clean_cfg: true,
        original_cfg_fingerprint: Some(profile_tree_fingerprint(&cfg_folder, &temporary_paths)?),
        original_custom_fingerprint: Some(profile_tree_fingerprint(&custom, &temporary_paths)?),
        hlae_launcher: None,
        tf_process_name: tf_process_name.to_owned(),
        original_config_existed: config.is_file(),
        original_video_existed: video.is_file(),
        original_offline_cfg_existed: offline_config_path.is_file(),
        original_cfg_folder_existed: cfg_folder.is_dir(),
        original_cfg_overrides_existed: cfg_folder.join("overrides").is_dir(),
        hitsound_files,
        dx_level_was_applied,
        original_dx_level_existed,
        original_dx_level_type,
        original_dx_level_data,
        temporary_paths,
    };
    write_active_profile(&session, pointer)?;

    let result = (|| -> Result<()> {
        // Back up the whole folder, but do not execute the player's autoexec,
        // class scripts, or mastercomfig overrides in the recording session.
        if session.original_cfg_folder_existed {
            fs::rename(&cfg_folder, &cfg_folder_backup)
                .context("could not back up TF2's cfg folder")?;
            fs::create_dir_all(&cfg_folder)?;
        } else {
            fs::create_dir_all(&cfg_folder)?;
        }
        // Keep the older individual-file backup route only for a legacy TF2
        // install without a cfg directory. It also lets interrupted sessions
        // created by an older build recover normally.
        if !session.original_cfg_folder_existed {
            if session.original_profile_cfg_existed {
                fs::rename(&cfg, &cfg_backup)?;
            }
            if session.original_config_existed {
                fs::copy(&config, &config_backup)?;
            }
            if session.original_video_existed {
                fs::copy(&video, &video_backup)?;
            }
            if session.original_offline_cfg_existed {
                fs::copy(&offline_config_path, &offline_cfg_backup)?;
            }
        }
        if session.original_custom_existed {
            fs::rename(&custom, &custom_backup)
                .context("could not back up TF2's custom folder")?;
        }
        fs::create_dir_all(&custom)?;
        copy_recording_cosmetics(&custom_backup, &custom)?;
        install_recording_resources(&custom, settings)?;
        install_recording_message_suppression(&custom)?;
        fs::write(&cfg, recording_profile_cfg(settings))?;
        fs::write(&offline_config_path, offline_cfg())?;
        // The player's config.cfg stays in the backup. Supply ordinary camera
        // navigation/menu binds; manual MIRV's configured shortcuts load later.
        fs::write(&config, "bind w +forward\nbind s +back\nbind a +moveleft\nbind d +moveright\nbind SPACE +jump\nbind CTRL +duck\nbind SHIFT +speed\nbind ESCAPE cancelselect\nbind ` toggleconsole\n")?;
        // Snapshot only the isolated profiles, never include them in the original hashes.
        for (folder, path) in [("cfg", &cfg_folder), ("custom", &custom)] {
            fs::write(session.backup_directory.join(format!("{folder}.staged.sha256")), profile_tree_fingerprint(path, &[])?)?;
        }
        Ok(())
    })();
    if let Err(error) = result {
        if let Err(restore_error) = restore_recording_profile_at(&session, pointer) {
            return Err(error).context(format!("profile staging failed and rollback needs attention: {restore_error:#}"));
        }
        return Err(error);
    }
    Ok(session)
}

fn restore_recording_profile(session: &RecordingProfileSession) -> Result<()> {
    restore_recording_profile_with_status(session, &active_profile_path())
}

fn restore_recording_profile_with_status(session: &RecordingProfileSession, pointer: &Path) -> Result<()> {
    let result = restore_recording_profile_at(session, pointer);
    if result.is_err() && pointer == active_profile_path() {
        *CONFIG_PHASE.lock() = ConfigPhase::Attention;
    }
    result
}

fn restore_recording_profile_at(session: &RecordingProfileSession, pointer: &Path) -> Result<()> {
    let _restore_guard = restore_lock().lock();
    if !pointer.is_file() {
        return Ok(());
    }
    let active: RecordingProfileSession = serde_json::from_slice(&fs::read(pointer)?)?;
    if active.session_id != session.session_id || active.backup_directory != session.backup_directory {
        // A completed session's monitor must never restore over a newer one.
        return Ok(());
    }
    if pointer == active_profile_path() { *CONFIG_PHASE.lock() = ConfigPhase::Restoring; }
    if windows_process_state(&session.tf_process_name) != Some(false) {
        bail!("TF2 may still be running; its temporary profile and backups were retained for recovery");
    }
    verify_profile_restore_sources(session)?;
    let custom = session.game_directory.join("custom");
    let cfg_folder = session.game_directory.join("cfg");
    let cfg_folder_backup = session.backup_directory.join("cfg_original");
    let cfg = session.game_directory.join("cfg").join(&session.profile_cfg);
    let custom_backup = session.backup_directory.join("custom_original");
    let profile = custom.join(&session.profile_folder);
    let profile_backup = session.backup_directory.join("custom_profile_original");
    let cfg_backup = session.backup_directory.join(&session.profile_cfg);
    let config = session.game_directory.join("cfg").join("config.cfg");
    let config_backup = session.backup_directory.join("config.cfg");
    let video = session.game_directory.join("cfg").join("video.txt");
    let video_backup = session.backup_directory.join("video.txt");
    let offline_cfg = session
        .game_directory
        .join("cfg")
        .join(&session.offline_cfg);
    let offline_cfg_backup = session
        .backup_directory
        .join(&session.offline_cfg);
    let cfg_snapshot_exists = cfg_folder_backup.is_dir();
    let config_existed = session.original_config_existed || config_backup.is_file();
    let video_existed = session.original_video_existed || video_backup.is_file();
    let offline_cfg_existed = session.original_offline_cfg_existed || offline_cfg_backup.is_file();

    if session.isolated_custom {
        preserve_changed_profile_tree(&custom, &custom_backup, session.original_custom_existed)?;
        restore_original_directory(&custom, &custom_backup, session.original_custom_existed)?;
    } else {
        if profile_backup.exists() || !session.original_profile_existed {
            if profile.exists() {
                fs::remove_dir_all(&profile)?;
            }
            if session.original_profile_existed {
                fs::rename(&profile_backup, &profile)?;
            }
        }
        if !session.original_custom_existed
            && custom.is_dir()
            && fs::read_dir(&custom)?.next().is_none()
        {
            fs::remove_dir(&custom)?;
        }
    }
    if !session.isolated_custom {
        restore_hitsound_files(session)?;
    }
    if cfg_snapshot_exists || session.original_cfg_folder_existed || session.clean_cfg {
        preserve_changed_profile_tree(&cfg_folder, &cfg_folder_backup, session.original_cfg_folder_existed)?;
        restore_original_directory(&cfg_folder, &cfg_folder_backup, session.original_cfg_folder_existed)?;
    } else {
        // Legacy fallback for a session started by an earlier build, which
        // backed up the individual files rather than the whole cfg folder.
        if cfg_backup.exists() || !session.original_profile_cfg_existed {
            if cfg.exists() {
                fs::remove_file(&cfg)?;
            }
            if session.original_profile_cfg_existed {
                fs::rename(&cfg_backup, &cfg)?;
            }
        }
        if config_existed && config_backup.is_file() {
            fs::copy(&config_backup, &config)?;
        } else if !config_existed && config.exists() {
            fs::remove_file(&config)?;
        }
        if video_existed && video_backup.is_file() {
            fs::copy(&video_backup, &video)?;
        } else if !video_existed && video.exists() {
            fs::remove_file(&video)?;
        }
        if offline_cfg.exists() {
            fs::remove_file(&offline_cfg)?;
        }
        if offline_cfg_existed && offline_cfg_backup.is_file() {
            fs::copy(&offline_cfg_backup, &offline_cfg)?;
        }
    }
    restore_dx_level(session)?;
    verify_restored_profile(session)?;
    cleanup_temporary_paths(session);
    if pointer.exists() {
        fs::remove_file(pointer)?;
    }
    if pointer == active_profile_path() { *CONFIG_PHASE.lock() = ConfigPhase::Restored; }
    // Settings are verified and recovery is complete. A locked leftover backup
    // must not make a later retry depend on already-deleted verification files.
    if session.backup_directory.is_dir() {
        let _ = fs::remove_dir_all(&session.backup_directory);
    }
    Ok(())
}

fn restore_lock() -> &'static Mutex<()> {
    static RESTORE_LOCK: OnceLock<Mutex<()>> = OnceLock::new();
    RESTORE_LOCK.get_or_init(|| Mutex::new(()))
}

/// Check every available original before moving either tree. A final checksum
/// alone detects a damaged backup only after consuming it and replacing the live
/// folders. Retried restores may have already moved one original into place.
fn verify_profile_restore_sources(session: &RecordingProfileSession) -> Result<()> {
    for (folder, backup_name, originally_existed, expected) in [
        ("cfg", "cfg_original", session.original_cfg_folder_existed, &session.original_cfg_fingerprint),
        ("custom", "custom_original", session.original_custom_existed, &session.original_custom_fingerprint),
    ] {
        // Older recovery records have no whole-tree fingerprint. Keep their
        // existing individual-file recovery and final verification paths.
        let Some(expected) = expected else { continue };
        let current = session.game_directory.join(folder);
        let backup = session.backup_directory.join(backup_name);
        let backup_present = match fs::symlink_metadata(&backup) {
            Ok(_) => true,
            Err(error) if error.kind() == io::ErrorKind::NotFound => false,
            Err(error) => return Err(error).context(format!("could not inspect recovery source {}", backup.display())),
        };
        if !backup_present && !originally_existed {
            // No original tree exists to check; the temporary tree is removed
            // later by the established fresh-install restoration path.
            continue;
        }
        let source = if backup_present { &backup } else { &current };
        let excluded = session.temporary_paths.iter()
            .filter_map(|path| path.strip_prefix(&current).ok())
            .map(|relative| source.join(relative))
            .collect::<Vec<_>>();
        let actual = profile_tree_fingerprint(source, &excluded)
            .with_context(|| format!("could not verify recovery source {}; current files and backups were retained", source.display()))?;
        if &actual != expected {
            bail!(
                "recovery source {} does not match the original file snapshot; current files, backups and the recovery record were retained",
                source.display()
            );
        }
        if folder == "custom" {
            // The final verifier also compares these legacy-compatible copies.
            // Check them now, while the verified original custom tree is intact.
            for relative in &session.hitsound_files {
                let hitsound_backup = session.backup_directory.join("hitsounds_original").join(relative);
                if !files_match(&source.join(relative), &hitsound_backup)? {
                    bail!(
                        "hitsound recovery copy {} does not match the original custom tree; current files, backups and the recovery record were retained",
                        hitsound_backup.display()
                    );
                }
            }
        }
    }
    Ok(())
}

fn track_hlae_launcher(profile: &mut RecordingProfileSession, child: &mut std::process::Child) -> Result<()> {
    let result = (|| -> Result<()> {
        let pid = sysinfo::Pid::from_u32(child.id());
        let mut system = sysinfo::System::new();
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        if let Some(process) = system.process(pid) {
            if process.start_time() == 0 { bail!("could not determine the HLAE launcher's identity"); }
            profile.hlae_launcher = Some((child.id(), process.start_time()));
            write_active_profile(profile, &active_profile_path())?;
        } else if child.try_wait()?.is_none() {
            bail!("could not track the HLAE launcher for safe shutdown");
        }
        Ok(())
    })();
    if let Err(error) = result {
        let _ = child.kill();
        let _ = child.wait();
        if windows_process_is_running(&profile.tf_process_name) {
            let _ = stop_windows_process(&profile.tf_process_name);
        }
        let restoration = restore_recording_profile(profile);
        return Err(error).context(format!("HLAE launch tracking failed; profile restoration: {restoration:?}"));
    }
    Ok(())
}

fn stop_hlae_launcher(profile: &RecordingProfileSession) -> Result<()> {
    let Some((pid, started)) = profile.hlae_launcher else { return Ok(()); };
    let pid = sysinfo::Pid::from_u32(pid);
    let mut system = sysinfo::System::new();
    let mut requested = false;
    for _ in 0..20 {
        system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
        let Some(process) = system.process(pid) else { return Ok(()); };
        if process.start_time() == 0 { bail!("could not verify the HLAE launcher's identity; close HLAE before retrying"); }
        if process.start_time() != started { return Ok(()); }
        if !requested {
            if !process.kill() { bail!("could not stop the HLAE launcher; original TF2 backups were retained"); }
            requested = true;
        }
        thread::sleep(Duration::from_millis(100));
    }
    bail!("HLAE did not close; original TF2 backups were retained")
}

// Never merge temporary game binds into the multiplayer profile. Preserve edits
// (and engine writes, which cannot reliably be distinguished) outside cfg/custom.
fn preserve_changed_profile_tree(current: &Path, backup: &Path, existed: bool) -> Result<()> {
    if (existed && !backup.is_dir()) || !current.try_exists()? {
        return Ok(()); // Already restored, or staging stopped before creating the temporary tree.
    }
    let folder = current.file_name().context("missing profile directory name")?.to_string_lossy();
    let session = backup.parent().context("missing recording backup directory")?;
    let baseline = session.join(format!("{folder}.staged.sha256"));
    if !baseline.try_exists()? { return Ok(()); } // Older profile or incomplete staging.
    if fs::read_to_string(baseline)? == profile_tree_fingerprint(current, &[])? {
        return Ok(());
    }
    let archive = current.parent().context("missing game directory")?
        .join("tf2_demo_toolkit_profile_changes")
        .join(session.file_name().context("missing recording session name")?);
    fs::create_dir_all(&archive)?;
    let destination = archive.join(folder.as_ref());
    anyhow::ensure!(!destination.try_exists()?, "preserved profile already exists at {}", destination.display());
    fs::rename(current, &destination)
        .with_context(|| format!("could not retain isolated profile changes at {}", destination.display()))?;
    Ok(())
}

/// A retry after a registry/verification failure must not delete a folder
/// whose original backup has already been moved back into place.
fn restore_original_directory(current: &Path, backup: &Path, originally_existed: bool) -> Result<()> {
    if backup.is_dir() {
        if current.exists() { fs::remove_dir_all(current)?; }
        fs::rename(backup, current)
            .with_context(|| format!("could not restore {}", current.display()))?;
    } else if !originally_existed {
        if current.exists() { fs::remove_dir_all(current)?; }
    } else if !current.is_dir() {
        bail!("original folder and its backup are both missing: {}", current.display());
    }
    Ok(())
}

fn profile_tree_fingerprint(root: &Path, excluded: &[PathBuf]) -> Result<String> {
    match fs::symlink_metadata(root) {
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok("absent".into()),
        Err(error) => return Err(error.into()),
        Ok(_) => {},
    }
    let mut digest = Sha256::new();
    for entry in WalkDir::new(root).follow_links(false).sort_by_file_name()
        .into_iter().filter_entry(|entry| !excluded.iter().any(|path| entry.path().starts_with(path)))
    {
        let entry = entry?;
        let relative = entry.path().strip_prefix(root)?.as_os_str().as_encoded_bytes();
        digest.update((relative.len() as u64).to_le_bytes());
        digest.update(relative);
        if entry.file_type().is_symlink() {
            digest.update(b"link");
            digest.update(fs::read_link(entry.path())?.as_os_str().as_encoded_bytes());
        } else if entry.file_type().is_dir() {
            digest.update(b"dir");
        } else if entry.file_type().is_file() {
            digest.update(b"file");
            let mut file = File::open(entry.path())?;
            digest.update(file.metadata()?.len().to_le_bytes());
            let mut buffer = [0u8; 64 * 1024];
            loop {
                let count = file.read(&mut buffer)?;
                if count == 0 { break; }
                digest.update(&buffer[..count]);
            }
        } else {
            bail!("unsupported TF2 profile entry: {}", entry.path().display());
        }
    }
    Ok(format!("{:x}", digest.finalize()))
}

/// Preserve installed cosmetic resources without mounting any user CFG/RC
/// scripts. mastercomfig's VPK is a configuration provider, not a cosmetic.
fn copy_recording_cosmetics(source: &Path, destination: &Path) -> Result<()> {
    if !source.is_dir() { return Ok(()); }
    for entry in WalkDir::new(source).min_depth(1).follow_links(false).into_iter()
        .filter_entry(|entry| {
            !entry.file_type().is_symlink()
                && !entry.file_name().to_string_lossy().eq_ignore_ascii_case("cfg")
                && !entry.file_name().to_string_lossy().eq_ignore_ascii_case(PROFILE_FOLDER)
        })
    {
        let entry = entry?;
        if !entry.file_type().is_file() { continue; }
        let path = entry.path();
        let extension = path.extension().unwrap_or_default().to_string_lossy();
        if extension.eq_ignore_ascii_case("cfg") || extension.eq_ignore_ascii_case("rc") { continue; }
        if extension.eq_ignore_ascii_case("vpk") {
            // Multipart archive data belongs to its _dir index. Inspect that
            // index before copying either the index or any of its data chunks.
            let stem = path.file_stem().unwrap_or_default().to_string_lossy();
            let index = match stem.rsplit_once('_') {
                Some((base, suffix)) if suffix.len() == 3 && suffix.bytes().all(|b| b.is_ascii_digit()) => {
                    path.with_file_name(format!("{base}_dir.vpk"))
                }
                _ => path.to_path_buf(),
            };
            if !vpk_is_cosmetic(&index)? { continue; }
        }
        let target = destination.join(path.strip_prefix(source)?);
        fs::create_dir_all(target.parent().context("custom asset has no parent")?)?;
        fs::copy(path, target)?;
    }
    Ok(())
}

fn vpk_is_cosmetic(path: &Path) -> Result<bool> {
    let mut file = File::open(path)
        .with_context(|| format!("could not inspect custom VPK {}", path.display()))?;
    let mut header = [0u8; 12];
    file.read_exact(&mut header)?;
    let version = u32::from_le_bytes(header[4..8].try_into().unwrap());
    if u32::from_le_bytes(header[..4].try_into().unwrap()) != 0x55aa1234 || !matches!(version, 1 | 2) {
        bail!("unsupported custom VPK: {}", path.display());
    }
    let tree_size = u32::from_le_bytes(header[8..12].try_into().unwrap()) as u64;
    if version == 2 { file.seek(SeekFrom::Current(16))?; }
    let mut tree = BufReader::new(file.take(tree_size));
    fn string(tree: &mut impl BufRead) -> Result<Vec<u8>> {
        let mut value = Vec::new();
        if tree.take(4097).read_until(0, &mut value)? == 0 || value.pop() != Some(0) {
            bail!("truncated or oversized VPK directory string");
        }
        Ok(value)
    }
    loop {
        let extension = string(&mut tree)?;
        if extension.is_empty() { return Ok(true); }
        if extension.eq_ignore_ascii_case(b"cfg") || extension.eq_ignore_ascii_case(b"rc") {
            return Ok(false);
        }
        loop {
            let directory = string(&mut tree)?;
            if directory.is_empty() { break; }
            if directory.split(|b| *b == b'/' || *b == b'\\').any(|part| part.eq_ignore_ascii_case(b"cfg")) {
                return Ok(false);
            }
            loop {
                if string(&mut tree)?.is_empty() { break; }
                let mut entry = [0u8; 18];
                tree.read_exact(&mut entry)?;
                if entry[16..18] != [0xff, 0xff] { bail!("invalid VPK directory entry"); }
                let preload = u16::from_le_bytes(entry[4..6].try_into().unwrap()) as u64;
                if io::copy(&mut tree.by_ref().take(preload), &mut io::sink())? != preload {
                    bail!("truncated VPK preload data");
                }
            }
        }
    }
}

const TF2_SETTINGS_REGISTRY_KEY: &str = r"HKCU\Software\Valve\Source\tf\Settings";

#[cfg(not(windows))]
fn capture_dx_level(_selected: &str) -> Result<(bool, bool, String, String)> {
    Ok((false, false, String::new(), String::new()))
}

#[cfg(windows)]
fn capture_dx_level(selected: &str) -> Result<(bool, bool, String, String)> {
    let applied = !selected.trim().is_empty()
        && !selected.trim().to_ascii_lowercase().starts_with("default");
    if !applied {
        return Ok((false, false, String::new(), String::new()));
    }
    let output = hidden_command(
        "reg.exe",
        &["query", TF2_SETTINGS_REGISTRY_KEY, "/v", "DXLevel_V1"],
    )?;
    parse_dx_level_query(output.status.success(), &output.stdout, dx_level_registry_value_exists)
        .context("could not verify TF2's original DXLevel_V1 registry setting")
}

#[cfg(any(windows, test))]
fn parse_dx_level_query(
    query_succeeded: bool,
    stdout: &[u8],
    value_exists: impl FnOnce() -> io::Result<bool>,
) -> Result<(bool, bool, String, String)> {
    if !query_succeeded {
        if value_exists()? {
            bail!("the registry value exists, but reg.exe could not read it");
        }
        return Ok((true, false, String::new(), String::new()));
    }
    let text = String::from_utf8_lossy(stdout);
    for line in text.lines() {
        let values = line.split_whitespace().collect::<Vec<_>>();
        if values
            .first()
            .is_some_and(|value| value.eq_ignore_ascii_case("DXLevel_V1"))
            && values.len() >= 3
        {
            return Ok((true, true, values[1].to_owned(), values[2..].join(" ")));
        }
    }
    bail!("reg.exe returned no readable DXLevel_V1 value")
}

#[cfg(windows)]
fn dx_level_registry_value_exists() -> io::Result<bool> {
    #[link(name = "advapi32")]
    extern "system" {
        fn RegGetValueW(
            key: isize,
            subkey: *const u16,
            value: *const u16,
            flags: u32,
            value_type: *mut u32,
            data: *mut std::ffi::c_void,
            size: *mut u32,
        ) -> i32;
    }
    const HKEY_CURRENT_USER: isize = 0x8000_0001_u32 as i32 as isize;
    const RRF_RT_ANY: u32 = 0x0000_ffff;
    const RRF_NOEXPAND: u32 = 0x1000_0000;
    const ERROR_FILE_NOT_FOUND: i32 = 2;
    let subkey: Vec<_> = TF2_SETTINGS_REGISTRY_KEY["HKCU\\".len()..]
        .encode_utf16().chain(Some(0)).collect();
    let value: Vec<_> = "DXLevel_V1".encode_utf16().chain(Some(0)).collect();
    let mut size = 0;
    // Request the size only to distinguish a missing value from a failed read.
    let status = unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            subkey.as_ptr(),
            value.as_ptr(),
            RRF_RT_ANY | RRF_NOEXPAND,
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            &mut size,
        )
    };
    match status {
        0 => Ok(true),
        ERROR_FILE_NOT_FOUND => Ok(false),
        error => Err(io::Error::from_raw_os_error(error)),
    }
}

fn restore_dx_level(session: &RecordingProfileSession) -> Result<()> {
    if !session.dx_level_was_applied || !cfg!(target_os = "windows") {
        return Ok(());
    }
    let output = if session.original_dx_level_existed {
        hidden_command(
            "reg.exe",
            &[
                "add",
                TF2_SETTINGS_REGISTRY_KEY,
                "/v",
                "DXLevel_V1",
                "/t",
                &session.original_dx_level_type,
                "/d",
                &session.original_dx_level_data,
                "/f",
            ],
        )?
    } else {
        hidden_command(
            "reg.exe",
            &[
                "delete",
                TF2_SETTINGS_REGISTRY_KEY,
                "/v",
                "DXLevel_V1",
                "/f",
            ],
        )?
    };
    if !output.status.success() && session.original_dx_level_existed {
        bail!(
            "could not restore TF2 DXLevel_V1: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    let (_, existed, value_type, data) = capture_dx_level("98")?;
    if existed != session.original_dx_level_existed
        || (existed
            && (!value_type.eq_ignore_ascii_case(&session.original_dx_level_type)
                || data != session.original_dx_level_data))
    {
        bail!(
            "TF2 DXLevel_V1 restore verification failed; original backups remain in {}",
            session.backup_directory.display()
        );
    }
    Ok(())
}

fn hidden_command(program: &str, arguments: &[&str]) -> Result<std::process::Output> {
    let mut command = Command::new(program);
    command
        .args(arguments)
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    Ok(command.output()?)
}

fn cleanup_temporary_paths(session: &RecordingProfileSession) {
    for path in &session.temporary_paths {
        let allowed_game_path = path
            .strip_prefix(&session.game_directory)
            .ok()
            .map(|relative| {
                relative
                    .to_string_lossy()
                    .replace('\\', "/")
                    .to_ascii_lowercase()
            })
            .is_some_and(|normalized| {
                normalized.starts_with("demos/tf2fragdemohelper_batch/")
                    || normalized.starts_with("cfg/tf2fragdemohelper_batch/")
                    || normalized.starts_with("demos/tf2fragdemohelper_manual/")
                    || normalized.starts_with("demos/tf2_demo_toolkit_batch/")
                    || normalized.starts_with("cfg/tf2_demo_toolkit_batch/")
                    || normalized.starts_with("demos/tf2_demo_toolkit_manual/")
            });
        // Older recovery records also list the manual session directory here.
        // Preserve those diagnostics too; only staged game files are disposable.
        if !allowed_game_path {
            continue;
        }
        if path.is_dir() {
            let _ = fs::remove_dir_all(path);
        } else if path.is_file() {
            let _ = fs::remove_file(path);
        }
        if let Some(parent) = path.parent() {
            remove_empty_tree(parent);
        }
    }
}

fn backup_hitsound_files(custom: &Path, backup: &Path) -> Result<Vec<PathBuf>> {
    if !custom.is_dir() {
        return Ok(Vec::new());
    }
    let mut files = Vec::new();
    for entry in WalkDir::new(custom)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
    {
        let relative = entry
            .path()
            .strip_prefix(custom)
            .context("hitsound path is outside tf/custom")?;
        if !is_hitsound_file(relative) {
            continue;
        }
        let destination = backup.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(entry.path(), &destination)?;
        files.push(relative.to_path_buf());
    }
    Ok(files)
}

fn is_hitsound_file(relative: &Path) -> bool {
    let normalized = relative
        .to_string_lossy()
        .replace('\\', "/")
        .to_ascii_lowercase();
    let file_name = relative
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase();
    file_name.contains("hitsound")
        || file_name.contains("killsound")
        || normalized.contains("/sound/ui/")
        || normalized.starts_with("sound/ui/")
}

fn restore_hitsound_files(session: &RecordingProfileSession) -> Result<()> {
    let source_root = session.backup_directory.join("hitsounds_original");
    let custom = session.game_directory.join("custom");
    for relative in &session.hitsound_files {
        let source = source_root.join(relative);
        if !source.is_file() {
            bail!("hitsound backup is missing: {}", source.display());
        }
        let destination = custom.join(relative);
        if let Some(parent) = destination.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::copy(source, destination)?;
    }
    Ok(())
}

fn verify_restored_profile(session: &RecordingProfileSession) -> Result<()> {
    let game = &session.game_directory;
    let backup = &session.backup_directory;
    let custom = game.join("custom");
    let cfg_folder = game.join("cfg");
    let cfg_folder_backup = backup.join("cfg_original");
    let overrides = cfg_folder.join("overrides");
    let profile = custom.join(&session.profile_folder);
    let profile_cfg = game.join("cfg").join(&session.profile_cfg);
    let config = game.join("cfg/config.cfg");
    let video = game.join("cfg/video.txt");
    let offline = game.join("cfg").join(&session.offline_cfg);
    let config_backup = backup.join("config.cfg");
    let video_backup = backup.join("video.txt");
    let offline_backup = backup.join(&session.offline_cfg);
    let config_existed = session.original_config_existed || config_backup.is_file();
    let video_existed = session.original_video_existed || video_backup.is_file();
    let offline_existed = session.original_offline_cfg_existed || offline_backup.is_file();
    let mut problems = Vec::new();

    for (path, expected) in [
        (&cfg_folder, &session.original_cfg_fingerprint),
        (&custom, &session.original_custom_fingerprint),
    ] {
        if let Some(expected) = expected {
            if &profile_tree_fingerprint(path, &session.temporary_paths)? != expected {
                problems.push(format!("{} does not match the original file snapshot", path.display()));
            }
        }
    }

    if session.original_custom_existed != custom.is_dir() {
        problems.push("tf/custom was not returned to its original presence state".to_owned());
    }
    if session.isolated_custom && backup.join("custom_original").exists() {
        problems.push("the original tf/custom folder is still staged in the backup".to_owned());
    }
    if !session.isolated_custom && session.original_profile_existed != profile.is_dir() {
        problems.push("the previous helper recording-resource folder was not restored".to_owned());
    }
    if session.original_cfg_folder_existed != cfg_folder.is_dir() {
        problems.push("tf/cfg was not returned to its original presence state".to_owned());
    }
    if session.original_cfg_overrides_existed != overrides.is_dir() {
        problems.push("cfg/overrides was not returned to its original presence state".to_owned());
    }
    if cfg_folder_backup.exists() {
        problems.push("the original tf/cfg folder is still staged in the backup".to_owned());
    }
    if session.original_profile_cfg_existed != profile_cfg.is_file() {
        problems.push("the previous recording profile CFG was not restored".to_owned());
    }
    if !session.original_cfg_folder_existed && config_existed {
        if !files_match(&config, &config_backup)? {
            problems.push(
                "config.cfg does not match its backup; hitsound settings may not be restored"
                    .to_owned(),
            );
        }
    } else if !session.original_cfg_folder_existed && config.exists() {
        problems.push("temporary config.cfg still exists".to_owned());
    }
    if !session.original_cfg_folder_existed && video_existed {
        if !files_match(&video, &video_backup)? {
            problems.push("video.txt does not match its backup".to_owned());
        }
    } else if !session.original_cfg_folder_existed && video.exists() {
        problems.push("temporary video.txt still exists".to_owned());
    }
    if !session.original_cfg_folder_existed && offline_existed {
        if !files_match(&offline, &offline_backup)? {
            problems.push("the previous offline CFG was not restored".to_owned());
        }
    } else if !session.original_cfg_folder_existed && offline.exists() {
        problems.push("temporary offline CFG still exists".to_owned());
    }
    for relative in &session.hitsound_files {
        if !files_match(
            &custom.join(relative),
            &backup.join("hitsounds_original").join(relative),
        )? {
            problems.push(format!(
                "custom hitsound was not restored: {}",
                relative.display()
            ));
        }
    }
    if !problems.is_empty() {
        bail!(
            "restore verification failed: {}. Recovery data remains in {}",
            problems.join("; "),
            backup.display()
        );
    }
    Ok(())
}

fn files_match(left: &Path, right: &Path) -> Result<bool> {
    if !left.is_file() || !right.is_file() {
        return Ok(false);
    }
    if fs::metadata(left)?.len() != fs::metadata(right)?.len() {
        return Ok(false);
    }
    let mut left_file = File::open(left)?;
    let mut right_file = File::open(right)?;
    let mut left_buffer = [0_u8; 64 * 1024];
    let mut right_buffer = [0_u8; 64 * 1024];
    loop {
        let left_read = left_file.read(&mut left_buffer)?;
        let right_read = right_file.read(&mut right_buffer)?;
        if left_read != right_read || left_buffer[..left_read] != right_buffer[..right_read] {
            return Ok(false);
        }
        if left_read == 0 {
            return Ok(true);
        }
    }
}

fn write_active_profile(session: &RecordingProfileSession, pointer: &Path) -> Result<()> {
    if let Some(parent) = pointer.parent() {
        fs::create_dir_all(parent)?;
    }
    let temporary = pointer.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(session)?)?;
    // Keep the previous recovery pointer intact if replacement fails.
    fs::rename(temporary, pointer)?;
    Ok(())
}

fn active_profile_path() -> PathBuf {
    application_data_root().join("active_recording_profile.json")
}

fn install_recording_resources(custom: &Path, settings: &AppSettings) -> Result<()> {
    let needs_assets = settings.disable_announcer_voices
        || settings.disable_applause_sounds
        || settings.disable_domination_sounds
        || !settings.skybox.eq_ignore_ascii_case("Default")
        || (!settings.hud.eq_ignore_ascii_case("Keep current")
            && !settings.hud.eq_ignore_ascii_case("Default TF2 HUD"));
    if !needs_assets {
        return Ok(());
    }
    let resources = find_recording_resources()?;
    let profile = custom.join(PROFILE_FOLDER);
    fs::create_dir_all(&profile)?;
    for (enabled, name) in [
        (settings.disable_announcer_voices, "no_announcer_voices.vpk"),
        (settings.disable_applause_sounds, "no_applause_sounds.vpk"),
        (
            settings.disable_domination_sounds,
            "no_domination_sounds.vpk",
        ),
    ] {
        let source = resources.join("custom").join(name);
        if enabled && source.is_file() {
            fs::copy(source, profile.join(name))?;
        }
    }
    if settings.hud.eq_ignore_ascii_case("Kill notices only") {
        copy_directory(&resources.join("hud/hud_killnotices"), &profile)?;
    } else if settings.hud.eq_ignore_ascii_case("Medic recording HUD") {
        copy_directory(&resources.join("hud/hud_medic"), &profile)?;
    }
    if !settings.skybox.eq_ignore_ascii_case("Default") {
        install_skybox(
            &resources.join("skybox"),
            &profile.join("materials/skybox"),
            &settings.skybox,
        )?;
    }
    Ok(())
}

fn install_recording_message_suppression(custom: &Path) -> Result<()> {
    // VoteStart / VotePass / VoteFailed are demo user-messages. Disabling
    // fresh server voting does not remove messages that are already recorded
    // in the demo, so the temporary recording HUD also makes both vote panels
    // non-rendering. The complete custom folder/profile is restored after TF2
    // closes, so this never changes the player's normal HUD installation.
    let destination = custom
        .join(PROFILE_FOLDER)
        .join("resource")
        .join("ui")
        .join("votehud.res");
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(
        &destination,
        r#""Resource/UI/VoteHud.res"
{
    "VoteActive"
    {
        "ControlName" "EditablePanel"
        "fieldName" "VoteActive"
        "xpos" "-10000"
        "ypos" "-10000"
        "wide" "0"
        "tall" "0"
        "visible" "0"
        "enabled" "0"
    }
    "VoteSetupDialog"
    {
        "ControlName" "CVoteSetupDialog"
        "fieldName" "VoteSetupDialog"
        "xpos" "-10000"
        "ypos" "-10000"
        "wide" "0"
        "tall" "0"
        "visible" "0"
        "enabled" "0"
    }
}
"#,
    )
    .with_context(|| {
        format!(
            "could not install the temporary recording vote-HUD override at {}",
            destination.display()
        )
    })?;
    Ok(())
}

fn find_recording_resources() -> Result<PathBuf> {
    let executable = std::env::current_exe()?;
    let executable_directory = executable
        .parent()
        .context("application directory is unavailable")?;
    for candidate in [
        executable_directory.join("recording_resources"),
        executable_directory.join("../recording_resources"),
        PathBuf::from("recording_resources"),
    ] {
        if candidate.join("custom").is_dir() {
            return Ok(candidate);
        }
    }
    let cache = crate::paths::cache_root()
        .join(RESOURCE_CACHE_VERSION);
    if cache.join("complete.marker").is_file() && cache.join("custom").is_dir() {
        return Ok(cache);
    }
    let archive_directory = [
        executable_directory.join("recording_resources_archive"),
        executable_directory.join("../recording_resources_archive"),
        executable_directory.join("../../recording_resources_archive"),
        PathBuf::from("recording_resources_archive"),
    ].into_iter().find(|path| path.join("resources.part000").is_file())
        .context("bundled recording resources are missing; keep recording_resources_archive beside the application")?;
    extract_resource_archive(&archive_directory, &cache)?;
    Ok(cache)
}

fn extract_resource_archive(parts_directory: &Path, cache: &Path) -> Result<()> {
    let parent = cache.parent().context("resource cache has no parent")?;
    fs::create_dir_all(parent)?;
    let staging = parent.join(format!("{RESOURCE_CACHE_VERSION}_staging"));
    let joined = parent.join(format!("{RESOURCE_CACHE_VERSION}.zip"));
    if staging.exists() {
        fs::remove_dir_all(&staging)?;
    }
    if joined.exists() {
        fs::remove_file(&joined)?;
    }
    fs::create_dir_all(&staging)?;

    let mut parts = fs::read_dir(parts_directory)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.file_name()
                .and_then(|name| name.to_str())
                .is_some_and(|name| name.starts_with("resources.part"))
        })
        .collect::<Vec<_>>();
    parts.sort();
    if parts.is_empty() {
        bail!("recording resource archive has no parts");
    }
    let mut output = File::create(&joined)?;
    for part in parts {
        io::copy(&mut File::open(part)?, &mut output)?;
    }
    drop(output);

    let mut archive = ZipArchive::new(File::open(&joined)?)?;
    for index in 0..archive.len() {
        let mut entry = archive.by_index(index)?;
        let relative = entry
            .enclosed_name()
            .context("recording resource archive contains an unsafe path")?;
        let destination = staging.join(relative);
        if entry.is_dir() {
            fs::create_dir_all(destination)?;
        } else {
            if let Some(parent) = destination.parent() {
                fs::create_dir_all(parent)?;
            }
            io::copy(&mut entry, &mut File::create(destination)?)?;
        }
    }
    fs::write(
        staging.join("complete.marker"),
        b"TF2 Frag Demo Helper recording resources v2\n",
    )?;
    if cache.exists() {
        fs::remove_dir_all(cache)?;
    }
    fs::rename(&staging, cache)?;
    fs::remove_file(joined)?;
    Ok(())
}

fn install_skybox(source: &Path, destination: &Path, selected: &str) -> Result<()> {
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        if path
            .extension()
            .and_then(|value| value.to_str())
            .is_some_and(|value| value.eq_ignore_ascii_case("vmt"))
        {
            fs::copy(
                &path,
                destination.join(path.file_name().unwrap_or_default()),
            )?;
        }
    }
    for side in ["bk", "dn", "ft", "lf", "rt", "up"] {
        let texture = source.join(format!("{selected}{side}.vtf"));
        if !texture.is_file() {
            bail!(
                "selected recording skybox is incomplete: {}",
                texture.display()
            );
        }
        for entry in fs::read_dir(destination)? {
            let path = entry?.path();
            if path
                .file_stem()
                .and_then(|value| value.to_str())
                .is_some_and(|value| value.ends_with(side))
                && path.extension().and_then(|value| value.to_str()) == Some("vmt")
            {
                fs::copy(&texture, path.with_extension("vtf"))?;
            }
        }
    }
    Ok(())
}

fn copy_directory(source: &Path, destination: &Path) -> Result<()> {
    if !source.is_dir() {
        bail!(
            "required recording resource is missing: {}",
            source.display()
        );
    }
    fs::create_dir_all(destination)?;
    for entry in fs::read_dir(source)? {
        let path = entry?.path();
        let target = destination.join(path.file_name().unwrap_or_default());
        if path.is_dir() {
            copy_directory(&path, &target)?;
        } else {
            fs::copy(path, target)?;
        }
    }
    Ok(())
}

fn windows_process_is_running(image_name: &str) -> bool {
    // Fail closed: an unavailable Windows process query must never permit a
    // second launch or trigger restoration while TF2 could still be running.
    windows_process_state(image_name).unwrap_or(true)
}

/// `None` means Windows could not answer the query. A failed `tasklist` poll
/// must not be interpreted as TF2 exiting during an active recording.
fn windows_process_state(image_name: &str) -> Option<bool> {
    if !cfg!(target_os = "windows") {
        return Some(false);
    }
    let mut tasklist = Command::new("tasklist");
    tasklist.args(["/FI", &format!("IMAGENAME eq {image_name}"), "/NH"]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        tasklist.creation_flags(CREATE_NO_WINDOW);
    }
    let output = tasklist.output().ok()?;
    if !output.status.success() {
        return None;
    }
    Some(
        String::from_utf8_lossy(&output.stdout)
            .to_ascii_lowercase()
            .contains(&image_name.to_ascii_lowercase()),
    )
}

fn stop_windows_process(image_name: &str) -> Result<()> {
    if !cfg!(target_os = "windows") {
        return Ok(());
    }
    let mut taskkill = Command::new("taskkill");
    taskkill.args(["/IM", image_name, "/T", "/F"]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        taskkill.creation_flags(CREATE_NO_WINDOW);
    }
    let output = taskkill.output()?;
    if !output.status.success() && windows_process_is_running(image_name) {
        bail!(
            "could not close TF2: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    Ok(())
}

/// Resolve TF2's actual game directory from both current x64 installs
/// (`tf/win64/tf_win64.exe`) and older layouts (`tf/tf.exe`).  Treating the
/// executable's parent as the install root created the invalid `tf/win64/tf`
/// path responsible for Windows error 3 during preview and HLAE launch.
fn tf2_game_directory(executable: &Path) -> Result<PathBuf> {
    let binary_directory = executable
        .parent()
        .context("could not find the TF2 executable directory")?;
    let direct_game = binary_directory.join("cfg");
    if direct_game.is_dir() {
        return Ok(binary_directory.to_path_buf());
    }
    let sibling_game = binary_directory.join("tf");
    if sibling_game.join("cfg").is_dir() {
        return Ok(sibling_game);
    }
    if let Some(game) = binary_directory.parent() {
        if game.join("cfg").is_dir() {
            return Ok(game.to_path_buf());
        }
    }
    if let Some(root) = binary_directory.parent() {
        let game = root.join("tf");
        if game.join("cfg").is_dir() {
            return Ok(game);
        }
    }
    bail!(
        "could not locate TF2's tf/cfg directory from {}",
        executable.display()
    )
}

fn validate_tf2_executable(executable: &Path) -> Result<()> {
    validate_named_executable(executable, &["tf_win64.exe", "tf.exe"], "TF2")
}

fn validate_named_executable(executable: &Path, expected: &[&str], label: &str) -> Result<()> {
    let actual = executable
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or_default();
    if expected
        .iter()
        .any(|name| actual.eq_ignore_ascii_case(name))
    {
        return Ok(());
    }
    bail!(
        "{label} executable must be {}; selected {}",
        expected.join(" or "),
        executable.display()
    )
}

fn log_recording_diagnostic(path: &Path, message: impl AsRef<str>) {
    let result = (|| -> io::Result<()> {
        let mut log = OpenOptions::new().create(true).append(true).open(path)?;
        writeln!(log, "[{}] {}", Utc::now().to_rfc3339(), message.as_ref())
    })();
    let _ = result;
}

fn log_recording_finalize(session: &Path, message: impl AsRef<str>) {
    log_recording_diagnostic(&session.join("recording_finalize.log"), message);
}

fn clip_window(candidate: &Candidate, settings: &AppSettings) -> (i64, i64) {
    let ticks = &candidate.point_of_kill_ticks;
    padded_window(
        ticks.first().copied().unwrap_or(candidate.clip_start_tick),
        ticks.last().copied().unwrap_or(candidate.clip_end_tick),
        settings.lead_seconds, settings.outro_seconds,
    )
}

/// Shared by the recorder, demo playback and the live timeline.
pub(crate) fn padded_window(first: i64, last: i64, lead: u32, tail: u32) -> (i64, i64) {
    let ticks = |seconds: u32| (seconds as f64 * 66.666_666_7).round() as i64;
    if lead == 0 && tail == 0 && first == last {
        // The capture command runs one tick after the seek.
        return (first.saturating_sub(2).max(0), last.saturating_add(2).max(2));
    }
    let start = first.saturating_sub(ticks(lead)).max(0);
    let end = last.saturating_add(ticks(tail));
    (start, end.max(start.saturating_add(1)))
}

#[test]
fn recording_end_follows_final_list_entry_and_tail() {
    let mut c = Candidate { point_of_kill_ticks: vec![3210, 3307, 3375], ..Default::default() };
    let mut settings = AppSettings { lead_seconds: 5, outro_seconds: 3, ..Default::default() };
    assert_eq!(clip_window(&c, &settings), (2877, 3575));
    let vdm = vdm_text(&[(1, c.clone())], "test", None, &settings).unwrap();
    assert_eq!(vdm.matches("name \"Start clip\"").count(), 1);
    assert_eq!(vdm.matches("name \"Stop clip\"").count(), 1);
    assert!(vdm.contains("name \"Stop clip\"\n        starttick \"3575\""));
    settings.lead_seconds = 1;
    assert_eq!(clip_window(&c, &settings), (3143, 3575));
    settings.outro_seconds = 7;
    assert_eq!(clip_window(&c, &settings), (3143, 3842));
    c.point_of_kill_ticks = vec![3210, 3375, 3375, 3307];
    assert_eq!(clip_window(&c, &settings).1, 3774);
    c.point_of_kill_ticks = vec![30];
    assert_eq!(clip_window(&c, &settings), (0, 497));
    assert_eq!(padded_window(42, 42, 0, 0), (40, 44));
}

/// Assign exact clip windows to independent demo playbacks whenever the
/// recorder flush period makes a forward-only VDM schedule impossible. This
/// preserves every requested lead-in and never seeks past a candidate's kill.
fn split_recording_passes(
    clips: &[(usize, Candidate)],
    settings: &AppSettings,
) -> Vec<Vec<(usize, Candidate)>> {
    let windows = clips
        .iter()
        .map(|(_, candidate)| clip_window(candidate, settings))
        .collect::<Vec<_>>();
    partition_recording_windows(&windows)
        .into_iter()
        .map(|indices| {
            indices
                .into_iter()
                .map(|index| clips[index].clone())
                .collect()
        })
        .collect()
}

fn partition_recording_windows(windows: &[(i64, i64)]) -> Vec<Vec<usize>> {
    let mut passes: Vec<Vec<usize>> = Vec::new();
    let mut pass_finalize_ticks: Vec<i64> = Vec::new();
    for (index, &(start, end)) in windows.iter().enumerate() {
        let compatible = pass_finalize_ticks
            .iter()
            .position(|finalize_tick| start > *finalize_tick + VDM_ACTION_GAP_TICKS);
        if let Some(pass_index) = compatible {
            passes[pass_index].push(index);
            pass_finalize_ticks[pass_index] = end + RECORDING_FLUSH_TICKS;
        } else {
            passes.push(vec![index]);
            pass_finalize_ticks.push(end + RECORDING_FLUSH_TICKS);
        }
    }
    passes
}

fn candidate_needs_spectator_focus(candidate: &Candidate) -> bool {
    if candidate.attacker_user_id <= 0 {
        return false;
    }
    if candidate.demo_context.capture_type.eq_ignore_ascii_case("stv") {
        return true;
    }
    // Older exports could mislabel an STV as POV when dem_usercmd packets were
    // present.  A supposed POV with no identified POV player and all-player
    // analysis cannot safely preserve a single recorded POV, so explicitly
    // focus the selected candidate just as an STV requires.
    candidate.demo_context.analysis_scope.eq_ignore_ascii_case("all_players")
        && candidate.demo_context.pov_player_user_id.is_none()
}

// (command tick, absolute destination). Short tails play through naturally;
// no command is emitted at or after its own destination.
fn preview_seek_schedule(target_tick: i64, max_step: Option<i64>) -> Vec<(i64, i64)> {
    let Some(step) = max_step.filter(|step| *step > PREVIEW_SEEK_SETTLE_TICKS) else {
        return Vec::new();
    };
    let target = target_tick.max(0);
    let mut schedule = Vec::new();
    let mut previous = 0_i64;
    while previous.saturating_add(PREVIEW_SEEK_SETTLE_TICKS) < target {
        let command_tick = previous.saturating_add(PREVIEW_SEEK_SETTLE_TICKS);
        let destination = previous.saturating_add(step).min(target);
        schedule.push((command_tick, destination));
        previous = destination;
    }
    schedule
}

fn preview_vdm_text(candidate: &Candidate, target_tick: i64, max_step: Option<i64>) -> String {
    let target_tick = target_tick.max(0);
    let mut lines = vec!["demoactions".to_owned(), "{".to_owned()];
    let mut action = 1;
    add_vdm_action(
        &mut lines, &mut action, "PlayCommands", "Initialize preview playback",
        1, None, &format!("demo_timescale 1; echo {PREVIEW_STARTED_MARKER}"),
    );
    for (command_tick, destination) in preview_seek_schedule(target_tick, max_step) {
        add_vdm_action(
            &mut lines, &mut action, "PlayCommands", "TF2 Demo Toolkit staged preview seek",
            command_tick, None,
            &format!("echo TF2TK_PREVIEW_SEEK {command_tick} {destination}; demo_gototick {destination}"),
        );
    }
    let mut ready = format!("echo {PREVIEW_READY_MARKER} {target_tick}");
    if candidate_needs_spectator_focus(candidate) {
        ready.push_str(&format!("; spec_autodirector 0; spec_player #{}; spec_mode 4", candidate.attacker_user_id));
    }
    add_vdm_action(
        &mut lines, &mut action, "PlayCommands", "Preview destination reached",
        target_tick.saturating_add(1).max(2), None, &ready,
    );
    lines.push("}".into());
    lines.join("\n")
}

fn write_preview_attempt(
    candidate: &Candidate, target_tick: i64, attempt: usize, vdm: &Path,
    cfg: &Path, game: &Path, log_prefix: &str,
) -> Result<PathBuf> {
    let log_name = format!("{log_prefix}_{}.log", attempt + 1);
    let log = game.join(&log_name);
    fs::write(vdm, preview_vdm_text(candidate, target_tick, PREVIEW_SEEK_STEPS[attempt]))?;
    fs::write(cfg, format!("{}cl_predict 0\ncon_logfile {log_name}\n", offline_cfg()))?;
    Ok(log)
}

fn preview_log_markers(path: &Path) -> (bool, bool) {
    let Ok(file) = File::open(path) else { return (false, false); };
    let mut started = false;
    let mut ready = false;
    for line in BufReader::new(file).lines().map_while(|line| line.ok()) {
        // Ignore console command echoes (e.g. an echoed VDM command).
        let marker = |name: &str| line.split_whitespace().any(|word| word == name)
            && !line.contains("echo ");
        started |= marker(PREVIEW_STARTED_MARKER);
        ready |= marker(PREVIEW_READY_MARKER);
    }
    (started, ready)
}

fn preview_should_retry(attempt: usize, abnormal_exit: bool, started: bool, ready: bool) -> bool {
    attempt + 1 < PREVIEW_SEEK_STEPS.len() && abnormal_exit && started && !ready
}

fn manual_seek_targets(target_tick: i64) -> Vec<i64> {
    let target_tick = target_tick.max(0);
    let mut targets = Vec::new();
    let mut tick = MANUAL_SEEK_STEP_TICKS;
    while tick < target_tick {
        targets.push(tick);
        tick += MANUAL_SEEK_STEP_TICKS;
    }
    if target_tick > 0 {
        targets.push(target_tick);
    }
    targets
}

fn manual_hlae_vdm_text(candidate: &Candidate, target_tick: i64) -> String {
    let target_tick = target_tick.max(0);
    let mut lines = vec!["demoactions".to_owned(), "{".to_owned()];
    let mut action = 1;
    let seek_targets = manual_seek_targets(target_tick);
    let mut previous_target = 0;
    for (index, seek_target) in seek_targets.iter().enumerate() {
        add_vdm_action(
            &mut lines,
            &mut action,
            "PlayCommands",
            &format!(
                "TF2 Demo Toolkit safe seek {}/{}",
                index + 1,
                seek_targets.len()
            ),
            if previous_target == 0 {
                1
            } else {
                previous_target + 1
            },
            None,
            &format!("tf2frag_manual_seek_{:03}", index + 1),
        );
        previous_target = *seek_target;
    }
    add_vdm_action(
        &mut lines,
        &mut action,
        "PlayCommands",
        "Focus candidate and pause after safe seek",
        target_tick + 1,
        None,
        "tf2frag_manual_ready",
    );
    let mut campath_restore_ticks = candidate.point_of_kill_ticks.clone();
    if campath_restore_ticks.is_empty() {
        campath_restore_ticks.push(target_tick);
    }
    for tick in &mut campath_restore_ticks {
        *tick = (*tick - MANUAL_ONE_SECOND_TICKS)
            .max(target_tick)
            .max(0);
    }
    campath_restore_ticks.sort_unstable();
    campath_restore_ticks.dedup();
    for cue_tick in campath_restore_ticks {
        add_vdm_action(
            &mut lines,
            &mut action,
            "PlayCommands",
            "Restore MIRV campath after frag seek",
            cue_tick + 1,
            None,
            "tf2frag_manual_restore_campath",
        );
    }
    lines.push("}".into());
    lines.join("\n")
}

fn manual_seek_control_cfg(candidate: &Candidate, target_tick: i64) -> Vec<String> {
    let targets = manual_seek_targets(target_tick);
    let focus = if candidate_needs_spectator_focus(candidate) {
        format!(
            "spec_autodirector 0; spec_player #{}; spec_mode 4; ",
            candidate.attacker_user_id
        )
    } else {
        String::new()
    };
    let mut lines = vec!["alias tf2frag_manual_seek_noop \"\"".into()];
    for (index, target) in targets.iter().enumerate() {
        let number = index + 1;
        lines.push(format!(
            "alias tf2frag_manual_seek_{number:03}_do \"alias tf2frag_manual_seek_{number:03} tf2frag_manual_seek_noop; demo_gototick {target}\""
        ));
        lines.push(format!(
            "alias tf2frag_manual_seek_{number:03} tf2frag_manual_seek_noop"
        ));
    }
    lines.push(format!(
        "alias tf2frag_manual_ready_do \"alias tf2frag_manual_ready tf2frag_manual_seek_noop; demo_pause; echo TF2FRAG_MANUAL_PAUSED_AT_START; {focus}thirdperson; r_drawviewmodel 0; tf2frag_manual_hud_off; mirv_cmd enabled 1; tf2frag_manual_sync_keyframes; tf2frag_director_wait_probe\""
    ));
    lines.push("alias tf2frag_manual_ready tf2frag_manual_seek_noop".into());
    for index in 0..targets.len() {
        let number = index + 1;
        let next = if number < targets.len() {
            format!("tf2frag_manual_seek_arm_{:03}", number + 1)
        } else {
            "tf2frag_manual_seek_arm_ready".into()
        };
        lines.push(format!(
            "alias tf2frag_manual_seek_arm_{number:03} \"alias tf2frag_manual_seek_{number:03} tf2frag_manual_seek_{number:03}_do; {next}\""
        ));
    }
    lines.push(
        "alias tf2frag_manual_seek_arm_ready \"alias tf2frag_manual_ready tf2frag_manual_ready_do\""
            .into(),
    );
    let first: &str = if targets.is_empty() {
        "tf2frag_manual_seek_arm_ready"
    } else {
        "tf2frag_manual_seek_arm_001"
    };
    lines.push(format!("alias tf2frag_manual_seek_arm {first}"));
    lines.push("tf2frag_manual_seek_arm".into());
    lines
}

fn manual_hotkey_cfg(
    candidate: &Candidate,
    target_tick: i64,
    staged_demo: &str,
    settings: &AppSettings,
) -> String {
    let mut shortcuts = settings.mirv_shortcuts.clone();
    shortcuts.normalize();
    let mut kill_ticks = candidate.point_of_kill_ticks.clone();
    kill_ticks.sort_unstable();
    kill_ticks.dedup();
    if kill_ticks.is_empty() {
        kill_ticks.push(target_tick);
    }
    let mut lines = vec![
        "// Temporary manual HLAE controls generated by TF2 Demo Toolkit.".into(),
        "sv_cheats 1".into(),
        "sv_allow_wait_command 1".into(),
        "con_enable 1".into(),
        "mirv_campath enabled 0".into(),
        "mirv_campath draw enabled 0".into(),
        "mirv_campath clear".into(),
        "mirv_input end".into(),
        "mirv_cmd clear".into(),
        "mirv_cmd enabled 1".into(),
        format!(
            "mirv_cmd addCurves tick {DIRECTOR_TELEMETRY_FIRST_TICK} {DIRECTOR_TELEMETRY_LAST_TICK} - interp=linear space=abs {DIRECTOR_TELEMETRY_FIRST_TICK} {DIRECTOR_TELEMETRY_FIRST_TICK} {DIRECTOR_TELEMETRY_LAST_TICK} {DIRECTOR_TELEMETRY_LAST_TICK} -- \"echo {DIRECTOR_TICK_MARKER_PREFIX} {{0}}\""
        ),
        "alias tf2frag_manual_start \"exec tf2_demo_toolkit_manual_start\"".into(),
        "alias tf2frag_manual_stop \"exec tf2_demo_toolkit_manual_stop\"".into(),
        "alias tf2frag_manual_save \"exec tf2_demo_toolkit_manual_save\"".into(),
        format!("alias tf2frag_manual_sync_keyframes \"echo {DIRECTOR_KEYFRAME_BEGIN_PREFIX}; mirv_campath print; echo {DIRECTOR_KEYFRAME_END_PREFIX}\""),
        "alias tf2tk_restore_path_noop \"\"".into(),
        "alias tf2tk_restore_path_do \"alias tf2frag_manual_restore_campath tf2tk_restore_path_noop; mirv_input end; thirdperson; r_drawviewmodel 0; mirv_campath enabled 1; echo TF2FRAG_MANUAL_CAMPATH_RESTORED_AFTER_FRAG_SEEK; tf2frag_manual_sync_keyframes\"".into(),
        "alias tf2frag_manual_restore_campath tf2tk_restore_path_noop".into(),
        format!(
            "alias tf2frag_manual_help \"echo TF2FRAG_KEYS {}_FORWARD_0.25_SECONDS {}_TOGGLE_HUD {}_HELP {}_BACK_1_SECOND {}_CLIP_START {}_NEXT_KILL {}_PAUSE {}_CAMERA {}_KEYFRAME {}_PLAY_PATH {}_DRAW_PATH {}_RECORD {}_STOP {}_PRINT {}_SAVE {}_LOAD_CAMPATH {}_EMERGENCY_DIRECTOR_FALLBACK\"",
            shortcuts.advance_time, shortcuts.toggle_hud, shortcuts.show_help,
            shortcuts.back_one_second, shortcuts.safe_restart, shortcuts.next_kill_tick,
            shortcuts.pause_resume, shortcuts.enter_camera, shortcuts.add_keyframe,
            shortcuts.play_campath, shortcuts.draw_campath,
            shortcuts.start_recording, shortcuts.stop_recording,
            shortcuts.print_keyframes, shortcuts.save_campath, shortcuts.load_campath,
            shortcuts.execute_director_action,
        ),
        format!("alias tf2frag_manual_clip_start \"demo_pause; mirv_input end; mirv_campath enabled 0; mirv_campath draw enabled 0; mirv_cmd enabled 0; tf2frag_manual_hud_off; alias tf2frag_director_poll tf2frag_director_poll_stop; tf2frag_manual_seek_arm; echo TF2FRAG_MANUAL_SAFE_RESTART_FROM_ZERO TARGET {target_tick}; playdemo {staged_demo}\""),
    ];
    lines.extend(manual_seek_control_cfg(candidate, target_tick));
    for slot in 0..DIRECTOR_ACTION_SLOTS {
        lines.push(format!(
            "alias tf2frag_director_execute_{slot:02} \"exec {DIRECTOR_ACTION_FILE_PREFIX}_{slot:02}\""
        ));
    }
    lines.extend([
        "alias tf2frag_director_poll_action tf2frag_director_execute_00".into(),
        "alias tf2frag_director_execute tf2frag_director_poll_action".into(),
        "alias tf2frag_director_poll_stop \"\"".into(),
        "alias tf2frag_director_poll_loop \"tf2frag_director_poll_action; wait 2; tf2frag_director_poll\"".into(),
        "alias tf2frag_director_poll tf2frag_director_poll_stop".into(),
        format!("alias tf2frag_director_wait_available \"echo {DIRECTOR_POLL_READY_MARKER}; alias tf2frag_director_poll tf2frag_director_poll_loop; tf2frag_director_poll\""),
        format!("alias tf2tk_wait_unavailable \"echo {DIRECTOR_POLL_UNAVAILABLE_MARKER}; alias tf2frag_director_poll tf2frag_director_poll_stop\""),
        "alias tf2frag_director_wait_result tf2tk_wait_unavailable".into(),
        "alias wait \"alias tf2frag_director_wait_result tf2tk_wait_unavailable\"".into(),
        "alias tf2frag_director_wait_probe \"alias tf2frag_director_wait_result tf2frag_director_wait_available; wait; tf2frag_director_wait_result\"".into(),
    ]);
    lines.push("echo TF2FRAG_DIRECTOR_MAILBOX_READY".into());
    for (index, tick) in kill_ticks.iter().enumerate() {
        let current = index + 1;
        let next = if current == kill_ticks.len() { 1 } else { current + 1 };
        let cue_tick = (tick - MANUAL_ONE_SECOND_TICKS).max(target_tick).max(0);
        lines.push(format!(
            "alias tf2frag_manual_kill_{current} \"alias tf2frag_manual_next_kill tf2frag_manual_kill_{next}; alias tf2frag_manual_restore_campath tf2tk_restore_path_do; echo {DIRECTOR_TICK_MARKER_PREFIX} {cue_tick}; echo TF2FRAG_MANUAL_KILL {current}/{} FRAG_TICK {tick} CUE_TICK {cue_tick}; demo_gototick {cue_tick} 0 1\"",
            kill_ticks.len()
        ));
    }
    lines.extend([
        "alias tf2frag_manual_hud_off \"cl_drawhud 0; alias tf2frag_manual_toggle_hud tf2frag_manual_hud_on; echo TF2FRAG_MANUAL_HUD_HIDDEN\"".into(),
        "alias tf2frag_manual_hud_on \"cl_drawhud 1; alias tf2frag_manual_toggle_hud tf2frag_manual_hud_off; echo TF2FRAG_MANUAL_HUD_VISIBLE\"".into(),
        "alias tf2frag_manual_toggle_hud tf2frag_manual_hud_off".into(),
        "alias tf2frag_manual_draw_on \"mirv_campath draw keyIndex 12; mirv_campath draw enabled 1; alias tf2frag_manual_toggle_draw tf2frag_manual_draw_off; echo TF2FRAG_MANUAL_CAMPATH_DRAW_ENABLED\"".into(),
        "alias tf2frag_manual_draw_off \"mirv_campath draw enabled 0; alias tf2frag_manual_toggle_draw tf2frag_manual_draw_on; echo TF2FRAG_MANUAL_CAMPATH_DRAW_DISABLED\"".into(),
        "alias tf2frag_manual_toggle_draw tf2frag_manual_draw_on".into(),
        "alias tf2frag_manual_next_kill tf2frag_manual_kill_1".into(),
        format!("bind \"{}\" \"mirv_skip time 0.25; echo {DIRECTOR_TICK_OFFSET_PREFIX} 17\"", shortcuts.advance_time),
        format!("bind \"{}\" \"tf2frag_manual_toggle_hud\"", shortcuts.toggle_hud),
        format!("bind \"{}\" \"tf2frag_manual_help\"", shortcuts.show_help),
        format!("bind \"{}\" \"mirv_skip time -1; echo {DIRECTOR_TICK_OFFSET_PREFIX} -{MANUAL_ONE_SECOND_TICKS}\"", shortcuts.back_one_second),
        format!("bind \"{}\" \"tf2frag_manual_clip_start\"", shortcuts.safe_restart),
        format!("bind \"{}\" \"tf2frag_manual_next_kill\"", shortcuts.next_kill_tick),
        format!("bind \"{}\" \"demo_togglepause\"", shortcuts.pause_resume),
        format!("bind \"{}\" \"sv_cheats 1; thirdperson; r_drawviewmodel 0; spec_autodirector 0; mirv_input camera; mirv_input fov {}\"", shortcuts.enter_camera, settings.viewmodel_fov.clamp(1, 179)),
        format!("bind \"{}\" \"mirv_campath add; echo TF2FRAG_MANUAL_KEYFRAME_ADDED; echo {DIRECTOR_KEYFRAME_DIRTY_MARKER}; tf2frag_manual_sync_keyframes\"", shortcuts.add_keyframe),
        format!("bind \"{}\" \"mirv_input end; thirdperson; r_drawviewmodel 0; mirv_campath enabled 1; echo TF2FRAG_MANUAL_CAMPATH_ENABLED_THIRDPERSON\"", shortcuts.play_campath),
        format!("bind \"{}\" \"tf2frag_manual_toggle_draw\"", shortcuts.draw_campath),
        format!("bind \"{}\" \"tf2frag_manual_start\"", shortcuts.start_recording),
        format!("bind \"{}\" \"tf2frag_manual_stop\"", shortcuts.stop_recording),
        format!("bind \"{}\" \"tf2frag_manual_sync_keyframes\"", shortcuts.print_keyframes),
        format!("bind \"{}\" \"tf2frag_manual_save\"", shortcuts.save_campath),
        format!("bind \"{}\" \"echo {DIRECTOR_LOAD_CAMPATH_REQUEST_MARKER}\"", shortcuts.load_campath),
        format!("bind \"{}\" \"tf2frag_director_execute\"", shortcuts.execute_director_action),
        "tf2frag_manual_hud_off".into(),
        "echo TF2FRAG_MANUAL_READY".into(),
        "tf2frag_manual_sync_keyframes".into(),
        "tf2frag_manual_help".into(),
    ]);
    format!("{}\n", lines.join("\n"))
}

fn vdm_text(
    clips: &[(usize, Candidate)],
    session_name: &str,
    next_demo: Option<&str>,
    settings: &AppSettings,
) -> Result<String> {
    let mut lines = vec!["demoactions".to_owned(), "{".to_owned()];
    let mut action = 1;
    add_vdm_action(
        &mut lines,
        &mut action,
        "PlayCommands",
        "Apply movie profile",
        1,
        None,
        &format!("mirv_campath enabled 0; mirv_campath clear; mirv_input end; exec tf2_demo_toolkit_recording_profile; {}", clean_capture_screen_commands()),
    );
    let mut previous_finalize_tick = -1;
    for (order, candidate) in clips {
        let (start, end) = clip_window(candidate, settings);
        if previous_finalize_tick >= 0 && start <= previous_finalize_tick + VDM_ACTION_GAP_TICKS {
            bail!(
                "overlapping recording windows reached one VDM pass (candidate {}, start tick {}, previous finalize tick {})",
                candidate.candidate_id,
                start,
                previous_finalize_tick
            );
        }
        let base = format!("{:03}_{}_t{}-{}", order, sanitize(&candidate.candidate_id), candidate.clip_start_tick, candidate.clip_end_tick);
        let seek_at = if previous_finalize_tick < 0 { 2 } else { previous_finalize_tick + 2 };
        if start > seek_at {
            add_vdm_action(&mut lines, &mut action, "SkipAhead", "Batch seek", seek_at, Some(start), "");
        }
        let focus = if candidate_needs_spectator_focus(candidate) {
            format!("spec_autodirector 0; spec_player #{}; spec_mode 4; ", candidate.attacker_user_id)
        } else { String::new() };
        add_vdm_action(&mut lines, &mut action, "PlayCommands", "Start clip", start + 1, None, &format!("{focus}exec tf2_demo_toolkit_batch/{session_name}/{base}_start"));
        add_vdm_action(&mut lines, &mut action, "PlayCommands", "Stop clip", end, None, &format!("exec tf2_demo_toolkit_batch/{session_name}/{base}_stop"));
        previous_finalize_tick = end + RECORDING_FLUSH_TICKS;
        let finalize = if settings.recording_format.contains("Image") {
            format!("echo TF2FRAG_IMAGE_FINALIZED_{}", image_sequence::capture_base(session_name, *order))
        } else {
            format!("echo TF2FRAG_RECORD_FINALIZED {base}")
        };
        add_vdm_action(&mut lines, &mut action, "PlayCommands", "Finalize clip", previous_finalize_tick, None, &finalize);
    }
    if let Some(demo) = next_demo {
        add_vdm_action(
            &mut lines,
            &mut action,
            "PlayCommands",
            "Continue batch",
            previous_finalize_tick + 2,
            None,
            &format!("echo TF2FRAG_PASS_FINISHED; playdemo {demo}"),
        );
    } else {
        add_vdm_action(&mut lines, &mut action, "PlayCommands", "Finish batch", previous_finalize_tick + 2, None, "echo TF2FRAG_BATCH_FINISHED");
        add_vdm_action(&mut lines, &mut action, "PlayCommands", "Close TF2", previous_finalize_tick + 3, None, "quit");
    }
    lines.push("}".into());
    Ok(lines.join("\n"))
}

fn add_vdm_action(
    lines: &mut Vec<String>,
    action: &mut i32,
    factory: &str,
    name: &str,
    tick: i64,
    skip_to: Option<i64>,
    commands: &str,
) {
    lines.extend([
        format!("    \"{}\"", *action),
        "    {".into(),
        format!("        factory \"{factory}\""),
        format!("        name \"{name}\""),
        format!("        starttick \"{tick}\""),
    ]);
    if let Some(target) = skip_to {
        lines.push(format!("        skiptotick \"{target}\""));
    }
    if !commands.is_empty() {
        lines.push(format!(
            "        commands \"{}\"",
            commands.replace('"', "\\\"")
        ));
    }
    lines.push("    }".into());
    *action += 1;
}

fn batch_option_prefix(raw: &str) -> Result<String> {
    let args = crate::output_plan::options(raw)?;
    Ok(if args.is_empty() { String::new() } else { format!("{} ", args.join(" ")) })
}

fn batch_category(settings: &AppSettings, tag: &str, count: Option<usize>) -> String {
    if settings.batch_group_victims {
        crate::output_plan::bucket(count).to_owned()
    } else if settings.recording_format.contains("Image") {
        String::new() // Legacy image paths go directly under Image Sequences.
    } else {
        tag.to_owned()
    }
}

pub(crate) fn batch_example(settings: &AppSettings) -> String {
    let category = batch_category(settings, "Projectile Kill", Some(2));
    let key = "83ab629ec3abc0d1849029be";
    let name = if settings.batch_short_names {
        crate::output_plan::short_name("Projectile Kill", 37954, key)
    } else {
        format!("2026-12-05_23-01-27__Demoman__t37621-38215__k{key}")
    };
    let root = &settings.recording_output_directory;
    let path = if settings.recording_format.contains("Image") {
        root.join("Image Sequences").join(category).join(name).join("Frames")
    } else {
        root.join("Videos").join(category).join(format!("{name}.{}", encoded_extension(settings)))
    };
    path.display().to_string()
}

fn prepare_recording_clips(
    candidates: &[Candidate],
    session_name: &str,
    session: &Path,
    settings: &AppSettings,
    replace_existing: bool,
) -> Result<Vec<PreparedClip>> {
    let encoded = !settings.recording_format.contains("Image");
    let extension = encoded_extension(settings);
    let mut clips = Vec::new();
    let mut reserved_identifiers = HashSet::new();
    for (index, candidate) in candidates.iter().enumerate() {
        let source = Path::new(&candidate.source_demo);
        if !source.is_file() {
            continue;
        }
        let order = index + 1;
        let (start_tick, end_tick) = clip_window(candidate, settings);
        let recording_key = recording_key(candidate)?;
        let demo_signature = portable_demo_signature(source)?;
        let demo_name = sanitize(
            source
                .file_stem()
                .and_then(|value| value.to_str())
                .unwrap_or("demo"),
        );
        let candidate_name = sanitize(if candidate.candidate_id.trim().is_empty() {
            "candidate"
        } else {
            &candidate.candidate_id
        });
        let tag = candidate_output_category(candidate);
        let output_category = batch_category(settings, &tag, crate::output_plan::victims(candidate));
        let base_identifier = if settings.batch_short_names {
            let tick = candidate.point_of_kill_ticks.first().copied().unwrap_or(candidate.clip_start_tick);
            crate::output_plan::short_name(&tag, tick, &recording_key)
        } else {
            format!(
                "{demo_name}__{candidate_name}__t{start_tick}-{end_tick}__k{}",
                recording_key_token(&recording_key)
            )
        };
        let recording_identifier = unique_recording_identifier(
            &settings.recording_output_directory,
            &output_category,
            &base_identifier,
            encoded,
            extension,
            &reserved_identifiers,
        )?;
        reserved_identifiers.insert(recording_identifier.clone());
        let config_base = format!(
            "{:03}_{}_t{}-{}",
            order, candidate_name, candidate.clip_start_tick, candidate.clip_end_tick
        );
        let capture_base = image_sequence::capture_base(session_name, order);
        let (working_path, final_output_path, frames_path, audio_path) = if encoded {
            // HLAE writes into a short private folder. The descriptive output
            // name is applied only when the completed file is moved out.
            let working = session.join("working").join(format!("{order:03}"));
            let final_path = settings
                .recording_output_directory
                .join("Videos")
                .join(&output_category)
                .join(format!("{recording_identifier}.{extension}"));
            fs::create_dir_all(&working)?;
            (Some(working), final_path, None, None)
        } else {
            let sequence = settings
                .recording_output_directory
                .join("Image Sequences")
                .join(&output_category)
                .join(&recording_identifier);
            let frames = sequence.join("Frames");
            let audio = sequence.join("Audio");
            (None, sequence, Some(frames), Some(audio))
        };
        clips.push(PreparedClip {
            order,
            candidate: candidate.clone(),
            start_tick,
            end_tick,
            config_base,
            capture_base,
            recording_key,
            demo_signature,
            recording_identifier,
            working_path,
            final_output_path,
            frames_path,
            audio_path,
            replace_existing,
        });
    }
    Ok(clips)
}

fn unique_recording_identifier(
    root: &Path,
    output_category: &str,
    base: &str,
    encoded: bool,
    extension: &str,
    reserved: &HashSet<String>,
) -> Result<String> {
    for suffix in 1usize..=100_000 {
        let candidate = if suffix == 1 {
            base.to_owned()
        } else {
            format!("{base}_{suffix}")
        };
        let final_path = if encoded {
            root.join("Videos")
                .join(output_category)
                .join(format!("{candidate}.{extension}"))
        } else {
            root.join("Image Sequences").join(output_category).join(&candidate)
        };
        if reserved.contains(&candidate) { continue; }
        match final_path.symlink_metadata() {
            Ok(_) => continue,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(candidate),
            Err(error) => return Err(error).context("cannot check batch output path"),
        }
    }
    bail!("too many collisions for {base}")
}

fn write_recording_manifest(
    session: &Path,
    clips: &[PreparedClip],
    settings: &AppSettings,
    game: &Path,
    batch_status: &str,
    error: Option<&str>,
) -> Result<()> {
    let clip_records = clips
        .iter()
        .map(|clip| {
            json!({
                "order": clip.order,
                "source_demo": clip.candidate.source_demo,
                "candidate_id": clip.candidate.candidate_id,
                "recording_key": clip.recording_key,
                "demo_content_signature": clip.demo_signature,
                "start_tick": clip.start_tick,
                "end_tick": clip.end_tick,
                "candidate_clip_start_tick": clip.candidate.clip_start_tick,
                "candidate_clip_end_tick": clip.candidate.clip_end_tick,
                "attacker_user_id": clip.candidate.attacker_user_id,
                "recording_identifier": clip.recording_identifier,
                "expected_output_path": clip.final_output_path,
                "working_path": clip.working_path,
                "frames_path": clip.frames_path,
                "audio_path": clip.audio_path,
                "native_capture_base": clip.capture_base,
                "replace_existing": clip.replace_existing,
                "status": "Pending",
                "actual_output_path": null,
                "output_fingerprint": null,
                "error": null,
            })
        })
        .collect::<Vec<_>>();
    let manifest = json!({
        "format": "tf2-hlae-recording-queue",
        "version": 9,
        "image_completion_version": settings.recording_format.contains("Image").then_some(image_sequence::VERSION),
        "batch_status": batch_status,
        "batch_error": error,
        "offline_only": true,
        "output_format": settings.recording_format,
        "batch_launch_options": settings.batch_launch_options,
        "batch_group_victims": settings.batch_group_victims,
        "batch_short_names": settings.batch_short_names,
        "ffmpeg_executable": settings.ffmpeg_executable,
        "game_directory": game,
        "encoding": mp4_encoding_manifest(settings),
        "avi_encoding": avi_encoding_manifest(settings),
        "dnxhr_encoding": dnxhr_encoding_manifest(settings),
        "fps": settings.capture_fps,
        "jpg_quality": settings.jpg_quality,
        "lead_in_seconds": settings.lead_seconds,
        "outro_seconds": settings.outro_seconds,
        "updated_utc": Utc::now().to_rfc3339(),
        "clips": clip_records,
    });
    write_json_atomic(&session.join("recording_manifest.json"), &manifest)?;
    write_json_atomic(&session.join("recording_queue.json"), &manifest)
}

fn update_recording_manifest(
    session: &Path,
    config_base: Option<&str>,
    status: &str,
    output: Option<&Path>,
    fingerprint: Option<&str>,
    error: Option<&str>,
) {
    for name in ["recording_manifest.json", "recording_queue.json"] {
        let path = session.join(name);
        let Ok(bytes) = read_file_bounded(&path, MAX_RECOVERY_MANIFEST_BYTES) else {
            continue;
        };
        let Ok(mut root) = serde_json::from_slice::<serde_json::Value>(&bytes) else {
            continue;
        };
        root["updated_utc"] = json!(Utc::now().to_rfc3339());
        if let Some(config_base) = config_base {
            if let Some(clips) = root.get_mut("clips").and_then(|value| value.as_array_mut()) {
                if let Some(record) = clips.iter_mut().find(|record| {
                    record
                        .get("native_capture_base")
                        .and_then(|value| value.as_str())
                        .is_some_and(|value| value == config_base)
                        || record
                            .get("recording_identifier")
                            .and_then(|value| value.as_str())
                            .is_some_and(|value| value == config_base)
                        || record
                            .get("candidate_id")
                            .and_then(|value| value.as_str())
                            .is_some_and(|value| value == config_base)
                }) {
                    record["status"] = json!(status);
                    if let Some(output) = output {
                        record["actual_output_path"] = json!(output);
                    }
                    if let Some(fingerprint) = fingerprint {
                        record["output_fingerprint"] = json!(fingerprint);
                    }
                    if let Some(error) = error {
                        record["error"] = json!(error);
                    }
                }
            }
        } else {
            root["batch_status"] = json!(status);
            if let Some(error) = error {
                root["batch_error"] = json!(error);
            }
        }
        let _ = write_json_atomic(&path, &root);
    }
}

fn write_json_atomic(path: &Path, value: &serde_json::Value) -> Result<()> {
    let temporary = path.with_extension("json.tmp");
    fs::write(&temporary, serde_json::to_vec_pretty(value)?)?;
    if let Err(error) = fs::rename(&temporary, path) {
        if path.exists() {
            fs::remove_file(path)?;
            fs::rename(temporary, path)?;
        } else {
            return Err(error.into());
        }
    }
    Ok(())
}

fn finalize_recording_session(
    child: &mut std::process::Child,
    tf_process_name: &str,
    recording_log: &Path,
    game: &Path,
    session: &Path,
    clips: &[PreparedClip],
    settings: &AppSettings,
    progress: Option<&RecordingProgressSink>,
    diagnostic_log: &Path,
) -> (usize, usize) {
    update_recording_manifest(session, None, "Running", None, None, None);
    let start_deadline = Instant::now() + Duration::from_secs(120);
    let mut tf2_started = false;
    let mut query_warning_logged = false;
    while Instant::now() < start_deadline {
        match windows_process_state(tf_process_name) {
            Some(true) => {
                tf2_started = true;
                break;
            }
            Some(false) => {}
            None => {
                if !query_warning_logged {
                    log_recording_diagnostic(diagnostic_log, "WARNING: Windows process query failed while waiting for TF2; monitoring will retry");
                    query_warning_logged = true;
                }
            }
        }
        if child.try_wait().ok().flatten().is_some() {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let mut completed = HashSet::new();
    let mut failed = HashSet::new();
    let mut processed_lines = 0usize;
    let mut marker_state = RecordingMarkerState::default();
    let mut absent_confirmations = 0u8;
    let mut batch_finished_at = None;
    let mut last_marker_progress = Instant::now();
    let mut last_marker_count = 0usize;
    let mut stalled_recording = false;
    if !tf2_started {
        log_recording_diagnostic(
            diagnostic_log,
            "ERROR: TF2 did not start within the launch window or HLAE exited before TF2 started",
        );
    } else {
        loop {
            process_recording_markers(
                recording_log,
                &mut processed_lines,
                clips,
                game,
                session,
                settings,
                progress,
                diagnostic_log,
                &mut completed,
                &mut failed,
                &mut marker_state,
            );
            if marker_state.finalized_markers != last_marker_count {
                last_marker_count = marker_state.finalized_markers;
                last_marker_progress = Instant::now();
            }
            if marker_state.batch_finished && batch_finished_at.is_none() {
                batch_finished_at = Some(Instant::now());
                log_recording_diagnostic(
                    diagnostic_log,
                    "TF2 reported that the complete recording batch finished",
                );
            }

            match windows_process_state(tf_process_name) {
                Some(true) => absent_confirmations = 0,
                Some(false) => absent_confirmations = absent_confirmations.saturating_add(1),
                None => {
                    absent_confirmations = 0;
                    if !query_warning_logged {
                        log_recording_diagnostic(diagnostic_log, "WARNING: Windows process query failed during recording; the session remains active while monitoring retries");
                        query_warning_logged = true;
                    }
                }
            }
            if absent_confirmations >= TF2_ABSENT_CONFIRMATIONS {
                log_recording_diagnostic(
                    diagnostic_log,
                    format!("TF2 exit confirmed after {TF2_ABSENT_CONFIRMATIONS} consecutive successful absence checks"),
                );
                break;
            }

            if cooperative_stop::requested(session) {
                // The queued start runs quit only after the normal stop and flush.
                // Never escalate a cooperative stop into a process kill.
                thread::sleep(Duration::from_millis(250));
                continue;
            }
            if batch_finished_at
                .is_some_and(|finished| finished.elapsed() >= Duration::from_secs(5))
            {
                log_recording_diagnostic(diagnostic_log, "WARNING: TF2 remained open after the final batch marker; requesting bounded shutdown");
                if let Err(error) = stop_windows_process(tf_process_name) {
                    log_recording_diagnostic(
                        diagnostic_log,
                        format!("ERROR: could not stop TF2 after batch completion: {error}"),
                    );
                }
                batch_finished_at = None;
            } else if last_marker_progress.elapsed() >= Duration::from_secs(45 * 60) {
                log_recording_diagnostic(diagnostic_log, "ERROR: no recording marker was produced for 45 minutes; stopping the stalled offline recording session");
                if let Err(error) = stop_windows_process(tf_process_name) {
                    log_recording_diagnostic(
                        diagnostic_log,
                        format!("ERROR: could not stop stalled TF2 session: {error}"),
                    );
                }
                stalled_recording = true;
                break;
            }
            thread::sleep(Duration::from_millis(250));
        }
    }
    process_recording_markers(
        recording_log,
        &mut processed_lines,
        clips,
        game,
        session,
        settings,
        progress,
        diagnostic_log,
        &mut completed,
        &mut failed,
        &mut marker_state,
    );
    let interrupted = !marker_state.batch_finished || stalled_recording;
    if interrupted {
        if let Some(sink) = progress {
            sink(RecordingProgress::Status(
                "TF2 closed early — consolidating completed recordings".into(),
            ));
        }
        log_recording_diagnostic(
            diagnostic_log,
            "TF2 closed before the final batch marker; waiting for HLAE to flush before consolidating completed captures",
        );
    }
    let stopping = cooperative_stop::requested(session);
    if stopping {
        // Allow launcher shutdown without a termination fallback on the user stop path.
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(100));
        }
    } else {
        wait_for_hlae_shutdown(child, diagnostic_log);
    }
    for clip in clips {
        if !completed.contains(&clip.config_base) && !failed.contains(&clip.config_base) {
            if settings.recording_format.contains("Image") {
                mark_unfinished_clip(
                    clip, session, diagnostic_log, "RecoveryPending",
                    "no confirmed image completion; source media retained for salvage", &mut failed,
                );
            } else if stopping {
                mark_unfinished_clip(
                    clip, session, diagnostic_log, "Interrupted",
                    "stop requested before finalization evidence. Retained for manual review", &mut failed,
                );
            } else if capture_artifacts_exist(clip, game, settings) {
                if let Some(sink) = progress {
                    sink(RecordingProgress::Status(format!(
                        "Consolidating recorded candidate {} / {}: {}",
                        clip.order,
                        clips.len(),
                        clip.candidate.candidate_id
                    )));
                }
                finalize_one_clip(
                    clip,
                    game,
                    session,
                    settings,
                    progress,
                    diagnostic_log,
                    &mut completed,
                    &mut failed,
                );
            } else {
                let status = if interrupted { "Interrupted" } else { "Failed" };
                let error = if interrupted {
                    "recording ended before this clip produced capture artifacts"
                } else {
                    "recording batch finished but this clip produced no capture artifacts"
                };
                mark_unfinished_clip(clip, session, diagnostic_log, status, error, &mut failed);
            }
        }
    }
    let batch_status = if interrupted {
        "Interrupted"
    } else if failed.is_empty() {
        "Completed"
    } else if completed.is_empty() {
        "Failed"
    } else {
        "CompletedWithErrors"
    };
    let batch_error = interrupted
        .then_some("TF2 closed before the final batch marker; completed clips were preserved");
    update_recording_manifest(session, None, batch_status, None, None, batch_error);
    (completed.len(), failed.len())
}

fn process_recording_markers(
    log_path: &Path,
    processed_lines: &mut usize,
    clips: &[PreparedClip],
    game: &Path,
    session: &Path,
    settings: &AppSettings,
    progress: Option<&RecordingProgressSink>,
    diagnostic_log: &Path,
    completed: &mut HashSet<String>,
    failed: &mut HashSet<String>,
    marker_state: &mut RecordingMarkerState,
) {
    if settings.recording_format.contains("Image") {
        let Ok(evidence) = image_sequence::CompletionLog::read(log_path) else {
            return;
        };
        marker_state.batch_finished |= evidence.batch_finished;
        marker_state.finalized_markers = marker_state.finalized_markers.max(evidence.finished.len());
        for clip in clips {
            if evidence.started.contains(&clip.capture_base)
                && marker_state.started_clips.insert(clip.config_base.clone())
            {
                if let Some(sink) = progress {
                    sink(RecordingProgress::ClipStarted {
                        candidate_id: clip.candidate.candidate_id.clone(),
                        current: marker_state.started_clips.len(),
                        total: clips.len(),
                    });
                }
            }
            if evidence.finished.contains(&clip.capture_base) {
                finalize_one_clip(
                    clip, game, session, settings, progress, diagnostic_log, completed, failed,
                );
            }
        }
        return;
    }
    let Ok(text) = fs::read_to_string(log_path) else {
        return;
    };
    let lines = text.lines().collect::<Vec<_>>();
    if *processed_lines > lines.len() {
        *processed_lines = 0;
    }
    for line in &lines[*processed_lines..] {
        if line.contains("TF2FRAG_BATCH_FINISHED") {
            marker_state.batch_finished = true;
        }
        if let Some(marker) = line
            .split("TF2FRAG_RECORD_START ")
            .nth(1)
            .and_then(|value| value.split_whitespace().next())
        {
            let newly_started = marker_state.started_clips.insert(marker.to_owned());
            if newly_started {
                if let (Some(clip), Some(sink)) = (
                clips.iter().find(|clip| clip.config_base == marker),
                progress,
                ) {
                    sink(RecordingProgress::ClipStarted {
                        candidate_id: clip.candidate.candidate_id.clone(),
                        current: marker_state.started_clips.len(),
                        total: clips.len(),
                    });
                }
            }
        }
        let Some(marker) = line
            .split("TF2FRAG_RECORD_FINALIZED ")
            .nth(1)
            .and_then(|value| value.split_whitespace().next())
        else {
            continue;
        };
        marker_state.finalized_markers = marker_state.finalized_markers.saturating_add(1);
        if let Some(clip) = clips.iter().find(|clip| clip.config_base == marker) {
            finalize_one_clip(
                clip,
                game,
                session,
                settings,
                progress,
                diagnostic_log,
                completed,
                failed,
            );
        }
    }
    *processed_lines = lines.len();
}

fn is_image_capture_file(path: &Path, capture_base: &str) -> bool {
    !capture_base.trim().is_empty()
        && path.file_name().and_then(|name| name.to_str())
            .is_some_and(|name| name.starts_with(capture_base))
        && path.extension().and_then(|extension| extension.to_str())
            .is_some_and(|extension| {
                matches!(extension.to_ascii_lowercase().as_str(), "tga" | "jpg" | "jpeg" | "wav")
            })
        && fs::symlink_metadata(path)
            .is_ok_and(|metadata| metadata.is_file() && metadata.len() > 0)
}

fn capture_artifacts_exist(clip: &PreparedClip, game: &Path, settings: &AppSettings) -> bool {
    if settings.recording_format.contains("Image") {
        return fs::read_dir(game)
            .ok()
            .into_iter()
            .flatten()
            .filter_map(|entry| entry.ok())
            .any(|entry| is_image_capture_file(&entry.path(), &clip.capture_base));
    }
    let Some(working) = &clip.working_path else {
        return false;
    };
    let media_name = encoded_media_name(settings);
    let take = find_encoded_take_directory(working, media_name);
    [take.join(media_name), take.join("audio.wav")]
        .iter()
        .any(|path| fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0))
}

fn mark_unfinished_clip(
    clip: &PreparedClip,
    session: &Path,
    diagnostic_log: &Path,
    status: &str,
    error: &str,
    failed: &mut HashSet<String>,
) {
    failed.insert(clip.config_base.clone());
    update_recording_manifest(
        session,
        Some(&clip.recording_identifier),
        status,
        None,
        None,
        Some(error),
    );
    log_recording_diagnostic(
        diagnostic_log,
        format!("{status}: {}: {error}", clip.candidate.candidate_id),
    );
    log_recording_finalize(
        session,
        format!("{status}: {}: {error}", clip.candidate.candidate_id),
    );
}

fn wait_for_hlae_shutdown(child: &mut std::process::Child, diagnostic_log: &Path) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while Instant::now() < deadline {
        match child.try_wait() {
            Ok(Some(status)) => {
                log_recording_diagnostic(
                    diagnostic_log,
                    format!("HLAE process exited with status {status}"),
                );
                return;
            }
            Ok(None) => thread::sleep(Duration::from_millis(100)),
            Err(error) => {
                log_recording_diagnostic(
                    diagnostic_log,
                    format!("ERROR: could not query HLAE process: {error}"),
                );
                return;
            }
        }
    }
    log_recording_diagnostic(
        diagnostic_log,
        "WARNING: HLAE remained open after TF2 closed; terminating the launcher process",
    );
    if let Err(error) = child.kill() {
        log_recording_diagnostic(
            diagnostic_log,
            format!("ERROR: could not terminate HLAE: {error}"),
        );
        return;
    }
    match child.wait() {
        Ok(status) => log_recording_diagnostic(
            diagnostic_log,
            format!("HLAE process terminated with status {status}"),
        ),
        Err(error) => log_recording_diagnostic(
            diagnostic_log,
            format!("ERROR: could not reap HLAE process: {error}"),
        ),
    }
}

fn finalize_one_clip(
    clip: &PreparedClip,
    game: &Path,
    session: &Path,
    settings: &AppSettings,
    progress: Option<&RecordingProgressSink>,
    diagnostic_log: &Path,
    completed: &mut HashSet<String>,
    failed: &mut HashSet<String>,
) {
    if completed.contains(&clip.config_base) || failed.contains(&clip.config_base) {
        return;
    }
    update_recording_manifest(
        session,
        Some(&clip.recording_identifier),
        "Finalizing",
        None,
        None,
        None,
    );
    let result = if settings.recording_format.contains("Image") {
        // The image monitor only calls this branch with session-scoped finish evidence.
        image_sequence::publish(clip, game, session, settings, true)
            .map(|_| clip.final_output_path.clone())
    } else {
        finalize_encoded_video(clip, settings, diagnostic_log)
    };
    match result {
        Ok(output) => {
            let fingerprint = output_fingerprint(&output).unwrap_or_default();
            let mut index = RecordingIndex::load();
            let replaced_outputs = if clip.replace_existing {
                index.existing_outputs(&clip.candidate)
            } else {
                Vec::new()
            };
            if let Err(error) = index.register_with_fingerprint(
                &clip.candidate,
                output.clone(),
                Some(fingerprint.clone()),
            ) {
                failed.insert(clip.config_base.clone());
                update_recording_manifest(
                    session,
                    Some(&clip.recording_identifier),
                    "Failed",
                    None,
                    None,
                    Some(&error.to_string()),
                );
                log_recording_diagnostic(
                    diagnostic_log,
                    format!(
                        "ERROR: {} was finalized but could not be indexed: {error}",
                        clip.candidate.candidate_id
                    ),
                );
                return;
            }
            let mut removed = 0usize;
            for previous in replaced_outputs {
                if previous == output {
                    continue;
                }
                match remove_replaced_recording_output(&previous) {
                    Ok(true) => {
                        removed += 1;
                        log_recording_diagnostic(diagnostic_log, format!("Removed superseded recording output: {}", previous.display()));
                    }
                    Ok(false) => {}
                    Err(error) => log_recording_diagnostic(diagnostic_log, format!("WARNING: replacement is indexed, but the old output could not be removed ({}): {error}", previous.display())),
                }
            }
            completed.insert(clip.config_base.clone());
            update_recording_manifest(
                session,
                Some(&clip.recording_identifier),
                "Completed",
                Some(&output),
                Some(&fingerprint),
                None,
            );
            let replacement_note = (removed > 0)
                .then(|| format!("; replaced {removed} previous output(s)"))
                .unwrap_or_default();
            log_recording_diagnostic(
                diagnostic_log,
                format!(
                    "Completed {} -> {}{replacement_note}",
                    clip.candidate.candidate_id,
                    output.display()
                ),
            );
            log_recording_finalize(
                session,
                format!(
                    "COMPLETED {} -> {}{replacement_note}",
                    clip.candidate.candidate_id,
                    output.display()
                ),
            );
            if let Some(sink) = progress {
                sink(RecordingProgress::ClipCompleted {
                    candidate_id: clip.candidate.candidate_id.clone(),
                    output_path: output,
                });
            }
        }
        Err(error) => {
            failed.insert(clip.config_base.clone());
            update_recording_manifest(
                session,
                Some(&clip.recording_identifier),
                "Failed",
                None,
                None,
                Some(&error.to_string()),
            );
            log_recording_diagnostic(
                diagnostic_log,
                format!(
                    "ERROR: failed to finalize {}: {error}",
                    clip.candidate.candidate_id
                ),
            );
            log_recording_finalize(
                session,
                format!("FAILED {}: {error}", clip.candidate.candidate_id),
            );
        }
    }
}

fn remove_replaced_recording_output(path: &Path) -> Result<bool> {
    if !path.exists() {
        return Ok(false);
    }
    let parent = path.parent().map(Path::to_path_buf);
    if path.is_dir() {
        fs::remove_dir_all(path)?;
    } else {
        fs::remove_file(path)?;
    }
    if let Some(parent) = parent.filter(|parent| {
        !parent
            .file_name()
            .and_then(|name| name.to_str())
            .is_some_and(|name| matches!(name, "Videos" | "Image Sequences"))
    }) {
        if parent.is_dir() && fs::read_dir(&parent)?.next().is_none() {
            fs::remove_dir(parent)?;
        }
    }
    Ok(true)
}

fn finalize_image_sequence(clip: &PreparedClip, game: &Path) -> Result<PathBuf> {
    let frames = clip
        .frames_path
        .as_ref()
        .context("image sequence has no Frames directory")?;
    let audio = clip
        .audio_path
        .as_ref()
        .context("image sequence has no Audio directory")?;
    let already_moved_frames = output_still_exists(frames);
    let deadline = Instant::now() + Duration::from_secs(15);
    let mut sources = Vec::new();
    while Instant::now() < deadline {
        sources = fs::read_dir(game)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| is_image_capture_file(path, &clip.capture_base))
            .collect();
        if !sources.is_empty() {
            break;
        }
        thread::sleep(Duration::from_millis(250));
    }
    let has_frame = already_moved_frames
        || sources.iter().any(|source| {
            !source
                .extension()
                .and_then(|value| value.to_str())
                .is_some_and(|extension| extension.eq_ignore_ascii_case("wav"))
        });
    if !has_frame {
        bail!(
            "TF2 produced no non-empty TGA/JPG frames for {}",
            clip.candidate.candidate_id
        );
    }
    let mut frame_count = if already_moved_frames { 1 } else { 0 };
    for source in sources {
        let name = source
            .file_name()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let suffix = name.strip_prefix(&clip.capture_base).unwrap_or(name);
        let extension = source
            .extension()
            .and_then(|value| value.to_str())
            .unwrap_or_default();
        let destination = if extension.eq_ignore_ascii_case("wav") {
            audio.join(format!("{}.wav", clip.recording_identifier))
        } else {
            frame_count += 1;
            frames.join(format!("frame{suffix}"))
        };
        move_file(&source, &destination)?;
    }
    if frame_count == 0 || !output_still_exists(frames) {
        bail!(
            "TF2 produced no non-empty TGA/JPG frames for {}",
            clip.candidate.candidate_id
        );
    }
    Ok(frames.parent().unwrap_or(frames).to_path_buf())
}

fn finalize_encoded_video(
    clip: &PreparedClip,
    settings: &AppSettings,
    diagnostic_log: &Path,
) -> Result<PathBuf> {
    let working = clip
        .working_path
        .as_ref()
        .context("encoded recording has no working directory")?;
    let media_name = encoded_media_name(settings);
    let take = wait_for_encoded_take_directory(working, media_name, Duration::from_secs(20))?;
    let video = take.join(media_name);
    let audio = take.join("audio.wav");
    wait_for_stable_file(&video, Duration::from_secs(20))?;
    wait_for_stable_file(&audio, Duration::from_secs(20))?;
    let muxing = take.join(encoded_muxing_name(settings));
    let mut command = Command::new(&settings.ffmpeg_executable);
    command
        .args(["-y", "-v", "error", "-i"])
        .arg(&video)
        .arg("-i")
        .arg(&audio)
        .args(["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"]);
    if settings.recording_format.contains("AVI") || settings.recording_format == "MOV - DNxHR" {
        command.args(["-c:a", "pcm_s16le", "-shortest"]);
    } else {
        let audio_bitrate = format!("{}k", settings.mp4_audio_bitrate_kbps);
        command
            .args(["-c:a", "aac", "-b:a"])
            .arg(audio_bitrate)
            .args(["-movflags", "+faststart", "-shortest"]);
    }
    command
        .arg(&muxing)
        .stdout(Stdio::null())
        .stderr(Stdio::piped());
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    log_recording_diagnostic(
        diagnostic_log,
        format!("[Recording] Final FFmpeg mux command: {command:?}"),
    );
    let output = command.output()?;
    if !output.status.success() {
        bail!(
            "FFmpeg audio mux failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        );
    }
    wait_for_stable_file(&muxing, Duration::from_secs(20))?;
    move_encoded_recording(&muxing, &clip.final_output_path)?;
    let _ = fs::remove_file(&video);
    let _ = fs::remove_file(&audio);
    remove_empty_tree(working);
    if !output_still_exists(&clip.final_output_path) {
        bail!("the finalized video is missing or empty");
    }
    Ok(clip.final_output_path.clone())
}

fn finalize_manual_outputs(
    working: &Path,
    output_directory: &Path,
    recording_identifier: &str,
    settings: &AppSettings,
    diagnostic_log: &Path,
) -> Result<Vec<PathBuf>> {
    if !working.is_dir() {
        return Ok(Vec::new());
    }
    fs::create_dir_all(output_directory)?;
    if settings.recording_format.contains("Image") {
        let mut sources = fs::read_dir(working)?
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_file())
            .collect::<Vec<_>>();
        sources.sort();
        if sources.is_empty() {
            remove_empty_tree(working);
            return Ok(Vec::new());
        }
        let sequence = unique_manual_output_path(
            output_directory,
            &format!("{recording_identifier}__image_sequence"),
            None,
        );
        fs::create_dir_all(&sequence)?;
        for source in sources {
            let Some(name) = source.file_name() else { continue };
            move_file(&source, &sequence.join(name))?;
        }
        remove_empty_tree(working);
        return Ok(vec![sequence]);
    }

    let media_name = encoded_media_name(settings);
    let mut takes = fs::read_dir(working)?
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|name| name.to_str())
                    .is_some_and(|name| name.starts_with("take"))
                && path.join(media_name).is_file()
        })
        .collect::<Vec<_>>();
    if working.join(media_name).is_file() {
        takes.push(working.to_owned());
    }
    takes.sort();
    takes.dedup();
    if takes.is_empty() {
        remove_empty_tree(working);
        return Ok(Vec::new());
    }

    let extension = encoded_extension(settings);
    let multiple = takes.len() > 1;
    let mut finalized = Vec::with_capacity(takes.len());
    for (index, take) in takes.iter().enumerate() {
        let video = take.join(media_name);
        let audio = take.join("audio.wav");
        wait_for_stable_file(&video, Duration::from_secs(20))?;
        wait_for_stable_file(&audio, Duration::from_secs(20))?;
        let muxing = take.join(encoded_muxing_name(settings));
        let mut command = Command::new(&settings.ffmpeg_executable);
        command
            .args(["-y", "-v", "error", "-i"])
            .arg(&video)
            .arg("-i")
            .arg(&audio)
            .args(["-map", "0:v:0", "-map", "1:a:0", "-c:v", "copy"]);
        if settings.recording_format.contains("AVI")
            || settings.recording_format == "MOV - DNxHR"
        {
            command.args(["-c:a", "pcm_s16le", "-shortest"]);
        } else {
            let audio_bitrate = format!("{}k", settings.mp4_audio_bitrate_kbps);
            command
                .args(["-c:a", "aac", "-b:a"])
                .arg(audio_bitrate)
                .args(["-movflags", "+faststart", "-shortest"]);
        }
        command
            .arg(&muxing)
            .stdout(Stdio::null())
            .stderr(Stdio::piped());
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            command.creation_flags(CREATE_NO_WINDOW);
        }
        log_recording_diagnostic(
            diagnostic_log,
            format!("[Manual Recording] Final FFmpeg mux command: {command:?}"),
        );
        let output = command.output()?;
        if !output.status.success() {
            bail!(
                "FFmpeg audio mux failed for manual take {}: {}",
                index + 1,
                String::from_utf8_lossy(&output.stderr).trim()
            );
        }
        wait_for_stable_file(&muxing, Duration::from_secs(20))?;
        let stem = if multiple {
            format!("{recording_identifier}__take_{:02}", index + 1)
        } else {
            recording_identifier.to_owned()
        };
        let destination = unique_manual_output_path(output_directory, &stem, Some(extension));
        move_file(&muxing, &destination)?;
        let _ = fs::remove_file(&video);
        let _ = fs::remove_file(&audio);
        finalized.push(destination);
    }
    remove_empty_tree(working);
    Ok(finalized)
}

fn unique_manual_output_path(directory: &Path, stem: &str, extension: Option<&str>) -> PathBuf {
    for suffix in 1usize.. {
        let name = if suffix == 1 {
            stem.to_owned()
        } else {
            format!("{stem}_{suffix}")
        };
        let path = match extension {
            Some(extension) => directory.join(format!("{name}.{extension}")),
            None => directory.join(name),
        };
        if !path.exists() {
            return path;
        }
    }
    unreachable!("manual output suffix loop is unbounded")
}

fn find_encoded_take_directory(working: &Path, media_name: &str) -> PathBuf {
    if working.join(media_name).is_file() {
        return working.to_path_buf();
    }
    let mut takes = fs::read_dir(working)
        .ok()
        .into_iter()
        .flatten()
        .filter_map(|entry| entry.ok().map(|entry| entry.path()))
        .filter(|path| {
            path.is_dir()
                && path
                    .file_name()
                    .and_then(|value| value.to_str())
                    .is_some_and(|value| value.starts_with("take"))
        })
        .collect::<Vec<_>>();
    takes.sort();
    takes
        .into_iter()
        .find(|path| path.join(media_name).is_file())
        .unwrap_or_else(|| working.to_path_buf())
}

fn wait_for_encoded_take_directory(
    working: &Path,
    media_name: &str,
    timeout: Duration,
) -> Result<PathBuf> {
    let deadline = Instant::now() + timeout;
    while Instant::now() < deadline {
        let take = find_encoded_take_directory(working, media_name);
        if take.join(media_name).is_file() {
            return Ok(take);
        }
        thread::sleep(Duration::from_millis(250));
    }
    bail!("HLAE produced no encoded video in {}", working.display())
}

fn wait_for_stable_file(path: &Path, timeout: Duration) -> Result<u64> {
    let deadline = Instant::now() + timeout;
    let mut previous = 0u64;
    let mut stable = 0u8;
    while Instant::now() < deadline {
        let size = fs::metadata(path)
            .map(|metadata| metadata.len())
            .unwrap_or_default();
        if size > 0 && size == previous {
            stable += 1;
            if stable >= 3 {
                return Ok(size);
            }
        } else {
            stable = 0;
        }
        previous = size;
        thread::sleep(Duration::from_millis(250));
    }
    bail!("output did not become stable: {}", path.display())
}

fn move_encoded_recording(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(_) => copy_encoded_recording(source, destination, |from, to| fs::copy(from, to)),
    }
}

fn copy_encoded_recording(
    source: &Path,
    destination: &Path,
    copy: impl FnOnce(&Path, &Path) -> io::Result<u64>,
) -> Result<()> {
    let parent = destination
        .parent()
        .context("encoded recording output has no parent directory")?;
    let process_id = std::process::id();
    let nonce = Utc::now().timestamp_nanos_opt().unwrap_or_default();
    let staging = (0u32..)
        .find_map(|attempt| {
            let path = parent.join(format!(".tf2tk-{process_id}-{nonce:x}-{attempt}"));
            match fs::create_dir(&path) {
                Ok(()) => Some(Ok(path)),
                Err(error) if error.kind() == io::ErrorKind::AlreadyExists => None,
                Err(error) => Some(Err(error)),
            }
        })
        .context("could not allocate an encoded recording transfer directory")??;
    let _cleanup = TemporaryPathGuard::new(vec![staging.clone()]);
    let partial = staging.join("video.part");

    // Recovery recognizes the final path by its presence. Publish only after
    // the copy is complete, using a rename within the destination volume.
    copy(source, &partial)?;
    OpenOptions::new().write(true).open(&partial)?.sync_all()?;
    fs::rename(&partial, destination)?;
    fs::remove_file(source)?;
    Ok(())
}

fn move_file(source: &Path, destination: &Path) -> Result<()> {
    if let Some(parent) = destination.parent() {
        fs::create_dir_all(parent)?;
    }
    match fs::rename(source, destination) {
        Ok(()) => Ok(()),
        Err(_) => {
            fs::copy(source, destination)?;
            fs::remove_file(source)?;
            Ok(())
        }
    }
}

fn remove_empty_tree(root: &Path) {
    if let Ok(entries) = fs::read_dir(root) {
        for path in entries
            .filter_map(|entry| entry.ok().map(|entry| entry.path()))
            .filter(|path| path.is_dir())
        {
            remove_empty_tree(&path);
        }
    }
    let _ = fs::remove_dir(root);
}

fn recording_start_cfg(clip: &PreparedClip, settings: &AppSettings) -> String {
    let fps = settings.capture_fps;
    if settings.recording_format.starts_with("TGA") {
        format!("echo TF2FRAG_IMAGE_START_{}; {}; host_framerate {fps}; startmovie {} raw; hideconsole\n", clip.capture_base, clean_capture_screen_commands(), clip.capture_base)
    } else if settings.recording_format.starts_with("JPG") {
        format!("echo TF2FRAG_IMAGE_START_{}; {}; jpeg_quality {}; host_framerate {fps}; startmovie {} jpeg; hideconsole\n", clip.capture_base, clean_capture_screen_commands(), settings.jpg_quality, clip.capture_base)
    } else {
        let output = clip
            .working_path
            .as_ref()
            .expect("encoded clip has a working path")
            .display()
            .to_string()
            .replace('\\', "/");
        let preset = recording_stream_preset(settings);
        format!("echo TF2FRAG_RECORD_START {}; {}; host_framerate {fps}; mirv_streams record fps {fps}; mirv_streams record screen enabled 1; mirv_streams record screen settings {preset}; mirv_streams record name \"{output}\"; mirv_streams record start; hideconsole\n", clip.config_base, clean_capture_screen_commands())
    }
}

fn recording_stream_preset(settings: &AppSettings) -> &'static str {
    if settings.recording_format.contains("Lossless") {
        "afxFfmpegLosslessBest"
    } else if settings.recording_format.contains("AVI") {
        if effective_avi_encoding(settings)
            .ok()
            .flatten()
            .is_some_and(|encoding| encoding.custom_hlae_preset)
        {
            "tf2FragAvi"
        } else {
            "afxFfmpegRaw"
        }
    } else if settings.recording_format == "MOV - DNxHR" {
        "tf2FragDnxhr"
    } else if effective_mp4_encoding(settings)
        .ok()
        .flatten()
        .is_some_and(|encoding| encoding.custom_hlae_preset)
    {
        "tf2FragMp4"
    } else {
        "afxFfmpeg"
    }
}

fn manual_recording_start_cfg(settings: &AppSettings, output_path: &Path) -> String {
    let fps = settings.capture_fps;
    let output = output_path.display().to_string().replace('\\', "/");
    if settings.recording_format.starts_with("TGA") {
        format!(
            "echo TF2FRAG_MANUAL_RECORD_START; {}; host_framerate {fps}; startmovie \"{output}/capture\" raw; hideconsole\n",
            clean_capture_screen_commands()
        )
    } else if settings.recording_format.starts_with("JPG") {
        format!(
            "echo TF2FRAG_MANUAL_RECORD_START; {}; jpeg_quality {}; host_framerate {fps}; startmovie \"{output}/capture\" jpeg; hideconsole\n",
            clean_capture_screen_commands(),
            settings.jpg_quality
        )
    } else {
        let preset = recording_stream_preset(settings);
        format!(
            "echo TF2FRAG_MANUAL_RECORD_START; {}; host_framerate {fps}; mirv_streams record fps {fps}; mirv_streams record screen enabled 1; mirv_streams record screen settings {preset}; mirv_streams record name \"{output}\"; mirv_streams record start; hideconsole\n",
            clean_capture_screen_commands()
        )
    }
}

fn manual_recording_stop_cfg(settings: &AppSettings) -> String {
    let stop = if settings.recording_format.contains("Image") {
        "endmovie"
    } else {
        "mirv_streams record end"
    };
    format!("echo TF2FRAG_MANUAL_RECORD_END; {stop}; host_framerate 0\n")
}

fn recording_stop_cfg(settings: &AppSettings, clip: &PreparedClip) -> String {
    if settings.recording_format.contains("Image") {
        format!("echo TF2FRAG_IMAGE_END_{}; endmovie; host_framerate 0\n", clip.capture_base)
    } else {
        format!("echo TF2FRAG_RECORD_END {}; mirv_streams record end; host_framerate 0\n", clip.config_base)
    }
}

fn offline_cfg() -> &'static str {
    "// Generated by TF2 Demo Toolkit. Offline demo playback only.\nsv_lan 1\nsv_allow_votes 0\ncl_allowdownload 0\ncl_downloadfilter none\ncl_hud_playerclass_playermodel_showed_confirm_dialog 1\ncl_spec_carrieditems 0\nalias +inspect echo\nalias -inspect echo\ncl_chatfilters 0\nhud_saytext_time 0\ntv_nochat 1\ncl_showtextmsg 0\ncl_showpluginmessages 0\ncl_vote_ui_active_after_voting 0\ncl_vote_ui_show_notification 0\ntf_hud_notification_duration 0\ndeveloper 0\ncon_notifytime 0\ncontimes 0\nalias connect \"echo BLOCKED: recording mode cannot connect to servers\"\nalias retry \"echo BLOCKED: recording mode cannot reconnect to servers\"\nalias tf_party_join_request_mode \"echo BLOCKED: matchmaking is disabled in recording mode\"\nalias openserverbrowser \"echo BLOCKED: recording mode is offline only\"\ncon_logfile tf2_demo_toolkit_recording.log\ncon_timestamp 1\nengine_no_focus_sleep 0\nsnd_mute_losefocus 0\necho TF2FRAG_RECORDER_INIT\necho TF2FRAG_RECORDER_READY\n"
}

fn clean_capture_screen_commands() -> &'static str {
    // TF2's spectator item card is drawn into the captured screen. Disabling
    // cl_spec_carrieditems stops automatic cards, but +inspect/-inspect (F by
    // default) calls ForceItemPanelCycle and bypasses that cvar. Shadow both
    // commands with a harmless echo for this fresh recording process. Aliases
    // expire when TF2 exits, and the session restores the original cfg folder.
    // Apply at startup and before every automatic/manual capture; do not hide
    // the rest of the HUD or remove the user's key bindings.
    "hideconsole; gameui_hide; cancelselect; cl_hud_playerclass_playermodel_showed_confirm_dialog 1; cl_spec_carrieditems 0; alias +inspect echo; alias -inspect echo; cl_chatfilters 0; hud_saytext_time 0; tv_nochat 1; cl_showtextmsg 0; cl_showpluginmessages 0; cl_vote_ui_active_after_voting 0; cl_vote_ui_show_notification 0; tf_hud_notification_duration 0; developer 0; con_notifytime 0; contimes 0"
}

fn parse_resolution(value: &str) -> (u32, u32) {
    value
        .split_once('x')
        .and_then(|(width, height)| Some((width.parse().ok()?, height.parse().ok()?)))
        .unwrap_or((2560, 1440))
}

fn format_number(value: u64) -> String {
    let text = value.to_string();
    let mut output = String::new();
    for (index, character) in text.chars().enumerate() {
        if index > 0 && (text.len() - index) % 3 == 0 {
            output.push(',');
        }
        output.push(character);
    }
    output
}

fn sanitize(value: &str) -> String {
    value
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect()
}

pub(crate) fn candidate_output_category(candidate: &Candidate) -> String {
    let tag = candidate.inferred_primary_tag();
    let words = tag
        .split(|character: char| !character.is_ascii_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(|word| {
            let mut characters = word.chars();
            match characters.next() {
                Some(first) => format!(
                    "{}{}",
                    first.to_ascii_uppercase(),
                    characters.as_str().to_ascii_lowercase()
                ),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ");
    let safe = words
        .chars()
        .map(|character| {
            if character.is_ascii_alphanumeric() || matches!(character, ' ' | '-' | '_') {
                character
            } else {
                '_'
            }
        })
        .collect::<String>();
    let safe = safe.trim().trim_end_matches(['.', ' ']);
    if safe.is_empty() {
        "Other".into()
    } else {
        safe.into()
    }
}

fn recording_profile_cfg(settings: &AppSettings) -> String {
    let mut lines = vec![
        "// Generated by TF2 Demo Toolkit (Rust)".to_owned(),
        // Valve gates the 3D HUD confirmation separately from its rendering setting.
        // This lives only in the temporary, backed-up recording profile.
        "cl_hud_playerclass_playermodel_showed_confirm_dialog 1".to_owned(),
        "sv_lan 1".to_owned(),
        "sv_master_legacy_mode 1".to_owned(),
        "sv_cheats 1".to_owned(),
        "fps_max 0".to_owned(),
        format!("mat_motion_blur_enabled {}", bool_num(settings.motion_blur)),
        format!(
            "mat_motion_blur_forward_enabled {}",
            bool_num(settings.motion_blur)
        ),
        format!(
            "mat_motion_blur_strength {}",
            bool_num(settings.motion_blur)
        ),
        format!("viewmodel_fov_demo {}", settings.viewmodel_fov),
        format!("hud_combattext {}", bool_num(!settings.disable_combat_text)),
        format!(
            "hud_combattext_healing {}",
            bool_num(!settings.disable_combat_text)
        ),
        format!(
            "tf_dingalingaling {}",
            bool_num(!settings.disable_hit_sounds)
        ),
        format!(
            "tf_dingalingaling_lasthit {}",
            bool_num(!settings.disable_hit_sounds)
        ),
        format!("voice_enable {}", bool_num(!settings.disable_voice_chat)),
        format!("cl_hud_minmode {}", bool_num(settings.minimal_hud)),
        format!(
            "cl_hud_playerclass_use_playermodel {}",
            bool_num(settings.hud_player_model)
        ),
        format!("crosshair {}", bool_num(!settings.disable_crosshair)),
    ];
    if settings.viewmodels.eq_ignore_ascii_case("On") {
        lines.push("r_drawviewmodel 1".into());
    } else if settings.viewmodels.eq_ignore_ascii_case("Off") {
        lines.push("r_drawviewmodel 0".into());
    }
    if settings.disable_crosshair_switching {
        lines.extend(
            [
                "alias cl_crosshair_file \"\"",
                "alias cl_crosshair_scale \"\"",
                "alias cl_crosshair_red \"\"",
                "alias cl_crosshair_green \"\"",
                "alias cl_crosshair_blue \"\"",
                "alias crosshair \"\"",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }
    if settings.maximum_graphics {
        lines.extend(
            [
                "cl_burninggibs 1",
                "cl_detaildist 8096",
                "cl_detailfade 0",
                "cl_maxrenderable_dist 8096",
                "cl_new_impact_effects 1",
                "cl_phys_props_max 1024",
                "cl_ragdoll_collide 1",
                "lod_transitiondist 6400",
                "mat_aaquality 2",
                "mat_antialias 8",
                "mat_bumpmap 1",
                "mat_compressedtextures 1",
                "mat_envmapsize 512",
                "mat_envmaptgasize 512",
                "mat_forceaniso 16",
                "mat_hdr_level 2",
                "mat_parallaxmap 1",
                "mat_picmip -1",
                "mat_postprocess_x 8",
                "mat_postprocess_y 8",
                "mat_reducefillrate 0",
                "mat_software_aa_quality 2",
                "mat_software_aa_strength 2",
                "mat_specular 1",
                "mat_vsync 0",
                "mat_wateroverlaysize 512",
                "mp_decals 4096",
                "mp_usehwmmodels 1",
                "mp_usehwmvcds 1",
                "r_avglight 3",
                "r_decals 4096",
                "r_eyeglintlodpixels 4",
                "r_lod 0",
                "r_maxmodeldecal 4096",
                "r_radiosity 3",
                "r_rainradius 2250",
                "r_rainsplashpercentage 100",
                "r_rootlod 0",
                "r_shadowmaxrendered 1024",
                "r_shadowrendertotexture 1",
                "r_shadows 1",
                "r_waterdrawreflection 1",
                "r_waterdrawrefraction 1",
                "r_waterforceexpensive 1",
                "r_waterforcereflectentities 1",
                "r_pixelfog 1",
                "mat_viewportscale 1",
                "mat_viewportupscale 1",
                "mat_queue_mode -1",
                "r_threaded_particles 1",
                "r_threaded_renderables 1",
                "r_threaded_client_shadow_manager 1",
            ]
            .into_iter()
            .map(str::to_owned),
        );
    }
    lines.extend(
        [
            "cl_showfps 0",
            "net_graph 0",
            "cl_chatfilters 0",
            "hud_saytext_time 0",
            "tv_nochat 1",
            "hideconsole",
            "gameui_hide",
            "cancelselect",
            "engine_no_focus_sleep 0",
            "snd_mute_losefocus 0",
            "echo TF2FRAG_MOVIE_PROFILE_READY",
        ]
        .into_iter()
        .map(str::to_owned),
    );
    if let Ok(Some(encoding)) = effective_mp4_encoding(settings) {
        if let Some(command) = hlae_custom_mp4_preset_command(&encoding) {
            lines.push(command);
        }
    }
    if let Ok(Some(encoding)) = effective_avi_encoding(settings) {
        if let Some(command) = hlae_custom_avi_preset_command(&encoding) {
            lines.push(command);
        }
    }
    if let Ok(Some(encoding)) = effective_dnxhr_encoding(settings) {
        lines.push(hlae_custom_dnxhr_preset_command(&encoding));
    }
    lines.push(String::new());
    // Custom ffmpegEx presets must use the executable selected in Recording
    // Settings. Requiring a second copy under HLAE/ffmpeg/bin made a valid,
    // autosaved FFmpeg path look missing at launch time.
    lines.join("\n").replace(
        "{FFMPEG_PATH}",
        &settings.ffmpeg_executable.display().to_string(),
    )
}

fn hlae_custom_mp4_preset_command(encoding: &EffectiveMp4Encoding) -> Option<String> {
    if !encoding.custom_hlae_preset {
        return None;
    }
    let crf = encoding.crf?;
    let preset = encoding.encoder_preset.as_deref()?;
    Some(format!(
        "mirv_streams settings add ffmpegEx tf2FragMp4 \"{{QUOTE}}{{FFMPEG_PATH}}{{QUOTE}} -f rawvideo -pixel_format {{PIXEL_FORMAT}} -loglevel repeat+level+warning -framerate {{FRAMERATE}} -video_size {{WIDTH}}x{{HEIGHT}} -i pipe:0 -vf setsar=sar=1/1 -c:v libx264 -preset {preset} -crf {crf} -pix_fmt {} -profile:v {} {{QUOTE}}{{AFX_STREAM_PATH}}\\\\video.mp4{{QUOTE}}\"",
        encoding.pixel_format,
        encoding.ffmpeg_profile,
    ))
}

fn hlae_custom_avi_preset_command(encoding: &EffectiveAviEncoding) -> Option<String> {
    if !encoding.custom_hlae_preset {
        return None;
    }
    let codec = encoding.ffmpeg_codec.as_deref()?;
    let codec_options = if codec == "ffv1" {
        " -level 3 -coder range_tab -context 1 -slicecrc 1"
    } else {
        ""
    };
    Some(format!(
        "mirv_streams settings add ffmpegEx tf2FragAvi \"{{QUOTE}}{{FFMPEG_PATH}}{{QUOTE}} -f rawvideo -pixel_format {{PIXEL_FORMAT}} -loglevel repeat+level+warning -framerate {{FRAMERATE}} -video_size {{WIDTH}}x{{HEIGHT}} -i pipe:0 -vf setsar=sar=1/1 -c:v {codec}{codec_options} -pix_fmt {} {{QUOTE}}{{AFX_STREAM_PATH}}\\\\video.avi{{QUOTE}}\"",
        encoding.pixel_format,
    ))
}

fn hlae_custom_dnxhr_preset_command(encoding: &EffectiveDnxhrEncoding) -> String {
    format!(
        "mirv_streams settings add ffmpegEx tf2FragDnxhr \"{{QUOTE}}{{FFMPEG_PATH}}{{QUOTE}} -f rawvideo -pixel_format {{PIXEL_FORMAT}} -loglevel repeat+level+warning -framerate {{FRAMERATE}} -video_size {{WIDTH}}x{{HEIGHT}} -i pipe:0 -vf setsar=sar=1/1 -c:v dnxhd -profile:v {} -pix_fmt {} {{QUOTE}}{{AFX_STREAM_PATH}}\\\\video.mov{{QUOTE}}\"",
        encoding.ffmpeg_profile,
        encoding.pixel_format,
    )
}

fn validate_selected_encoder(settings: &AppSettings) -> Result<()> {
    let required_encoder =
        if effective_mp4_encoding(settings)?.is_some_and(|encoding| encoding.custom_hlae_preset) {
            Some("libx264".to_owned())
        } else if let Some(encoding) = effective_avi_encoding(settings)? {
            encoding.ffmpeg_codec.as_deref().map(str::to_owned)
        } else if effective_dnxhr_encoding(settings)?.is_some() {
            Some("dnxhd".into())
        } else {
            None
        };
    let Some(required_encoder) = required_encoder else {
        return Ok(());
    };
    let executable = settings.ffmpeg_executable.clone();
    if !executable.is_file() {
        bail!(
            "the selected advanced HLAE encoder requires the saved FFmpeg executable at {}",
            executable.display()
        );
    }
    let mut command = Command::new(&executable);
    command.args(["-hide_banner", "-encoders"]);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let output = command.output().with_context(|| {
        format!(
            "could not inspect the selected FFmpeg executable at {}",
            executable.display()
        )
    })?;
    let encoder_list = format!(
        "{}\n{}",
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    if !output.status.success() {
        bail!("FFmpeg encoder check failed: {}", encoder_list.trim());
    }
    if !encoder_list.contains(required_encoder.as_str()) {
        bail!("the selected FFmpeg executable does not provide the required {required_encoder} encoder");
    }
    Ok(())
}

fn bool_num(value: bool) -> u8 {
    if value {
        1
    } else {
        0
    }
}

pub(crate) fn recording_key(candidate: &Candidate) -> Result<String> {
    let demo = portable_demo_signature(Path::new(&candidate.source_demo))?;
    let mut identity = vec![
        "v1".to_owned(),
        demo,
        candidate.attacker_user_id.to_string(),
    ];
    if candidate.point_of_kill_ticks.is_empty() {
        identity.push(candidate.clip_start_tick.to_string());
        identity.push(candidate.clip_end_tick.to_string());
    } else {
        identity.extend(
            candidate
                .point_of_kill_ticks
                .iter()
                .map(ToString::to_string),
        );
    }
    let mut hash = Sha256::new();
    hash.update(identity.join("|").as_bytes());
    Ok(hex::encode(hash.finalize()))
}

fn legacy_recording_key(candidate: &Candidate) -> Result<String> {
    let demo = demo_signature(Path::new(&candidate.source_demo))?;
    let mut hash = Sha256::new();
    hash.update(demo.as_bytes());
    hash.update(candidate.clip_start_tick.to_le_bytes());
    hash.update(candidate.clip_end_tick.to_le_bytes());
    hash.update(candidate.attacker_user_id.to_le_bytes());
    Ok(hex::encode(hash.finalize()))
}

fn recording_keys(candidate: &Candidate) -> [Option<String>; 2] {
    [
        recording_key(candidate).ok(),
        legacy_recording_key(candidate).ok(),
    ]
}

fn recording_key_token(key: &str) -> &str {
    key.get(..24).unwrap_or(key)
}

fn portable_demo_signature(path: &Path) -> Result<String> {
    let metadata =
        fs::metadata(path).with_context(|| format!("demo missing: {}", path.display()))?;
    let cache_key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let modified = metadata.modified().ok();
    let cache = PORTABLE_DEMO_SIGNATURE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = cache.lock().get(&cache_key) {
        if entry.length == metadata.len() && entry.modified == modified {
            return Ok(entry.signature.clone());
        }
    }
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0_u8; 64 * 1024];
    let head_read = file.read(&mut buffer)?;
    hash.update(&buffer[..head_read]);
    if metadata.len() > buffer.len() as u64 {
        file.seek(SeekFrom::End(-(buffer.len() as i64)))?;
        let tail_read = file.read(&mut buffer)?;
        hash.update(&buffer[..tail_read]);
    }
    hash.update(metadata.len().to_string().as_bytes());
    let signature = format!("{}:{}", metadata.len(), hex::encode(hash.finalize()));
    cache.lock().insert(
        cache_key,
        DemoSignatureCacheEntry {
            length: metadata.len(),
            modified,
            signature: signature.clone(),
        },
    );
    Ok(signature)
}

fn demo_signature(path: &Path) -> Result<String> {
    let metadata =
        fs::metadata(path).with_context(|| format!("demo missing: {}", path.display()))?;
    let cache_key = path.canonicalize().unwrap_or_else(|_| path.to_path_buf());
    let modified = metadata.modified().ok();
    let cache = DEMO_SIGNATURE_CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(entry) = cache.lock().get(&cache_key) {
        if entry.length == metadata.len() && entry.modified == modified {
            return Ok(entry.signature.clone());
        }
    }
    let mut file = File::open(path)?;
    let mut head = vec![0u8; 1024 * 1024];
    let read = file.read(&mut head)?;
    let mut hash = Sha256::new();
    hash.update(metadata.len().to_le_bytes());
    hash.update(&head[..read]);
    let signature = hex::encode(hash.finalize());
    cache.lock().insert(
        cache_key,
        DemoSignatureCacheEntry {
            length: metadata.len(),
            modified,
            signature: signature.clone(),
        },
    );
    Ok(signature)
}

fn file_fingerprint(path: &Path) -> Result<String> {
    let mut file = File::open(path)?;
    let mut hash = Sha256::new();
    let mut buffer = vec![0u8; 1024 * 1024];
    loop {
        let read = file.read(&mut buffer)?;
        if read == 0 {
            break;
        }
        hash.update(&buffer[..read]);
    }
    Ok(hex::encode(hash.finalize()))
}

fn output_still_exists(path: &Path) -> bool {
    if path.is_file() {
        return fs::metadata(path).is_ok_and(|metadata| metadata.len() > 0);
    }
    path.is_dir()
        && WalkDir::new(path)
            .max_depth(3)
            .into_iter()
            .filter_map(|entry| entry.ok())
            .any(|entry| {
                entry.file_type().is_file()
                    && entry
                        .path()
                        .extension()
                        .and_then(|value| value.to_str())
                        .is_some_and(|extension| {
                            matches!(
                                extension.to_ascii_lowercase().as_str(),
                                "tga" | "jpg" | "jpeg"
                            )
                        })
                    && fs::metadata(entry.path()).is_ok_and(|metadata| metadata.len() > 0)
            })
}

fn output_fingerprint(path: &Path) -> Result<String> {
    if path.is_file() {
        return file_fingerprint(path);
    }
    if !path.is_dir() {
        bail!("recording output is missing: {}", path.display());
    }
    let mut files = WalkDir::new(path)
        .max_depth(3)
        .into_iter()
        .filter_map(|entry| entry.ok())
        .filter(|entry| entry.file_type().is_file())
        .map(|entry| entry.path().to_path_buf())
        .collect::<Vec<_>>();
    files.sort();
    let mut hash = Sha256::new();
    for file in files {
        let relative = file
            .strip_prefix(path)
            .unwrap_or(&file)
            .to_string_lossy()
            .replace('\\', "/");
        let metadata = fs::metadata(&file)?;
        hash.update(relative.as_bytes());
        hash.update(metadata.len().to_le_bytes());
        let mut input = File::open(&file)?;
        let mut sample = [0_u8; 4096];
        let read = input.read(&mut sample)?;
        hash.update(&sample[..read]);
        if metadata.len() > sample.len() as u64 {
            input.seek(SeekFrom::End(-(sample.len() as i64)))?;
            let read = input.read(&mut sample)?;
            hash.update(&sample[..read]);
        }
    }
    Ok(hex::encode(hash.finalize()))
}

fn recording_output_name(path: &Path) -> String {
    let named_path = if path
        .file_name()
        .and_then(|value| value.to_str())
        .is_some_and(|value| value.eq_ignore_ascii_case("Frames"))
    {
        path.parent().unwrap_or(path)
    } else {
        path
    };
    named_path
        .file_name()
        .and_then(|value| value.to_str())
        .unwrap_or_default()
        .to_ascii_lowercase()
}

/// None denotes a legacy/renamed name without a generated identity field.
/// A recognized but foreign/malformed field is Some(false), never a legacy fallback.
fn recording_token_matches(name: &str, expected: &str) -> Option<bool> {
    let (_, field) = name.rsplit_once("__k")?;
    let token = field.get(..24)?;
    if !token.bytes().all(|byte| byte.is_ascii_hexdigit()) {
        return None;
    }
    let suffix = &field[24..];
    let suffix = suffix.split_once('.').map_or(suffix, |(stem, _)| stem);
    let valid_suffix = suffix.is_empty() || suffix.strip_prefix('_').is_some_and(|number| {
        !number.is_empty() && number.bytes().all(|byte| byte.is_ascii_digit())
            && number.parse::<usize>().is_ok_and(|number| number >= 2)
    });
    Some(token.eq_ignore_ascii_case(expected) && valid_suffix)
}

fn indexed_output_matches(entry: &RecordingEntry, expected_token: Option<&str>) -> bool {
    output_still_exists(&entry.output_path) && expected_token.is_none_or(|token| {
        recording_token_matches(&recording_output_name(&entry.output_path), token).unwrap_or(true)
    })
}

fn final_recording_outputs(root: &Path) -> Vec<PathBuf> {
    let mut outputs = Vec::new();
    let videos = root.join("Videos");
    if videos.is_dir() {
        outputs.extend(
            WalkDir::new(&videos)
                .min_depth(1)
                .max_depth(2)
                .into_iter()
                .filter_map(|entry| entry.ok())
                .map(|entry| entry.into_path())
                .filter(|path| path.is_file() && output_still_exists(path)),
        );
    }
    let sequences = root.join("Image Sequences");
    if let Ok(entries) = fs::read_dir(sequences) {
        for entry in entries.flatten() {
            let path = entry.path();
            if !entry.file_type().is_ok_and(|kind| kind.is_dir()) { continue; }
            if entry.file_name().to_str().is_some_and(crate::output_plan::is_bucket) {
                if let Ok(children) = fs::read_dir(path) {
                    outputs.extend(children.flatten()
                        .filter(|child| child.file_type().is_ok_and(|kind| kind.is_dir()))
                        .map(|child| child.path())
                        .filter(|path| output_still_exists(path)));
                }
            } else if output_still_exists(&path) {
                outputs.push(path);
            }
        }
    }
    outputs
}

fn application_data_root() -> PathBuf {
    crate::paths::data_root()
}

pub fn recording_sessions_root() -> PathBuf {
    application_data_root().join("Recording Sessions")
}

pub fn latest_recording_session() -> Option<PathBuf> {
    fs::read_dir(recording_sessions_root()).ok()?.filter_map(Result::ok)
        .filter(|entry| entry.file_type().is_ok_and(|kind| kind.is_dir()))
        .filter(|entry| entry.file_name().to_str().is_some_and(|name| {
            ["tf2_demo_toolkit_manual_", "tf2_demo_toolkit_batch_",
             "tf2fragdemohelper_manual_", "tf2fragdemohelper_batch_"]
                .iter().any(|prefix| name.starts_with(prefix))
        }))
        .max_by_key(|entry| entry.metadata().and_then(|meta| meta.modified()).ok())
        .map(|entry| entry.path())
}

pub fn recover_recording_sessions(settings: &AppSettings) -> RecordingRecoveryReport {
    let mut report = RecordingRecoveryReport::default();
    let discovery = discover_recording_sessions(false);
    report.deferred_sessions = discovery.deferred_sessions;
    report.disabled_sessions = discovery.disabled_sessions;
    for session in discovery.sessions {
        if !begin_automatic_recovery_attempt(&session, &mut report) {
            continue;
        }
        report.scanned_sessions += 1;
        let errors_before = report.errors.len();
        recover_one_recording_session(&session, settings, &mut report);
        if session.is_dir()
            && report.errors.len() > errors_before
            && automatic_recovery_attempts(&session) >= MAX_AUTOMATIC_RECOVERY_ATTEMPTS
            && !automatic_recovery_disabled(&session)
        {
            disable_automatic_recovery(
                &session,
                "Automatic recovery failed three times. The session was retained for manual inspection.",
            );
            report.disabled_sessions += 1;
        }
    }
    report
}

#[derive(Default)]
struct RecordingSessionDiscovery {
    sessions: Vec<PathBuf>,
    deferred_sessions: usize,
    disabled_sessions: usize,
}

fn discover_recording_sessions(include_disabled: bool) -> RecordingSessionDiscovery {
    let root = recording_sessions_root();
    discover_recording_sessions_in(
        &root,
        include_disabled,
        MAX_RECOVERY_DIRECTORY_ENTRIES,
        MAX_RECOVERY_SESSIONS_PER_STARTUP,
    )
}

fn discover_recording_sessions_in(
    root: &Path,
    include_disabled: bool,
    max_directory_entries: usize,
    max_sessions: usize,
) -> RecordingSessionDiscovery {
    let mut discovery = RecordingSessionDiscovery::default();
    let Ok(entries) = fs::read_dir(root) else {
        return discovery;
    };
    let mut directory_truncated = false;
    for (index, entry) in entries.enumerate() {
        if index >= max_directory_entries {
            directory_truncated = true;
            break;
        }
        let Some(path) = entry.ok().map(|entry| entry.path()) else {
            continue;
        };
        if !path.is_dir()
            || !path
                .file_name()
                .and_then(|value| value.to_str())
                .is_some_and(|value| (value.starts_with("tf2_demo_toolkit_batch_") || value.starts_with("tf2fragdemohelper_batch_")))
        {
            continue;
        }
        if automatic_recovery_disabled(&path) {
            discovery.disabled_sessions += 1;
            if !include_disabled {
                continue;
            }
        }
        discovery.sessions.push(path);
    }
    discovery.sessions.sort_by_key(|path| {
        fs::metadata(path)
            .and_then(|metadata| metadata.modified())
            .ok()
    });
    discovery.deferred_sessions = discovery.sessions.len().saturating_sub(max_sessions)
        + if directory_truncated { 1 } else { 0 };
    discovery.sessions.truncate(max_sessions);
    discovery
}

fn automatic_recovery_disabled(session: &Path) -> bool {
    cooperative_stop::requested(session) || session.join(RECOVERY_DISABLED_FILE).is_file()
}

fn automatic_recovery_attempts(session: &Path) -> u32 {
    let path = session.join(RECOVERY_ATTEMPTS_FILE);
    let Ok(file) = File::open(path) else { return 0 };
    let mut text = String::new();
    let _ = file.take(32).read_to_string(&mut text);
    text.trim().parse().unwrap_or_default()
}

fn disable_automatic_recovery(session: &Path, reason: &str) {
    let message = format!(
        "Automatic recovery was disabled at {}.\n\n{}\n\nThe session was retained and no recording output was deleted.\n",
        Utc::now().to_rfc3339(),
        reason,
    );
    let _ = fs::write(session.join(RECOVERY_DISABLED_FILE), message);
}

fn begin_automatic_recovery_attempt(session: &Path, report: &mut RecordingRecoveryReport) -> bool {
    if automatic_recovery_disabled(session) {
        report.disabled_sessions += 1;
        return false;
    }
    let attempts = automatic_recovery_attempts(session);
    if attempts >= MAX_AUTOMATIC_RECOVERY_ATTEMPTS {
        disable_automatic_recovery(
            session,
            "The retry limit was reached before this launch. No further automatic work was attempted.",
        );
        report.disabled_sessions += 1;
        return false;
    }
    let _ = fs::write(
        session.join(RECOVERY_ATTEMPTS_FILE),
        (attempts + 1).to_string(),
    );
    true
}

fn read_file_bounded(path: &Path, max_bytes: u64) -> Result<Vec<u8>> {
    let metadata =
        fs::metadata(path).with_context(|| format!("could not inspect {}", path.display()))?;
    if metadata.len() > max_bytes {
        bail!(
            "{} is too large ({} bytes; limit is {} bytes)",
            path.display(),
            metadata.len(),
            max_bytes
        );
    }
    let mut bytes = Vec::with_capacity(metadata.len() as usize);
    File::open(path)?
        .take(max_bytes.saturating_add(1))
        .read_to_end(&mut bytes)?;
    if bytes.len() as u64 > max_bytes {
        bail!(
            "{} exceeded the {} byte read limit",
            path.display(),
            max_bytes
        );
    }
    Ok(bytes)
}

fn read_recovery_manifest(path: &Path) -> Result<StoredRecordingManifest> {
    let bytes = read_file_bounded(path, MAX_RECOVERY_MANIFEST_BYTES)?;
    let manifest = serde_json::from_slice::<StoredRecordingManifest>(&bytes)
        .with_context(|| format!("{} is not valid recording-session JSON", path.display()))?;
    if manifest.clips.len() > MAX_RECOVERY_CLIPS_PER_SESSION {
        bail!(
            "{} contains {} clips; the automatic recovery limit is {}",
            path.display(),
            manifest.clips.len(),
            MAX_RECOVERY_CLIPS_PER_SESSION,
        );
    }
    Ok(manifest)
}

fn recover_one_recording_session(
    session: &Path,
    settings: &AppSettings,
    report: &mut RecordingRecoveryReport,
) {
    recover_one_recording_session_with_index(session, settings, report, &index_path());
}

fn recover_one_recording_session_with_index(
    session: &Path,
    settings: &AppSettings,
    report: &mut RecordingRecoveryReport,
    recording_index_path: &Path,
) {
    if cooperative_stop::requested(session) {
        report.disabled_sessions += 1;
        report.retained_sessions += 1;
        return;
    }
    let diagnostic_log = session.join("hlae_recording_diagnostics.log");
    let manifest_path = [
        session.join("recording_manifest.json"),
        session.join("recording_queue.json"),
    ]
    .into_iter()
    .find(|path| path.is_file());
    let Some(manifest_path) = manifest_path else {
        disable_automatic_recovery(session, "No recording manifest was found.");
        report.disabled_sessions += 1;
        report.retained_sessions += 1;
        report
            .errors
            .push(format!("{} has no recording manifest", session.display()));
        return;
    };
    let manifest = match read_recovery_manifest(&manifest_path) {
        Ok(manifest) => manifest,
        Err(error) => {
            disable_automatic_recovery(session, &error.to_string());
            report.disabled_sessions += 1;
            report.retained_sessions += 1;
            report.errors.push(error.to_string());
            return;
        }
    };
    if manifest.clips.is_empty() {
        disable_automatic_recovery(session, "The recording manifest contains no tracked clips.");
        report.disabled_sessions += 1;
        report.retained_sessions += 1;
        report
            .errors
            .push(format!("{} has no tracked clips", session.display()));
        return;
    }

    log_recording_diagnostic(
        &diagnostic_log,
        "Recovery scan started after a previous helper shutdown",
    );
    let mut recovery_settings = settings.clone();
    if !manifest.output_format.trim().is_empty() {
        recovery_settings.recording_format = manifest.output_format.clone();
    }
    if manifest.ffmpeg_executable.is_file() {
        recovery_settings.ffmpeg_executable = manifest.ffmpeg_executable.clone();
    }
    if let Some(encoding) = &manifest.encoding {
        recovery_settings.mp4_compatibility = encoding.compatibility.clone();
        recovery_settings.mp4_video_codec = encoding.video_codec.clone();
        recovery_settings.mp4_pixel_format = encoding.pixel_format.clone();
        recovery_settings.mp4_h264_profile = encoding.h264_profile.clone();
        recovery_settings.mp4_crf = encoding.crf;
        recovery_settings.mp4_encoder_preset = encoding.encoder_preset.clone();
        recovery_settings.mp4_audio_codec = encoding.audio_codec.clone();
        recovery_settings.mp4_audio_bitrate_kbps = encoding.audio_bitrate_kbps;
        recovery_settings.normalize_encoding_options();
    }
    if let Some(encoding) = &manifest.avi_encoding {
        recovery_settings.avi_video_codec = encoding.video_codec.clone();
        recovery_settings.avi_pixel_format = encoding.pixel_format.clone();
        recovery_settings.normalize_encoding_options();
    } else if recovery_settings.recording_format == "AVI - Raw" {
        recovery_settings.avi_video_codec = "Original HLAE Raw".into();
        recovery_settings.avi_pixel_format = "HLAE Native".into();
        recovery_settings.normalize_encoding_options();
    }
    if let Some(encoding) = &manifest.dnxhr_encoding {
        recovery_settings.dnxhr_profile = encoding.profile.clone();
        recovery_settings.normalize_encoding_options();
    }
    let game = if manifest.game_directory.is_dir() {
        manifest.game_directory.clone()
    } else {
        tf2_game_directory(&recovery_settings.tf2_executable).unwrap_or_default()
    };
    let mut index = RecordingIndex::load_from_path(
        recording_index_path,
        MAX_RECORDING_INDEX_BYTES,
        MAX_RECORDING_INDEX_ENTRIES,
    );
    let mut all_complete = true;
    let image_evidence = (manifest.image_completion_version == Some(image_sequence::VERSION)
        && image_sequence::is_batch(session))
        .then(|| image_sequence::retained_log(session, &game));

    for stored in &manifest.clips {
        let clip = prepared_clip_from_manifest(stored);
        let existing_output = stored
            .actual_output_path
            .as_ref()
            .filter(|path| output_still_exists(path))
            .cloned()
            .or_else(|| {
                output_still_exists(&stored.expected_output_path)
                    .then(|| stored.expected_output_path.clone())
            });
        let image_sequence =
            recovery_settings.recording_format.contains("Image") || clip.working_path.is_none();
        let automatic_image = image_sequence && image_sequence::is_batch(session);
        if automatic_image && image_evidence.is_none() && existing_output.as_ref().is_some_and(|output| {
            index.entries.get(&clip.recording_key).is_some_and(|entry| &entry.output_path == output)
        }) {
            // Preserve an already indexed legacy publication and its retained session.
            all_complete = false;
            continue;
        }

        let (output, finalized_now) = if automatic_image || capture_artifacts_exist(&clip, &game, &recovery_settings) {
            let result = if automatic_image {
                if let Some(evidence) = &image_evidence {
                    image_sequence::publish(
                        &clip, &game, session, &recovery_settings,
                        evidence.finished.contains(&clip.capture_base),
                    ).map(|published| (Some(clip.final_output_path.clone()), published))
                } else {
                    Err(anyhow::anyhow!("no session-specific image completion evidence; source media retained for salvage"))
                }
            } else if image_sequence {
                finalize_image_sequence(&clip, &game).map(|output| (Some(output), true))
            } else {
                finalize_encoded_video(&clip, &recovery_settings, &diagnostic_log)
                    .map(|output| (Some(output), true))
            };
            match result {
                Ok(output) => output,
                Err(error) => {
                    all_complete = false;
                    log_recording_diagnostic(
                        &diagnostic_log,
                        format!(
                            "RECOVERY ERROR: {} could not be finalized: {error}",
                            stored.candidate_id
                        ),
                    );
                    report
                        .errors
                        .push(format!("{}: {}", stored.candidate_id, error));
                    // The fallback may be an incomplete destination from this failed attempt.
                    update_recording_manifest(
                        session,
                        Some(&stored.recording_identifier),
                        "RecoveryPending",
                        None,
                        None,
                        Some(&error.to_string()),
                    );
                    continue;
                }
            }
        } else {
            (existing_output, false)
        };

        let Some(output) = output else {
            all_complete = false;
            let error = "no complete output or recoverable HLAE capture artifacts were found";
            log_recording_diagnostic(
                &diagnostic_log,
                format!("RECOVERY PENDING: {}: {error}", stored.candidate_id),
            );
            report
                .errors
                .push(format!("{}: {error}", stored.candidate_id));
            update_recording_manifest(
                session,
                Some(&stored.recording_identifier),
                "RecoveryPending",
                None,
                None,
                Some(error),
            );
            continue;
        };
        let already_indexed = index.entries.get(&clip.recording_key).is_some_and(|entry| {
            entry.output_path == output && output_still_exists(&entry.output_path)
        });
        let fingerprint = stored
            .output_fingerprint
            .clone()
            .filter(|value| !value.is_empty())
            .unwrap_or_else(|| output_fingerprint(&output).unwrap_or_default());
        let previous_output = clip
            .replace_existing
            .then(|| {
                index
                    .entries
                    .get(&clip.recording_key)
                    .map(|entry| entry.output_path.clone())
            })
            .flatten();
        if !already_indexed {
            if let Err(error) = index.register_recovered(&clip, output.clone(), fingerprint.clone())
            {
                all_complete = false;
                log_recording_diagnostic(
                    &diagnostic_log,
                    format!(
                        "RECOVERY ERROR: {} was finalized but could not be indexed: {error}",
                        stored.candidate_id
                    ),
                );
                report
                    .errors
                    .push(format!("{}: {error}", stored.candidate_id));
                continue;
            }
            if finalized_now {
                report.recovered_clips += 1;
            } else {
                report.indexed_clips += 1;
            }
        }
        if let Some(previous) = previous_output.filter(|previous| previous != &output) {
            if let Err(error) = remove_replaced_recording_output(&previous) {
                log_recording_diagnostic(&diagnostic_log, format!("RECOVERY WARNING: replacement was indexed, but {} could not be removed: {error}", previous.display()));
            }
        }
        update_recording_manifest(
            session,
            Some(&stored.recording_identifier),
            "Completed",
            Some(&output),
            Some(&fingerprint),
            None,
        );
        log_recording_diagnostic(
            &diagnostic_log,
            format!("RECOVERED {} -> {}", stored.candidate_id, output.display()),
        );
    }

    if all_complete {
        update_recording_manifest(session, None, "Completed", None, None, None);
        match remove_completed_recording_session(session) {
            Ok(()) => report.removed_sessions += 1,
            Err(error) => {
                report.retained_sessions += 1;
                report.errors.push(format!(
                    "{} could not be cleaned up: {error}",
                    session.display()
                ));
            }
        }
    } else {
        update_recording_manifest(
            session,
            None,
            "RecoveryPending",
            None,
            None,
            Some("one or more tracked clips still need recovery"),
        );
        report.retained_sessions += 1;
    }
}

fn prepared_clip_from_manifest(stored: &StoredRecordingClip) -> PreparedClip {
    let candidate_start_tick = stored
        .candidate_clip_start_tick
        .unwrap_or(stored.start_tick);
    let candidate_end_tick = stored.candidate_clip_end_tick.unwrap_or(stored.end_tick);
    PreparedClip {
        order: stored.order,
        candidate: Candidate {
            candidate_id: stored.candidate_id.clone(),
            source_demo: stored.source_demo.clone(),
            attacker_user_id: stored.attacker_user_id,
            clip_start_tick: candidate_start_tick,
            clip_end_tick: candidate_end_tick,
            ..Candidate::default()
        },
        start_tick: stored.start_tick,
        end_tick: stored.end_tick,
        config_base: stored.recording_identifier.clone(),
        capture_base: stored.native_capture_base.clone(),
        recording_key: stored.recording_key.clone(),
        demo_signature: stored.demo_content_signature.clone(),
        recording_identifier: stored.recording_identifier.clone(),
        working_path: stored.working_path.clone(),
        final_output_path: stored.expected_output_path.clone(),
        frames_path: stored.frames_path.clone(),
        audio_path: stored.audio_path.clone(),
        replace_existing: stored.replace_existing,
    }
}

fn remove_completed_recording_session(session: &Path) -> Result<()> {
    let root = recording_sessions_root();
    if !is_managed_recording_session(&root, session) {
        bail!(
            "refusing to remove an unexpected recording session path: {}",
            session.display()
        );
    }
    if session.is_dir() {
        fs::remove_dir_all(session)?;
    }
    if root.is_dir() && fs::read_dir(&root)?.next().is_none() {
        fs::remove_dir(root)?;
    }
    Ok(())
}

fn is_managed_recording_session(root: &Path, session: &Path) -> bool {
    session.parent().is_some_and(|parent| parent == root)
        && session
            .file_name()
            .and_then(|value| value.to_str())
            .is_some_and(|value| (value.starts_with("tf2_demo_toolkit_batch_") || value.starts_with("tf2fragdemohelper_batch_")))
}

fn index_path() -> PathBuf {
    application_data_root().join("recorded_clip_index.ndjson")
}

#[cfg(test)]
mod recording_tests {
    use super::*;

    fn test_vpk(extension: &str, directory: &str, version: u32) -> Vec<u8> {
        let mut tree = Vec::new();
        for text in [extension, directory, "fixture"] {
            tree.extend(text.as_bytes()); tree.push(0);
        }
        let mut entry = [0u8; 18];
        entry[4..6].copy_from_slice(&3u16.to_le_bytes());
        entry[6..8].copy_from_slice(&0x7fffu16.to_le_bytes());
        entry[16..18].fill(0xff);
        tree.extend(entry);
        tree.extend(b"abc"); // preload data, not a directory string
        tree.extend([0, 0, 0]);
        let mut vpk = Vec::new();
        vpk.extend(0x55aa1234u32.to_le_bytes());
        vpk.extend(version.to_le_bytes());
        vpk.extend((tree.len() as u32).to_le_bytes());
        if version == 2 { vpk.extend([0; 16]); }
        vpk.extend(tree);
        vpk
    }

    fn profile_test_settings() -> AppSettings {
        AppSettings {
            dx_level: "Default".into(), hud: "Keep current".into(),
            disable_announcer_voices: false, disable_applause_sounds: false,
            disable_domination_sounds: false, ..AppSettings::default()
        }
    }

    fn write_profile_fixture(game: &Path) {
        for (relative, bytes) in [
            ("cfg/autoexec.cfg", b"exec overrides/pre_comfig".as_slice()),
            ("cfg/overrides/pre_comfig.cfg", b"mat_picmip 2".as_slice()),
            ("cfg/config.cfg", b"bind q slot2".as_slice()),
            ("cfg/video.txt", b"original video settings".as_slice()),
            ("custom/broesel/resource/ui/hud.res", b"original HUD".as_slice()),
            ("custom/broesel/cfg/autoexec.cfg", b"exec myconfig".as_slice()),
            ("custom/hitsound/sound/ui/hitsound.wav", b"original hitsound".as_slice()),
        ] {
            let path = game.join(relative);
            fs::create_dir_all(path.parent().unwrap()).unwrap();
            fs::write(path, bytes).unwrap();
        }
        fs::write(game.join("custom/mastercomfig.vpk"), test_vpk("cfg", " ", 2)).unwrap();
        fs::write(game.join("custom/cosmetic.vpk"), test_vpk("res", "resource/ui", 1)).unwrap();
    }

    #[test]
    fn dx_level_query_failure_only_means_absent_when_confirmed() {
        assert!(parse_dx_level_query(false, b"", || Ok(true)).is_err());
        assert!(parse_dx_level_query(false, b"", || {
            Err(io::Error::from(io::ErrorKind::PermissionDenied))
        })
        .is_err());
        let missing = parse_dx_level_query(false, b"", || Ok(false)).unwrap();
        assert_eq!(missing, (true, false, String::new(), String::new()));
        assert!(parse_dx_level_query(true, b"unexpected output", || Ok(false)).is_err());
        assert_eq!(
            parse_dx_level_query(true, b"    DXLevel_V1    REG_DWORD    0x62\r\n", || {
                panic!("a valid registry value does not need a second query")
            })
            .unwrap(),
            (true, true, "REG_DWORD".into(), "0x62".into())
        );
    }

    #[test]
    fn toolkit_close_and_reopen_restore_retained_profile_bytes() {
        for closing_toolkit in [true, false] {
            let root = recovery_test_root("retained-profile-entry");
            let game = root.join("tf");
            let pointer = root.join("active.json");
            write_profile_fixture(&game);
            let cfg_hash = profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap();
            let custom_hash = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
            let session = stage_recording_profile_at(
                &game,
                "fixture",
                "tf2tk_test_nonexistent.exe",
                &profile_test_settings(),
                Vec::new(),
                &pointer,
            )
            .unwrap();
            fs::write(game.join("cfg/config.cfg"), "temporary recording binds").unwrap();
            fs::write(game.join("cfg/video.txt"), "temporary video settings").unwrap();
            let backup = session.backup_directory.join("cfg_original/config.cfg");
            let original_cfg = fs::read(&backup).unwrap();
            fs::write(&backup, "damaged backup").unwrap();

            assert!(restore_retained_profile(&pointer, closing_toolkit).is_err());
            assert!(pointer.is_file());
            assert!(session.backup_directory.join("RESTORE_REQUIRED.txt").is_file());
            assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"temporary recording binds");
            fs::write(&backup, original_cfg).unwrap();

            assert!(restore_retained_profile(&pointer, closing_toolkit).unwrap());
            assert_eq!(profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap(), cfg_hash);
            assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), custom_hash);
            assert!(!pointer.exists());
            assert!(!session.backup_directory.exists());
            assert!(!restore_retained_profile(&pointer, closing_toolkit).unwrap());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn both_recording_modes_exclude_user_configs_and_restore_original_bytes() {
        for batch in [false, true] {
            let root = recovery_test_root(if batch { "batch-profile" } else { "manual-profile" });
            let game = root.join("tf");
            let pointer = root.join("active.json");
            write_profile_fixture(&game);
            let batch_cfg = game.join("cfg/tf2_demo_toolkit_batch/test");
            let temporary = vec![];
            let cfg_hash = profile_tree_fingerprint(&game.join("cfg"), &temporary).unwrap();
            let custom_hash = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
            let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
                &profile_test_settings(), temporary.clone(), &pointer).unwrap();
            if batch {
                let generated = root.join("batch_cfg");
                fs::create_dir_all(&generated).unwrap();
                fs::write(generated.join("start.cfg"), "mirv_streams record start").unwrap();
                copy_directory(&generated, &batch_cfg).unwrap();
            }
            assert!(!game.join("cfg/autoexec.cfg").exists());
            assert!(!game.join("cfg/overrides").exists());
            assert!(!game.join("custom/mastercomfig.vpk").exists());
            assert!(!game.join("custom/broesel/cfg").exists());
            assert!(game.join("custom/broesel/resource/ui/hud.res").is_file());
            assert!(game.join("custom/cosmetic.vpk").is_file());
            assert!(game.join("cfg").join(PROFILE_CFG).is_file());
            if batch { assert!(batch_cfg.join("start.cfg").is_file()); }
            fs::write(game.join("cfg/config.cfg"), "recording binds").unwrap();
            fs::write(game.join("cfg/video.txt"), "recording video").unwrap();
            fs::write(game.join("custom/new-file.txt"), "concurrent user edit").unwrap();
            restore_recording_profile_at(&session, &pointer).unwrap();
            let archived = game.join("tf2_demo_toolkit_profile_changes/test");
            assert_eq!(fs::read(archived.join("custom/new-file.txt")).unwrap(), b"concurrent user edit");
            assert_eq!(fs::read(archived.join("cfg/config.cfg")).unwrap(), b"recording binds");
            assert_eq!(profile_tree_fingerprint(&game.join("cfg"), &temporary).unwrap(), cfg_hash);
            assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), custom_hash);
            assert!(!pointer.exists());
            assert!(!session.backup_directory.exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn restore_preflight_changed_backup_preserves_both_trees_until_repaired() {
        for relative in ["cfg_original/config.cfg", "custom_original/hitsound/sound/ui/hitsound.wav",
            "hitsounds_original/hitsound/sound/ui/hitsound.wav"] {
            let root = recovery_test_root("restore-preflight-changed");
            let game = root.join("tf");
            let pointer = root.join("active.json");
            write_profile_fixture(&game);
            let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
                &profile_test_settings(), vec![], &pointer).unwrap();
            let changed = session.backup_directory.join(relative);
            let original = fs::read(&changed).unwrap();
            fs::write(&changed, b"external change or corruption").unwrap();
            let current_cfg = profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap();
            let current_custom = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
            let backups = profile_tree_fingerprint(&session.backup_directory, &[]).unwrap();

            assert!(restore_recording_profile_at(&session, &pointer).is_err());
            assert!(pointer.is_file());
            assert_eq!(profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap(), current_cfg);
            assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), current_custom);
            assert_eq!(profile_tree_fingerprint(&session.backup_directory, &[]).unwrap(), backups);
            assert_eq!(fs::read(&changed).unwrap(), b"external change or corruption");

            // Simulate the user resolving the discrepancy; ordinary recovery can retry.
            fs::write(&changed, original).unwrap();
            restore_recording_profile_at(&session, &pointer).unwrap();
            assert!(!pointer.exists());
            assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"bind q slot2");
            assert_eq!(fs::read(game.join("custom/hitsound/sound/ui/hitsound.wav")).unwrap(), b"original hitsound");
            restore_recording_profile_at(&session, &pointer).unwrap();
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn restore_preflight_missing_backup_does_not_consume_other_originals() {
        let root = recovery_test_root("restore-preflight-missing");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).unwrap();
        let cfg_backup = session.backup_directory.join("cfg_original");
        let retained = root.join("misplaced original cfg");
        fs::rename(&cfg_backup, &retained).unwrap();
        let current = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
        assert!(restore_recording_profile_at(&session, &pointer).is_err());
        assert!(session.backup_directory.join("custom_original").is_dir());
        assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), current);
        assert!(pointer.is_file());
        fs::rename(&retained, &cfg_backup).unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_preflight_partial_restore_preserves_new_edits_and_remaining_backup() {
        let root = recovery_test_root("restore-preflight-partial");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).unwrap();
        restore_original_directory(&game.join("cfg"), &session.backup_directory.join("cfg_original"), true).unwrap();
        fs::write(game.join("cfg/config.cfg"), b"new user edit after interrupted recovery").unwrap();
        assert!(restore_recording_profile_at(&session, &pointer).is_err());
        assert!(session.backup_directory.join("custom_original").is_dir());
        assert!(pointer.is_file());
        assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"new user edit after interrupted recovery");
        fs::write(game.join("cfg/config.cfg"), b"bind q slot2").unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_preflight_accepts_valid_partial_restoration_in_either_order() {
        for (folder, backup) in [("cfg", "cfg_original"), ("custom", "custom_original")] {
            let root = recovery_test_root("restore-preflight-valid-partial");
            let game = root.join("tf");
            let pointer = root.join("active.json");
            write_profile_fixture(&game);
            let cfg_hash = profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap();
            let custom_hash = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
            let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
                &profile_test_settings(), vec![], &pointer).unwrap();
            restore_original_directory(&game.join(folder), &session.backup_directory.join(backup), true).unwrap();
            restore_recording_profile_at(&session, &pointer).unwrap();
            assert_eq!(profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap(), cfg_hash);
            assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), custom_hash);
            assert!(!pointer.exists());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn restore_preflight_maps_temporary_exclusions_into_backup_tree() {
        let root = recovery_test_root("restore-preflight-exclusions");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        let temporary = game.join("cfg/tf2_demo_toolkit_batch/test");
        fs::create_dir_all(&temporary).unwrap();
        fs::write(temporary.join("start.cfg"), b"generated setup").unwrap();
        let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![temporary.clone()], &pointer).unwrap();
        fs::write(session.backup_directory.join("cfg_original/tf2_demo_toolkit_batch/test/start.cfg"),
            b"different generated content").unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"bind q slot2");
        assert!(!temporary.exists());
        assert!(!pointer.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_preflight_preserves_legacy_recovery_without_fingerprints() {
        let root = recovery_test_root("restore-preflight-legacy");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        let mut session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).unwrap();
        session.original_cfg_fingerprint = None;
        session.original_custom_fingerprint = None;
        write_active_profile(&session, &pointer).unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"bind q slot2");
        assert_eq!(fs::read(game.join("custom/hitsound/sound/ui/hitsound.wav")).unwrap(), b"original hitsound");
        assert!(!pointer.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn restore_retry_keeps_already_restored_folders_and_verifies_their_contents() {
        let root = recovery_test_root("restore-retry");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        let session = stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).unwrap();
        let mut newer = session.clone();
        newer.session_id = "newer-session".into();
        write_active_profile(&newer, &pointer).unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        assert!(!game.join("cfg/autoexec.cfg").exists());
        assert!(session.backup_directory.join("cfg_original").is_dir());
        write_active_profile(&session, &pointer).unwrap();
        // Simulate a prior restore reaching the verification step before failing.
        restore_original_directory(&game.join("custom"), &session.backup_directory.join("custom_original"), true).unwrap();
        restore_original_directory(&game.join("cfg"), &session.backup_directory.join("cfg_original"), true).unwrap();
        fs::write(game.join("cfg/config.cfg"), "unexpected content").unwrap();
        assert!(restore_recording_profile_at(&session, &pointer).is_err());
        assert!(pointer.exists());
        assert_eq!(fs::read(game.join("cfg/config.cfg")).unwrap(), b"unexpected content");
        assert!(game.join("custom/mastercomfig.vpk").is_file());
        fs::write(game.join("cfg/config.cfg"), "bind q slot2").unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        assert!(!pointer.exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn failed_staging_rolls_back_and_fresh_install_restores_absent_folders() {
        let root = recovery_test_root("profile-rollback");
        let game = root.join("tf");
        let pointer = root.join("active.json");
        write_profile_fixture(&game);
        fs::write(game.join("custom/invalid.vpk"), "invalid archive").unwrap();
        let original_cfg = profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap();
        let original_custom = profile_tree_fingerprint(&game.join("custom"), &[]).unwrap();
        assert!(stage_recording_profile_at(&game, "test", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).is_err());
        assert_eq!(profile_tree_fingerprint(&game.join("cfg"), &[]).unwrap(), original_cfg);
        assert_eq!(profile_tree_fingerprint(&game.join("custom"), &[]).unwrap(), original_custom);
        assert!(!pointer.exists());
        let fresh = root.join("fresh-tf");
        let session = stage_recording_profile_at(&fresh, "fresh", "tf2tk_test_nonexistent.exe",
            &profile_test_settings(), vec![], &pointer).unwrap();
        restore_recording_profile_at(&session, &pointer).unwrap();
        assert!(!fresh.join("cfg").exists());
        assert!(!fresh.join("custom").exists());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn custom_archive_config_filter_covers_rc_cfg_paths_and_multipart_archives() {
        let root = recovery_test_root("vpk-filter");
        let source = root.join("source");
        let destination = root.join("working");
        fs::create_dir_all(&source).unwrap();
        for (name, extension, directory) in [
            ("rc.vpk", "RC", " "), ("path.vpk", "txt", "CFG/overrides"),
            ("mastercomfig_dir.vpk", "cfg", " "), ("hud_dir.vpk", "res", "resource/ui"),
        ] { fs::write(source.join(name), test_vpk(extension, directory, 2)).unwrap(); }
        fs::write(source.join("mastercomfig_000.vpk"), "config data").unwrap();
        fs::write(source.join("hud_000.vpk"), "cosmetic data").unwrap();
        copy_recording_cosmetics(&source, &destination).unwrap();
        assert_eq!(fs::read_dir(&destination).unwrap().count(), 2);
        assert!(destination.join("hud_dir.vpk").is_file());
        assert!(destination.join("hud_000.vpk").is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn all_generated_manual_aliases_fit_the_engine_name_limit() {
        let candidate = Candidate::default();
        let cfg = manual_hotkey_cfg(&candidate, 53835, "demos/tf2_demo_toolkit_manual/test.dem", &AppSettings::default());
        // Check nested definitions too, not only the first alias on each line.
        for definition in cfg.split("alias ").skip(1) {
            let name = definition.split_whitespace().next().unwrap();
            assert!(name.len() < 32, "Source rejects alias {name} ({} bytes)", name.len());
        }
        assert!(cfg.contains("alias tf2tk_wait_unavailable "));
        assert!(cfg.contains("alias tf2tk_restore_path_do "));
    }

    #[test]
    fn interrupted_legacy_profiles_keep_their_original_restore_names() {
        let profile: RecordingProfileSession = serde_json::from_value(serde_json::json!({
            "session_id":"legacy", "game_directory":"tf", "backup_directory":"tf/backup",
            "original_custom_existed":true, "original_profile_existed":false,
            "original_profile_cfg_existed":false, "isolated_custom":false,
            "tf_process_name":"tf_win64.exe"
        })).unwrap();
        assert_eq!(profile.profile_folder, "tf2fragdemohelper_recording");
        assert_eq!(profile.profile_cfg, "tf2fragdemohelper_recording_profile.cfg");
        assert_eq!(profile.offline_cfg, "tf2fragdemohelper_offline.cfg");
    }

    fn recovery_test_root(name: &str) -> PathBuf {
        let unique = Utc::now().timestamp_nanos_opt().unwrap_or_default();
        let root = std::env::temp_dir().join(format!(
            "tf2frag-recovery-{name}-{}-{unique}",
            std::process::id(),
        ));
        fs::create_dir_all(&root).expect("create recovery test root");
        root
    }

    #[test]
    fn primary_tag_creates_a_readable_output_category() {
        let candidate = Candidate {
            tags: vec!["confirmed_airshot".into()],
            primary_tag: "confirmed_airshot".into(),
            ..Candidate::default()
        };
        assert_eq!(candidate_output_category(&candidate), "Confirmed Airshot");
    }

    #[test]
    fn director_session_keeps_tick_tags_and_available_victim_names_together() {
        let candidate = Candidate {
            candidate_id: "r1-p2-t12000".into(),
            source_demo: r"C:\demos\match.dem".into(),
            map_name: "cp_process_final".into(),
            point_of_kill_ticks: vec![12_000, 12_060],
            tick_tags: vec![
                crate::models::TickTagGroup {
                    demo_tick: 12_000,
                    tags: vec!["confirmed_airshot".into()],
                    ..crate::models::TickTagGroup::default()
                },
                crate::models::TickTagGroup {
                    demo_tick: 12_060,
                    tags: vec!["medic_pick".into()],
                    ..crate::models::TickTagGroup::default()
                },
            ],
            sequence_tags: vec!["multi_kill".into()],
            kills: vec![
                json!({"demo_tick": 12_000, "victim_name": "Alice"}),
                json!({"demo_tick": 12_060}),
            ],
            ..Candidate::default()
        };
        let output = Path::new(r"C:\captures\candidate");
        let campath = output.join("match__candidate__camera_path.xml");
        let session = build_director_session(
            &candidate,
            11_000,
            13_000,
            output,
            &campath,
            Path::new(r"C:\Team Fortress 2\tf\tf2_demo_toolkit_recording.log"),
            Path::new(r"C:\Team Fortress 2\tf\cfg"),
            &AppSettings::default(),
            DirectorControl::HotkeysOnly,
        );

        session.validate().unwrap();
        assert_eq!(session.cues.len(), 2);
        assert_eq!(session.cues[0].tags, vec!["Airshot"]);
        assert_eq!(session.cues[0].victims, vec!["Alice"]);
        assert!(session.cues[1].victims.is_empty());
        assert_eq!(session.whole_candidate_tags, vec!["multi kill"]);
        assert_eq!(session.shortcuts.len(), 19);
        assert_eq!(session.shortcuts[0].key, "[");
        assert_eq!(session.shortcuts[7].label, "MIRV camera");
        assert_eq!(session.campath_file, campath);
        assert_eq!(session.shortcuts[10].key, "/");
        assert_eq!(session.shortcuts[10].label, "Show / hide campath + IDs");
        assert_eq!(session.shortcuts[15].key, "F8");
        assert_eq!(session.shortcuts[15].label, "Load campath XML");
        assert_eq!(session.shortcuts[16].key, "'");
        assert_eq!(session.shortcuts[16].label, "Emergency action fallback");
        assert_eq!(session.shortcuts[17].key, "C");
        assert_eq!(session.shortcuts[18].key, "F11");
        assert_eq!(
            session.shortcuts[18].label,
            "Focus Director / return to TF2"
        );
        assert_eq!(session.telemetry_marker_prefix, DIRECTOR_TICK_MARKER_PREFIX);
    }

    #[test]
    fn categorized_videos_are_found_during_recording_reconciliation() {
        let root = recovery_test_root("categorized-output");
        let video = root
            .join("Videos")
            .join("Confirmed Airshot")
            .join("clip.mp4");
        fs::create_dir_all(video.parent().unwrap()).expect("create category folder");
        fs::write(&video, b"video").expect("write categorized video");

        assert_eq!(final_recording_outputs(&root), vec![video]);
        fs::remove_dir_all(root).expect("remove categorized output root");
    }

    fn reliability_candidate(root: &Path, demo_name: &str, bytes: &[u8]) -> Candidate {
        let demo = root.join(demo_name);
        fs::write(&demo, bytes).unwrap();
        Candidate {
            source_demo: demo.to_string_lossy().into_owned(),
            candidate_id: "same-candidate".into(),
            attacker_user_id: 7,
            clip_start_tick: 100,
            clip_end_tick: 200,
            point_of_kill_ticks: vec![120, 180],
            ..Candidate::default()
        }
    }

    fn reliability_index(root: &Path) -> RecordingIndex {
        RecordingIndex::load_from_path(&root.join("index.ndjson"), 1_000_000, 100)
    }

    fn reliability_video(root: &Path, name: &str) -> PathBuf {
        let path = root.join("Videos").join("Multi Kill").join(name);
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(&path, b"fixture media bytes, not playable video").unwrap();
        path
    }

    #[test]
    fn identical_selected_rows_queue_once_without_merging_distinct_candidates() {
        let root = recovery_test_root("duplicate-selected-rows");
        let candidate = reliability_candidate(&root, "match.dem", b"fixture demo");
        let mut distinct_candidate = candidate.clone();
        distinct_candidate.candidate_id = "overlapping-candidate".into();
        let mut distinct_perspective = candidate.clone();
        distinct_perspective.demo_context.pov_player_user_id = Some(11);
        let candidates = [
            candidate.clone(),
            candidate,
            distinct_candidate,
            distinct_perspective,
        ];
        let selected = [true; 4];
        let index = reliability_index(&root);
        let snapshot = index.selection_snapshot(&candidates, &selected);
        assert_eq!(snapshot.recorded, [false; 4]);
        for skip_recorded in [false, true] {
            let queue = snapshot.candidates(skip_recorded);
            assert_eq!(queue.len(), 3);
            assert_eq!(queue[0].candidate_id, "same-candidate");
            assert_eq!(queue[1].candidate_id, "overlapping-candidate");
            assert_eq!(queue[2].demo_context.pov_player_user_id, Some(11));
        }
        let settings = AppSettings {
            recording_output_directory: root.clone(),
            ..AppSettings::default()
        };
        let estimate = estimate_recording_space(&candidates, &settings).unwrap();
        let queued_estimate =
            estimate_recording_space(&snapshot.candidates(false), &settings).unwrap();
        assert_eq!(estimate.clip_count, 3);
        assert_eq!(estimate.frame_count, queued_estimate.frame_count);
        assert_eq!(estimate.required_free_bytes, queued_estimate.required_free_bytes);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_foreign_recording_token_cannot_fall_back_to_matching_ticks() {
        let root = recovery_test_root("foreign-recording-token");
        let a = reliability_candidate(&root, "a.dem", b"demo A");
        let b = reliability_candidate(&root, "b.dem", b"demo B");
        let key = recording_key(&a).unwrap();
        let video = reliability_video(&root, &format!(
            "a__same-candidate__t100-200__k{}.mp4", recording_key_token(&key)
        ));
        let mut index = reliability_index(&root);
        assert_eq!(index.reconcile_output_root(&[b.clone()], &root), 0);
        assert!(!index.is_recorded_indexed(&b));
        assert_eq!(index.reconcile_output_root(&[a.clone()], &root), 1);
        assert!(index.is_recorded_indexed(&a));
        assert!(video.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_recording_token_requires_an_exact_field() {
        let root = recovery_test_root("recording-token-boundary");
        let candidate = reliability_candidate(&root, "demo.dem", b"demo");
        let key = recording_key(&candidate).unwrap();
        for suffix in ["f", "-other", "_invalid"] {
            let path = reliability_video(&root, &format!(
                "demo__same-candidate__t100-200__k{}{suffix}.mp4", recording_key_token(&key)
            ));
            let mut index = reliability_index(&root);
            assert_eq!(index.reconcile_output_root(&[candidate.clone()], &root), 0, "{suffix}");
            fs::remove_file(path).unwrap();
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_legacy_and_suffixed_outputs_remain_discoverable() {
        for name_kind in ["legacy", "modern", "suffix", "frames"] {
            let root = recovery_test_root(name_kind);
            let candidate = reliability_candidate(&root, "demo.dem", b"demo");
            let key = recording_key(&candidate).unwrap();
            let base = format!("demo__same-candidate__t100-200__k{}", recording_key_token(&key));
            if name_kind == "frames" {
                let frames = root.join("Image Sequences").join(&base).join("Frames");
                fs::create_dir_all(&frames).unwrap();
                fs::write(frames.join("00001.tga"), b"frame fixture").unwrap();
            } else {
                let name = match name_kind {
                    "legacy" => "001_same-candidate_t100-200.mp4".into(),
                    "suffix" => format!("{base}_2.mp4"),
                    _ => format!("{base}.mp4"),
                };
                reliability_video(&root, &name);
            }
            let mut index = reliability_index(&root);
            assert_eq!(index.reconcile_output_root(&[candidate.clone()], &root), 1, "{name_kind}");
            assert_eq!(index.reconcile_output_root(&[candidate.clone()], &root), 0);
            assert!(reliability_index(&root).is_recorded_indexed(&candidate));
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn reliability_failed_index_write_does_not_publish_recorded_status() {
        let root = recovery_test_root("failed-index-write");
        let candidate = reliability_candidate(&root, "demo.dem", b"demo");
        let video = reliability_video(&root, "video.mp4");
        let mut index = reliability_index(&root);
        // A directory at the index filename fails portably, even when tests run as root.
        fs::create_dir(&index.path).unwrap();
        assert!(index.register(&candidate, video.clone()).is_err());
        assert!(!index.is_recorded_indexed(&candidate));
        assert!(video.is_file());
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_old_false_match_is_not_recorded_or_a_replacement_target() {
        let root = recovery_test_root("old-false-match");
        let a = reliability_candidate(&root, "a.dem", b"demo A");
        let b = reliability_candidate(&root, "b.dem", b"demo B");
        let key = recording_key(&a).unwrap();
        let video = reliability_video(&root, &format!(
            "a__same-candidate__t100-200__k{}.mp4", recording_key_token(&key)
        ));
        let mut index = reliability_index(&root);
        // Reproduce an index persisted by the old name/tick fallback.
        index.register(&b, video.clone()).unwrap();
        let reloaded = reliability_index(&root);
        assert!(!reloaded.is_recorded_indexed(&b));
        assert!(reloaded.existing_outputs(&b).is_empty());
        assert!(video.exists());
        // Repair by discovering the correctly attributed output, without deleting data.
        assert_eq!(index.reconcile_output_root(&[a.clone(), b.clone()], &root), 1);
        assert!(index.is_recorded_indexed(&a));
        assert!(!index.is_recorded_indexed(&b));
        let b_key = recording_key(&b).unwrap();
        reliability_video(&root, &format!(
            "b__same-candidate__t100-200__k{}.mp4", recording_key_token(&b_key)
        ));
        assert_eq!(index.reconcile_output_root(&[b.clone()], &root), 1);
        assert!(reliability_index(&root).is_recorded_indexed(&b));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_selection_refreshes_deleted_outputs_and_preserves_choices() {
        let root = recovery_test_root("selection-refresh");
        let mut candidates = Vec::new();
        let mut index = reliability_index(&root);
        let mut videos = Vec::new();
        for (number, bytes) in [b"first".as_slice(), b"second", b"third"].iter().enumerate() {
            let mut candidate = reliability_candidate(&root, &format!("{number}.dem"), bytes);
            candidate.candidate_id = format!("candidate-{number}");
            let video = reliability_video(&root, &format!("{number}.mp4"));
            index.register(&candidate, video.clone()).unwrap();
            videos.push(video);
            candidates.push(candidate);
        }
        let selected = vec![true, true, false];
        let all_recorded = index.selection_snapshot(&candidates, &selected);
        assert_eq!(all_recorded.recorded_count(), 2);
        assert!(all_recorded.candidates(true).is_empty());
        assert_eq!(all_recorded.candidates(false).len(), 2);

        fs::remove_file(&videos[0]).unwrap();
        let mixed = index.selection_snapshot(&candidates, &selected);
        assert_eq!(mixed.recorded, vec![false, true, true]);
        assert_eq!(mixed.recorded_count(), 1);
        assert_eq!(mixed.candidates(true)[0].candidate_id, "candidate-0");
        assert_eq!(mixed.candidates(false).len(), 2);
        // No/Yes/Cancel decisions do not change the underlying user's selection.
        assert_eq!(selected, vec![true, true, false]);
        assert_eq!(mixed.candidates(true).len(), 1);
        assert!(index.selection_snapshot(&candidates, &[]).candidates(false).is_empty());

        // Empty artifacts are not recorded, just like absent artifacts.
        fs::write(&videos[1], b"").unwrap();
        let none_recorded = index.selection_snapshot(&candidates, &selected);
        assert_eq!(none_recorded.recorded_count(), 0);
        assert_eq!(none_recorded.candidates(true).len(), 2);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_copied_demo_and_renamed_media_keep_their_recording() {
        let root = recovery_test_root("relocated-output");
        let candidate = reliability_candidate(&root, "original.dem", b"portable demo content");
        let old_output = reliability_video(&root, "original.mp4");
        let mut index = reliability_index(&root);
        index.register(&candidate, old_output.clone()).unwrap();
        let copy = reliability_candidate(&root, "copied.dem", b"portable demo content");
        assert!(index.is_recorded_indexed(&copy));

        let alternate = root.join("other output root");
        let renamed = alternate.join("Videos").join("My renamed clip.mp4");
        fs::create_dir_all(renamed.parent().unwrap()).unwrap();
        fs::rename(&old_output, &renamed).unwrap();
        assert!(!index.is_recorded_indexed(&copy));
        index.reconcile_output_root(&[copy.clone()], &alternate);
        assert!(index.is_recorded_indexed(&copy));
        assert!(reliability_index(&root).is_recorded_indexed(&candidate));
        assert_eq!(index.existing_outputs(&copy), vec![renamed]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reliability_legacy_index_keys_remain_readable() {
        let root = recovery_test_root("legacy-index-key");
        let candidate = reliability_candidate(&root, "old.dem", b"legacy demo");
        let output = reliability_video(&root, "001_same-candidate_t100-200.mp4");
        let mut index = reliability_index(&root);
        index.store_entry(RecordingEntry {
            recording_key: legacy_recording_key(&candidate).unwrap(),
            output_path: output.clone(),
            ..RecordingEntry::default()
        }).unwrap();
        assert!(reliability_index(&root).is_recorded_indexed(&candidate));
        assert_eq!(index.existing_outputs(&candidate), vec![output]);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconciliation_skips_foreign_tokens_and_ambiguous_fingerprint_matches() {
        let root = recovery_test_root("reconciliation-fingerprint-identity");
        let candidate = reliability_candidate(&root, "a.dem", b"demo A");
        let foreign_candidate = reliability_candidate(&root, "b.dem", b"demo B");
        let foreign_key = recording_key(&foreign_candidate).unwrap();
        let original = reliability_video(&root, "original.mp4");
        let mut index = reliability_index(&root);
        index.register(&candidate, original.clone()).unwrap();
        let fingerprint = file_fingerprint(&original).unwrap();
        fs::rename(&original, root.join("preserved.mp4")).unwrap();

        let foreign = reliability_video(&root, &format!(
            "b__same-candidate__t100-200__k{}.mp4", recording_key_token(&foreign_key)
        ));
        assert_eq!(file_fingerprint(&foreign).unwrap(), fingerprint);
        let before = fs::read(&index.path).unwrap();
        let candidates = std::slice::from_ref(&candidate);
        assert_eq!(index.reconcile_output_root(candidates, &root), 0);
        assert_eq!(fs::read(&index.path).unwrap(), before);
        assert!(!reliability_index(&root).is_recorded_indexed(&candidate));

        let renamed = reliability_video(&root, "renamed.mp4");
        let duplicate = reliability_video(&root, "another-copy.mp4");
        assert_eq!(index.reconcile_output_root(candidates, &root), 0);
        assert_eq!(fs::read(&index.path).unwrap(), before);
        assert!(!reliability_index(&root).is_recorded_indexed(&candidate));

        fs::rename(&duplicate, root.join("another-copy.mp4")).unwrap();
        index.reconcile_output_root(candidates, &root);
        let mut reloaded = reliability_index(&root);
        assert_eq!(reloaded.existing_outputs(&candidate), [renamed.clone()]);
        let after = fs::read(&index.path).unwrap();
        assert!(after.starts_with(&before));
        assert_ne!(after, before);
        assert_eq!(reloaded.reconcile_output_root(candidates, &root), 0);
        assert_eq!(fs::read(&index.path).unwrap(), after);
        assert_eq!(file_fingerprint(&renamed).unwrap(), fingerprint);
        assert_eq!(file_fingerprint(&foreign).unwrap(), fingerprint);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconciliation_cannot_supersede_newer_entry_with_either_discovery_method() {
        for by_name in [false, true] {
            let root = recovery_test_root("reconciliation-stale-index");
            let candidate = reliability_candidate(&root, "a.dem", b"demo A");
            let key = recording_key(&candidate).unwrap();
            let old = reliability_video(&root, "original.mp4");
            let mut index = reliability_index(&root);
            index.register(&candidate, old.clone()).unwrap();
            let alternate = root.join("prior-output");
            let name = if by_name {
                format!("a__same-candidate__t100-200__k{}.mp4", recording_key_token(&key))
            } else {
                "renamed-original.mp4".into()
            };
            let relocated = reliability_video(&alternate, &name);
            fs::rename(&old, root.join("preserved.mp4")).unwrap();
            let discoveries = index.scan_output_root(std::slice::from_ref(&candidate), &alternate);
            assert_eq!(discoveries.0.len(), 1);
            assert_eq!(discoveries.0[0].entry.output_path, relocated);
            assert_eq!(discoveries.0[0].found_by_name, by_name);

            let newer = reliability_video(&root.join("current-output"), "completed-newer.mp4");
            fs::write(&newer, b"newer completed recording").unwrap();
            let mut writer = reliability_index(&root);
            writer.register(&candidate, newer.clone()).unwrap();
            let after_newer = fs::read(&index.path).unwrap();
            assert_eq!(index.commit_reconciliation(discoveries), 0);
            assert_eq!(index.existing_outputs(&candidate), [newer.clone()]);
            assert_eq!(reliability_index(&root).existing_outputs(&candidate), [newer]);
            assert_eq!(fs::read(&index.path).unwrap(), after_newer);
            assert!(relocated.is_file());
            fs::remove_dir_all(root).unwrap();
        }
    }

    #[test]
    fn reconciliation_cannot_relink_a_legacy_key_after_portable_recording() {
        let root = recovery_test_root("reconciliation-legacy-stale");
        let candidate = reliability_candidate(&root, "a.dem", b"demo A");
        let legacy_key = legacy_recording_key(&candidate).unwrap();
        let old = reliability_video(&root, "original.mp4");
        let mut index = reliability_index(&root);
        index.store_entry(RecordingEntry {
            recording_key: legacy_key.clone(),
            output_path: old.clone(),
            output_fingerprint: file_fingerprint(&old).unwrap(),
            ..RecordingEntry::default()
        }).unwrap();
        let alternate = root.join("old-output");
        reliability_video(&alternate, "renamed-original.mp4");
        fs::rename(&old, root.join("preserved.mp4")).unwrap();
        let discoveries = index.scan_output_root(std::slice::from_ref(&candidate), &alternate);
        assert_eq!(discoveries.0.len(), 1);
        assert_eq!(discoveries.0[0].entry.recording_key, legacy_key);

        let newer = reliability_video(&root, "newer-portable.mp4");
        let mut writer = reliability_index(&root);
        writer.register(&candidate, newer.clone()).unwrap();
        let after_newer = fs::read(&index.path).unwrap();
        assert_eq!(index.commit_reconciliation(discoveries), 0);
        let reloaded = reliability_index(&root);
        assert_eq!(reloaded.entries[&legacy_key].output_path, old);
        assert_eq!(reloaded.existing_outputs(&candidate), [newer]);
        assert_eq!(fs::read(&index.path).unwrap(), after_newer);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconciliation_rejects_a_discovered_file_changed_before_commit() {
        let root = recovery_test_root("reconciliation-changed-media");
        let candidate = reliability_candidate(&root, "a.dem", b"demo A");
        let old = reliability_video(&root, "original.mp4");
        let mut index = reliability_index(&root);
        index.register(&candidate, old.clone()).unwrap();
        fs::rename(&old, root.join("preserved.mp4")).unwrap();
        let relocated = reliability_video(&root, "renamed-original.mp4");
        let discoveries = index.scan_output_root(std::slice::from_ref(&candidate), &root);
        assert_eq!(discoveries.0.len(), 1);

        let different = b"changed after the scan";
        fs::write(&relocated, different).unwrap();
        let baseline = fs::read(&index.path).unwrap();
        assert_eq!(index.commit_reconciliation(discoveries), 0);
        assert_eq!(fs::read(&index.path).unwrap(), baseline);
        assert!(!reliability_index(&root).is_recorded_indexed(&candidate));
        assert_eq!(fs::read(relocated).unwrap(), different);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recording_selection_detects_different_rows_with_the_same_recorded_count() {
        let root = recovery_test_root("recording-prompt-changed-set");
        let candidates = [
            reliability_candidate(&root, "a.dem", b"demo A"),
            reliability_candidate(&root, "b.dem", b"demo B"),
        ];
        let a = reliability_video(&root, "a.mp4");
        let b = reliability_video(&root, "b.mp4");
        let mut index = reliability_index(&root);
        index.register(&candidates[0], a.clone()).unwrap();
        index.register(&candidates[1], b.clone()).unwrap();
        fs::rename(&b, root.join("temporarily-missing-b.mp4")).unwrap();
        let before = index.selection_snapshot(&candidates, &[true, true]);
        assert!(before.same_selected_recordings(&index.selection_snapshot(&candidates, &[true, true])));

        fs::rename(&a, root.join("temporarily-missing-a.mp4")).unwrap();
        fs::rename(root.join("temporarily-missing-b.mp4"), &b).unwrap();
        let after = index.selection_snapshot(&candidates, &[true, true]);
        assert_eq!(before.recorded, [true, false]);
        assert_eq!(after.recorded, [false, true]);
        assert_eq!(before.recorded_count(), after.recorded_count());
        assert!(!before.same_selected_recordings(&after));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn reconciliation_appends_after_a_truncated_index_row() {
        let root = recovery_test_root("reconciliation-truncated-row");
        let candidate = reliability_candidate(&root, "demo.dem", b"demo");
        reliability_video(&root, "001_same-candidate_t100-200.mp4");
        let mut index = reliability_index(&root);
        let prefix = b"{\"incomplete\":";
        fs::write(&index.path, prefix).unwrap();
        assert_eq!(index.reconcile_output_root(&[candidate.clone()], &root), 1);
        assert!(reliability_index(&root).is_recorded_indexed(&candidate));
        assert!(fs::read(&index.path).unwrap().starts_with(prefix));
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn encoded_video_transfer_interruption_leaves_no_new_output() {
        assert_encoded_video_transfer_retry(false);
    }

    #[test]
    fn encoded_video_transfer_interruption_preserves_existing_output() {
        assert_encoded_video_transfer_retry(true);
    }

    fn assert_encoded_video_transfer_retry(existing_output: bool) {
        let root = recovery_test_root("encoded-transfer");
        let source = root.join("source.mp4");
        let output_root = root.join("output");
        let category = output_root.join("Videos/Uncategorized");
        fs::create_dir_all(&category).unwrap();
        let destination = category.join("clip.mp4");
        let complete_bytes = b"complete muxed video fixture";
        fs::write(&source, complete_bytes).unwrap();
        if existing_output {
            fs::write(&destination, b"old recording fixture").unwrap();
        }

        for _ in 0..2 {
            let result = copy_encoded_recording(&source, &destination, |_, copy_target| {
                fs::write(copy_target, b"partial bytes")?;
                Err(io::Error::other("simulated interrupted copy"))
            });
            assert_eq!(result.unwrap_err().to_string(), "simulated interrupted copy");
            assert_eq!(fs::read(&source).unwrap(), complete_bytes);
            if existing_output {
                assert_eq!(fs::read(&destination).unwrap(), b"old recording fixture");
            } else {
                assert!(!output_still_exists(&destination), "partial copy became a recording");
                assert!(final_recording_outputs(&output_root).is_empty());
            }
            assert_eq!(fs::read_dir(&category).unwrap().count(), usize::from(existing_output));
        }

        copy_encoded_recording(&source, &destination, |from, to| {
            let copied = fs::copy(from, to)?;
            if existing_output {
                assert_eq!(fs::read(&destination).unwrap(), b"old recording fixture");
            } else {
                assert!(!destination.exists());
            }
            assert_eq!(fs::read(&source).unwrap(), complete_bytes);
            Ok(copied)
        })
        .unwrap();
        assert_eq!(fs::read(&destination).unwrap(), complete_bytes);
        assert!(!source.exists());
        assert_eq!(fs::read_dir(&category).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn image_finalization_only_moves_matching_capture_files() {
        let root = recovery_test_root("image-capture-files");
        let game = root.join("tf");
        fs::create_dir(&game).unwrap();
        let frames = root.join("output/Frames");
        let audio = root.join("output/Audio");
        let clip = prepared_clip_from_manifest(&StoredRecordingClip {
            candidate_id: "image-fixture".into(),
            recording_identifier: "image-fixture".into(),
            native_capture_base: "capture".into(),
            frames_path: Some(frames.clone()),
            audio_path: Some(audio.clone()),
            ..StoredRecordingClip::default()
        });
        fs::write(game.join("capture0001.tga"), b"frame").unwrap();
        fs::write(game.join("capture.wav"), b"audio").unwrap();
        let unrelated = game.join("capture_notes.txt");
        fs::write(&unrelated, b"notes").unwrap();
        let matching_directory = game.join("capture_old.tga");
        fs::create_dir(&matching_directory).unwrap();

        let output = finalize_image_sequence(&clip, &game).unwrap();
        assert_eq!(output, root.join("output"));
        assert_eq!(fs::read(frames.join("frame0001.tga")).unwrap(), b"frame");
        assert_eq!(fs::read(audio.join("image-fixture.wav")).unwrap(), b"audio");
        assert_eq!(fs::read(unrelated).unwrap(), b"notes");
        assert!(matching_directory.is_dir());
        assert_eq!(fs::read_dir(&frames).unwrap().count(), 1);
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn legacy_image_manifest_without_capture_prefix_does_not_claim_files() {
        let root = recovery_test_root("image-capture-missing-prefix");
        let clip = prepared_clip_from_manifest(&StoredRecordingClip::default());
        let settings = AppSettings {
            recording_format: "TGA Image Sequence".into(),
            ..AppSettings::default()
        };
        let unrelated = root.join("other_capture0001.tga");
        fs::write(&unrelated, b"frame").unwrap();
        assert!(!capture_artifacts_exist(&clip, &root, &settings));
        assert_eq!(fs::read(unrelated).unwrap(), b"frame");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_finalize_failure_does_not_index_a_fallback() {
        assert_failed_recovery_preserves_recordings(false);
    }

    #[test]
    fn recovery_finalize_failure_does_not_replace_previous_output() {
        assert_failed_recovery_preserves_recordings(true);
    }

    fn assert_failed_recovery_preserves_recordings(replace_existing: bool) {
        let root = recovery_test_root("failed-finalization");
        let session = root.join("tf2_demo_toolkit_batch_pending");
        let game = root.join("tf");
        fs::create_dir_all(&session).unwrap();
        fs::create_dir_all(&game).unwrap();
        let capture_base = image_sequence::capture_base("tf2_demo_toolkit_batch_pending", 1);
        let source_frame = game.join(format!("{capture_base}0000.tga"));
        fs::write(&source_frame, b"source frame fixture").unwrap();
        let fallback = root.join("fallback.tga");
        fs::write(&fallback, b"fallback fixture").unwrap();
        let previous = root.join("previous.tga");
        let recording_index_path = root.join("index.ndjson");
        let recording_key = "recovery-fixture-key";
        if replace_existing {
            fs::write(&previous, b"previous recording fixture").unwrap();
            reliability_index(&root)
                .store_entry(RecordingEntry {
                    recording_key: recording_key.into(),
                    candidate_id: "recovery-fixture".into(),
                    output_path: previous.clone(),
                    ..RecordingEntry::default()
                })
                .unwrap();
        }
        let original_index = replace_existing.then(|| fs::read(&recording_index_path).unwrap());

        let manifest_path = session.join("recording_manifest.json");
        write_json_atomic(
            &manifest_path,
            &json!({
                "output_format": "TGA Image Sequence",
                "game_directory": game,
                "image_completion_version": image_sequence::VERSION,
                "clips": [{
                    "order": 1,
                    "candidate_id": "recovery-fixture",
                    "recording_key": recording_key,
                    "recording_identifier": "fixture-identifier",
                    "native_capture_base": capture_base,
                    "expected_output_path": fallback,
                    "replace_existing": replace_existing,
                    "status": "Capturing"
                }]
            }),
        )
        .unwrap();
        fs::write(
            session.join("tf2_console.log"),
            format!("TF2FRAG_IMAGE_START_{capture_base}\nTF2FRAG_IMAGE_END_{capture_base}\nStopped recording movie...\nTF2FRAG_IMAGE_FINALIZED_{capture_base}\n"),
        ).unwrap();

        let settings = AppSettings::default();
        let expected_error = "invalid image sequence destination";
        for _ in 0..2 {
            let mut report = RecordingRecoveryReport::default();
            recover_one_recording_session_with_index(
                &session,
                &settings,
                &mut report,
                &recording_index_path,
            );
            assert_eq!(report.errors, [format!("recovery-fixture: {expected_error}")]);
            assert_eq!(report.retained_sessions, 1);
            assert_eq!(report.removed_sessions, 0);
            assert_eq!(report.recovered_clips, 0);

            let index = reliability_index(&root);
            if replace_existing {
                assert_eq!(index.entries[recording_key].output_path, previous);
                assert_eq!(fs::read(&previous).unwrap(), b"previous recording fixture");
                assert_eq!(
                    fs::read(&recording_index_path).unwrap().as_slice(),
                    original_index.as_deref().unwrap()
                );
            } else {
                assert!(index.entries.is_empty(), "failed recovery indexed the fallback");
                assert!(!recording_index_path.exists());
            }
            assert_eq!(report.indexed_clips, 0);

            let manifest: serde_json::Value =
                serde_json::from_slice(&fs::read(&manifest_path).unwrap()).unwrap();
            let clip = &manifest["clips"][0];
            assert_eq!(manifest["batch_status"], "RecoveryPending");
            assert_eq!(clip["status"], "RecoveryPending");
            assert_eq!(clip["error"], expected_error);
            assert!(clip.get("actual_output_path").is_none());
            assert!(clip.get("output_fingerprint").is_none());
            let diagnostics = fs::read_to_string(session.join("hlae_recording_diagnostics.log"))
                .unwrap();
            assert!(diagnostics.contains(expected_error));
            assert_eq!(fs::read(&source_frame).unwrap(), b"source frame fixture");
            assert_eq!(fs::read(&fallback).unwrap(), b"fallback fixture");
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn recovery_discovery_is_bounded_and_skips_disabled_sessions() {
        let root = recovery_test_root("discovery");
        for index in 0..5 {
            fs::create_dir_all(root.join(format!("tf2_demo_toolkit_batch_{index:02}")))
                .expect("create retained session");
        }
        fs::create_dir_all(root.join("unrelated-folder")).expect("create unrelated folder");
        disable_automatic_recovery(&root.join("tf2_demo_toolkit_batch_04"), "test quarantine");

        let active = discover_recording_sessions_in(&root, false, 32, 2);
        assert_eq!(active.sessions.len(), 2);
        assert_eq!(active.disabled_sessions, 1);
        assert_eq!(active.deferred_sessions, 2);

        let including_disabled = discover_recording_sessions_in(&root, true, 32, 32);
        assert_eq!(including_disabled.sessions.len(), 5);
        assert_eq!(including_disabled.disabled_sessions, 1);
        fs::remove_dir_all(root).expect("remove recovery test root");
    }

    #[test]
    fn malformed_manifest_is_retained_and_disabled_instead_of_retried_forever() {
        let root = recovery_test_root("malformed");
        let session = root.join("tf2_demo_toolkit_batch_bad");
        fs::create_dir_all(&session).expect("create malformed session");
        fs::write(session.join("recording_manifest.json"), b"{not valid json")
            .expect("write malformed manifest");

        let mut report = RecordingRecoveryReport::default();
        recover_one_recording_session(&session, &AppSettings::default(), &mut report);
        assert!(automatic_recovery_disabled(&session));
        assert_eq!(report.retained_sessions, 1);
        assert_eq!(report.disabled_sessions, 1);
        assert_eq!(report.errors.len(), 1);
        fs::remove_dir_all(root).expect("remove recovery test root");
    }

    #[test]
    fn oversized_manifest_is_rejected_before_it_is_read_into_memory() {
        let root = recovery_test_root("oversized");
        let manifest = root.join("recording_manifest.json");
        let file = File::create(&manifest).expect("create oversized manifest");
        file.set_len(MAX_RECOVERY_MANIFEST_BYTES + 1)
            .expect("size oversized manifest");
        let error = read_recovery_manifest(&manifest).expect_err("oversized manifest must fail");
        assert!(error.to_string().contains("too large"));
        fs::remove_dir_all(root).expect("remove recovery test root");
    }

    #[test]
    fn repeatedly_failing_session_stops_after_three_automatic_attempts() {
        let root = recovery_test_root("retry-limit");
        let session = root.join("tf2_demo_toolkit_batch_retry");
        fs::create_dir_all(&session).expect("create retry session");
        let mut report = RecordingRecoveryReport::default();
        for _ in 0..MAX_AUTOMATIC_RECOVERY_ATTEMPTS {
            assert!(begin_automatic_recovery_attempt(&session, &mut report));
        }
        assert!(!begin_automatic_recovery_attempt(&session, &mut report));
        assert!(automatic_recovery_disabled(&session));
        fs::remove_dir_all(root).expect("remove recovery test root");
    }

    #[test]
    fn recording_index_loader_has_an_entry_limit() {
        let root = recovery_test_root("index-limit");
        let path = root.join("recorded_clip_index.ndjson");
        let mut output = File::create(&path).expect("create index fixture");
        for index in 0..3 {
            let entry = RecordingEntry {
                recording_key: format!("key-{index}"),
                candidate_id: format!("candidate-{index}"),
                ..RecordingEntry::default()
            };
            writeln!(output, "{}", serde_json::to_string(&entry).unwrap()).unwrap();
        }
        drop(output);
        let loaded = RecordingIndex::load_from_path(&path, 1024 * 1024, 2);
        assert_eq!(loaded.entries.len(), 2);
        fs::remove_dir_all(root).expect("remove recovery test root");
    }

    #[test]
    fn manual_hotkeys_cycle_every_distinct_kill_tick() {
        let candidate = Candidate {
            point_of_kill_ticks: vec![900, 900, 925, 970],
            ..Candidate::default()
        };
        let cfg = manual_hotkey_cfg(
            &candidate,
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &AppSettings::default(),
        );
        assert!(cfg.contains(
            "playdemo demos/tf2_demo_toolkit_manual/session/candidate.dem"
        ));
        assert!(cfg.contains(
            "alias tf2frag_manual_seek_001_do \"alias tf2frag_manual_seek_001 tf2frag_manual_seek_noop; demo_gototick 500\""
        ));
        assert!(cfg.contains(
            "tf2frag_manual_seek_arm; echo TF2FRAG_MANUAL_SAFE_RESTART_FROM_ZERO TARGET 500"
        ));
        assert!(cfg.contains("demo_gototick 833 0 1"));
        assert!(cfg.contains("TF2FRAG_DIRECTOR_TICK 833"));
        assert!(cfg.contains("TF2FRAG_MANUAL_KILL 1/3 FRAG_TICK 900 CUE_TICK 833"));
        assert!(cfg.contains("TF2FRAG_MANUAL_KILL 2/3 FRAG_TICK 925 CUE_TICK 858"));
        assert!(cfg.contains("TF2FRAG_MANUAL_KILL 3/3 FRAG_TICK 970 CUE_TICK 903"));
        assert!(cfg.contains(
            "alias tf2frag_manual_kill_3 \"alias tf2frag_manual_next_kill tf2frag_manual_kill_1; alias tf2frag_manual_restore_campath tf2tk_restore_path_do; echo TF2FRAG_DIRECTOR_TICK 903; echo TF2FRAG_MANUAL_KILL 3/3 FRAG_TICK 970 CUE_TICK 903; demo_gototick 903 0 1\""
        ));
        assert!(cfg.contains(
            "alias tf2tk_restore_path_do \"alias tf2frag_manual_restore_campath tf2tk_restore_path_noop; mirv_input end; thirdperson; r_drawviewmodel 0; mirv_campath enabled 1; echo TF2FRAG_MANUAL_CAMPATH_RESTORED_AFTER_FRAG_SEEK; tf2frag_manual_sync_keyframes\""
        ));
        assert!(cfg.contains("bind \"1\" \"tf2frag_manual_help\""));
        assert!(cfg.contains(
            "bind \"[\" \"mirv_skip time 0.25; echo TF2FRAG_DIRECTOR_TICK_OFFSET 17\""
        ));
        assert!(cfg.contains("bind \"]\" \"tf2frag_manual_toggle_hud\""));
        assert!(!cfg.contains("RIGHTARROW"));
        assert!(!cfg.contains("UPARROW"));
        assert!(cfg.contains("cl_drawhud 0"));
        assert!(cfg.contains("cl_drawhud 1"));
        assert!(cfg.contains("bind \"6\""));
        assert!(cfg.contains("mirv_input camera; mirv_input fov 70"));
        assert!(cfg.contains(
            "mirv_input end; thirdperson; r_drawviewmodel 0; mirv_campath enabled 1"
        ));
        assert!(cfg.contains("bind \"9\" \"tf2frag_manual_start\""));
        assert!(cfg.contains("bind \"0\" \"tf2frag_manual_stop\""));
        assert!(cfg.contains("bind \"=\" \"tf2frag_manual_save\""));
        assert!(cfg.contains(
            "bind \"F8\" \"echo TF2FRAG_DIRECTOR_LOAD_CAMPATH_REQUESTED\""
        ));
        assert!(cfg.contains("bind \"/\" \"tf2frag_manual_toggle_draw\""));
        assert!(cfg.contains("mirv_campath draw enabled 1"));
        assert!(cfg.contains("mirv_campath draw enabled 0"));
        assert!(cfg.contains("mirv_campath draw keyIndex 12"));
        assert!(cfg.contains("alias tf2frag_manual_sync_keyframes"));
        assert!(cfg.contains("TF2FRAG_DIRECTOR_KEYFRAMES_BEGIN"));
        assert!(cfg.contains("TF2FRAG_DIRECTOR_KEYFRAMES_END"));
        assert!(cfg.contains(
            "bind \"7\" \"mirv_campath add; echo TF2FRAG_MANUAL_KEYFRAME_ADDED; echo TF2FRAG_DIRECTOR_KEYFRAMES_DIRTY; tf2frag_manual_sync_keyframes\""
        ));
        assert!(cfg.contains("bind \"-\" \"tf2frag_manual_sync_keyframes\""));
        assert!(cfg.contains(
            "bind \"2\" \"mirv_skip time -1; echo TF2FRAG_DIRECTOR_TICK_OFFSET -67\""
        ));
        assert!(cfg.contains(
            "mirv_input end; mirv_campath enabled 0; mirv_campath draw enabled 0; mirv_cmd enabled 0"
        ));
        assert!(cfg.contains(
            "echo TF2FRAG_MANUAL_SAFE_RESTART_FROM_ZERO TARGET 500; playdemo demos/tf2_demo_toolkit_manual/session/candidate.dem"
        ));
        assert!(!cfg.contains("bind \"F1\""));
        assert!(cfg.contains("mirv_cmd clear"));
        assert!(cfg.contains("mirv_cmd enabled 1"));
        assert!(cfg.contains(
            "mirv_cmd addCurves tick 1 2147483646 - interp=linear space=abs 1 1 2147483646 2147483646 -- \"echo TF2FRAG_DIRECTOR_TICK {0}\""
        ));
        assert!(cfg.contains("sv_allow_wait_command 1"));
        assert!(cfg.contains(
            "alias tf2frag_director_poll_action tf2frag_director_execute_00"
        ));
        assert!(cfg.contains(
            "alias tf2frag_director_poll_loop \"tf2frag_director_poll_action; wait 2; tf2frag_director_poll\""
        ));
        assert!(cfg.contains("TF2FRAG_DIRECTOR_POLL_READY"));
        assert!(cfg.contains("TF2FRAG_DIRECTOR_POLL_UNAVAILABLE"));
        assert!(cfg.contains("tf2frag_director_wait_probe"));
        assert!(cfg.trim_end().ends_with("tf2frag_manual_help"));
        assert!(cfg.contains(
            "alias tf2frag_director_execute_00 \"exec tf2_demo_toolkit_director_action_00\""
        ));
        assert!(cfg.contains(
            "alias tf2frag_director_execute_63 \"exec tf2_demo_toolkit_director_action_63\""
        ));
        assert!(cfg.contains("bind \"'\" \"tf2frag_director_execute\""));
        assert!(!cfg.contains("wait 10"));
    }

    #[test]
    fn manual_hlae_defaults_hud_off_on_launch_ready_and_safe_restart() {
        let cfg = manual_hotkey_cfg(
            &Candidate::default(),
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &AppSettings::default(),
        );
        let lines = cfg.lines().collect::<Vec<_>>();
        let initial_hud_off = lines
            .iter()
            .position(|line| *line == "tf2frag_manual_hud_off")
            .expect("manual session explicitly applies the HUD-off default");
        let ready_marker = lines
            .iter()
            .position(|line| *line == "echo TF2FRAG_MANUAL_READY")
            .expect("manual session publishes its ready marker");

        assert!(initial_hud_off < ready_marker);
        assert!(cfg.contains(
            "alias tf2frag_manual_hud_off \"cl_drawhud 0; alias tf2frag_manual_toggle_hud tf2frag_manual_hud_on"
        ));
        assert!(cfg.contains(
            "TF2FRAG_MANUAL_PAUSED_AT_START; thirdperson; r_drawviewmodel 0; tf2frag_manual_hud_off; mirv_cmd enabled 1"
        ));
        assert!(cfg.contains(
            "mirv_campath draw enabled 0; mirv_cmd enabled 0; tf2frag_manual_hud_off; alias tf2frag_director_poll"
        ));
        assert!(cfg.contains(
            "alias tf2frag_manual_hud_on \"cl_drawhud 1; alias tf2frag_manual_toggle_hud tf2frag_manual_hud_off"
        ));
    }

    #[test]
    fn manual_hotkeys_use_saved_custom_keys_and_never_bind_arrows() {
        let mut settings = AppSettings::default();
        settings.mirv_shortcuts.advance_time = "q".into();
        settings.mirv_shortcuts.toggle_hud = "F12".into();
        settings.mirv_shortcuts.safe_restart = "LEFTARROW".into();
        let cfg = manual_hotkey_cfg(
            &Candidate::default(),
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &settings,
        );
        assert!(cfg.contains(
            "bind \"q\" \"mirv_skip time 0.25; echo TF2FRAG_DIRECTOR_TICK_OFFSET 17\""
        ));
        assert!(cfg.contains("bind \"F12\" \"tf2frag_manual_toggle_hud\""));
        assert!(cfg.contains("bind \"3\" \"tf2frag_manual_clip_start\""));
        assert!(!cfg.contains("bind \"LEFTARROW\""));
        assert!(!cfg.contains("bind \"RIGHTARROW\""));
        assert!(!cfg.contains("bind \"UPARROW\""));
        assert!(!cfg.contains("bind \"DOWNARROW\""));
    }

    #[test]
    fn manual_cfg_does_not_initialize_source_rcon() {
        let cfg = manual_hotkey_cfg(
            &Candidate::default(),
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &AppSettings::default(),
        );
        assert!(!cfg.contains("net_start"));
        assert!(!cfg.contains("rcon_password"));
        assert!(!cfg.contains("hostport"));
    }

    #[test]
    fn manual_director_uses_tf2_supported_cfg_polling_queue() {
        let mut settings = AppSettings::default();
        settings.manual_hlae_launch_options = "-high -nojoy".into();
        let arguments = manual_hlae_game_arguments(
            &settings,
            2560,
            1440,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
        )
        .unwrap();
        assert!(arguments.contains("-insecure"));
        assert!(!arguments.contains("-usercon"));
        assert!(arguments.contains("-high -nojoy"));
        assert!(!arguments.contains("mirv_pgl"));
        assert!(!arguments.contains("director_bridge"));

        let cfg = manual_hotkey_cfg(
            &Candidate::default(),
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &settings,
        );
        assert!(cfg.contains("echo TF2FRAG_DIRECTOR_TICK {0}"));
        assert!(cfg.contains("alias tf2frag_director_execute tf2frag_director_poll_action"));
        assert!(cfg.contains("tf2frag_director_wait_probe"));
        assert!(cfg.contains("wait 2"));
        assert!(cfg.contains("echo TF2FRAG_DIRECTOR_MAILBOX_READY"));
        assert!(!cfg.contains("mirv_pgl"));
        assert!(!cfg.contains("rcon_password"));
        assert!(!cfg.contains("net_start"));
    }

    #[test]
    fn custom_manual_launch_options_cannot_override_session_safety_or_control() {
        for managed in [
            "-steam",
            "-insecure",
            "-secure",
            "-enablefakeip",
            "-game tf",
            "-afxGame tf",
            "-novid",
            "-window",
            "-noborder",
            "-fullscreen",
            "-console",
            "-no_texture_stream",
            "-w 1920",
            "-width=1920",
            "-h 1080",
            "-height=1080",
            "-dxlevel 98",
            "+connect 1.2.3.4",
            "+map itemtest",
            "+playdemo other",
            "+sv_lan 0",
            "+mirv_pgl start",
            "+exec autoexec",
            "+tf_delete_temp_files 1",
        ] {
            let mut settings = AppSettings::default();
            settings.manual_hlae_launch_options = managed.into();
            assert!(manual_hlae_game_arguments(
                &settings,
                1920,
                1080,
                "candidate.dem",
            )
            .is_err());
        }
    }

    #[test]
    fn manual_launch_options_accept_source_parameters_commands_and_values() {
        for valid in [
            "",
            "-high -nojoy",
            "-threads 8 -language english",
            "-foo=bar",
            "+mat_queue_mode 2",
            "+example_negative_value -1",
            "-custom_name \"value with spaces\"",
            "+custom_command \"-quoted value\"",
            "-usercon +ip 0.0.0.0 +hostport 27015 +rcon_password local +net_start",
        ] {
            assert!(
                validate_manual_launch_options(valid).is_ok(),
                "expected valid manual launch options: {valid}"
            );
        }
    }

    #[test]
    fn manual_launch_options_reject_malformed_source_syntax() {
        for invalid in [
            "high -nojoy",
            "--high",
            "-high; +quit",
            "-high \"unterminated",
            "-bad$name",
            "+",
            "-",
        ] {
            assert!(
                validate_manual_launch_options(invalid).is_err(),
                "expected invalid manual launch options: {invalid}"
            );
        }
    }

    #[test]
    fn zero_padding_keeps_the_single_kill_between_batch_start_and_stop() {
        let kill_tick = 20_499;
        let settings = AppSettings { lead_seconds: 0, outro_seconds: 0, ..AppSettings::default() };
        let candidate = Candidate {
            candidate_id: "zero-padding".into(),
            clip_start_tick: 20_409,
            clip_end_tick: 20_544,
            point_of_kill_ticks: vec![kill_tick],
            ..Candidate::default()
        };
        let (start, end) = clip_window(&candidate, &settings);
        let batch_start = start + 1;
        assert!(batch_start < kill_tick && kill_tick < end, "batch actions {batch_start}..{end}, kill {kill_tick}");
        let vdm = vdm_text(&[(1, candidate.clone())], "fixture", None, &settings).unwrap();
        assert!(vdm.contains(&format!("name \"Start clip\"\n        starttick \"{batch_start}\"")));
        assert!(vdm.contains(&format!("name \"Stop clip\"\n        starttick \"{end}\"")));
        let padded = AppSettings { lead_seconds: 1, outro_seconds: 1, ..AppSettings::default() };
        assert_eq!(clip_window(&candidate, &padded), (kill_tick - 67, kill_tick + 67));
    }

    #[test]
    fn manual_hlae_vdm_pauses_after_seeking_to_selected_start() {
        let vdm = manual_hlae_vdm_text(&Candidate::default(), 500);
        assert!(!vdm.contains("skiptotick"));
        assert!(vdm.contains("commands \"tf2frag_manual_seek_001\""));
        assert!(vdm.contains("starttick \"501\""));
        assert!(vdm.contains("commands \"tf2frag_manual_ready\""));
        assert!(vdm.contains("Restore MIRV campath after frag seek"));
        assert!(vdm.contains("commands \"tf2frag_manual_restore_campath\""));
        assert!(!vdm.contains("demo_pause"));
        assert!(!vdm.contains("mirv_cmd"));
        assert!(!vdm.contains("TF2FRAG_DIRECTOR_TICK"));
        assert_eq!(vdm.matches("TF2 MIRV Director live tick").count(), 0);
        assert!(!vdm.contains("exec tf2_demo_toolkit_manual"));

        let cfg = manual_hotkey_cfg(
            &Candidate::default(),
            500,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &AppSettings::default(),
        );
        assert!(cfg.contains(
            "alias tf2frag_manual_seek_001_do \"alias tf2frag_manual_seek_001 tf2frag_manual_seek_noop; demo_gototick 500\""
        ));
        assert!(cfg.contains(
            "alias tf2frag_manual_ready_do \"alias tf2frag_manual_ready tf2frag_manual_seek_noop; demo_pause; echo TF2FRAG_MANUAL_PAUSED_AT_START; thirdperson; r_drawviewmodel 0; tf2frag_manual_hud_off; mirv_cmd enabled 1; tf2frag_manual_sync_keyframes; tf2frag_director_wait_probe\""
        ));
        assert!(cfg.contains(
            "alias tf2frag_manual_seek_arm_001 \"alias tf2frag_manual_seek_001 tf2frag_manual_seek_001_do; tf2frag_manual_seek_arm_ready\""
        ));
        assert!(cfg.contains(
            "alias tf2frag_manual_seek_arm_ready \"alias tf2frag_manual_ready tf2frag_manual_ready_do\""
        ));
    }

    #[test]
    fn preview_long_pov_seek_is_capped_and_settles_between_commands() {
        let target = 322_876;
        for step in [15_000, 5_000, 1_000] {
            let schedule = preview_seek_schedule(target, Some(step));
            let mut previous = 0;
            for (at, destination) in &schedule {
                assert_eq!(*at, previous + PREVIEW_SEEK_SETTLE_TICKS);
                assert!(*destination > *at && *destination - *at <= step);
                assert!(*destination <= target);
                previous = *destination;
            }
            assert!(target - previous <= PREVIEW_SEEK_SETTLE_TICKS);
        }
        let schedule = preview_seek_schedule(target, Some(15_000));
        assert_eq!(schedule.len(), 22);
        assert_eq!(schedule.last().unwrap().1, target);
        let vdm = preview_vdm_text(&Candidate::default(), target, Some(15_000));
        assert!(vdm.contains("demo_timescale 1"));
        assert!(vdm.contains("demo_gototick 322876"));
        assert!(vdm.contains("starttick \"322877\""));
        assert!(!vdm.contains("SkipAhead"));
        assert!(!vdm.contains("demo_pause"));
        assert!(!vdm.contains("spec_player"));
    }

    #[test]
    fn preview_short_and_sequential_fallback_have_no_seek() {
        for tick in [0, 1, 67] {
            assert!(preview_seek_schedule(tick, Some(15_000)).is_empty());
        }
        let vdm = preview_vdm_text(&Candidate::default(), 322_876, None);
        assert!(!vdm.contains("demo_gototick"));
        assert!(vdm.contains("demo_timescale 1"));
        assert!(vdm.contains("TF2TK_PREVIEW_READY 322876"));
        assert_eq!(preview_seek_schedule(15_001, Some(15_000)), vec![(67, 15_000)]);
    }

    #[test]
    fn preview_retries_only_abnormal_pre_destination_exits_and_is_bounded() {
        assert!(preview_should_retry(0, true, true, false));
        assert!(preview_should_retry(1, true, true, false));
        assert!(preview_should_retry(2, true, true, false));
        assert!(!preview_should_retry(3, true, true, false));
        assert!(!preview_should_retry(0, false, true, false));
        assert!(!preview_should_retry(0, true, false, false));
        assert!(!preview_should_retry(0, true, true, true));
    }

    #[test]
    fn manual_hlae_seek_is_split_into_at_most_fifteen_thousand_tick_steps() {
        assert_eq!(
            manual_seek_targets(46_001),
            vec![15_000, 30_000, 45_000, 46_001]
        );
        assert_eq!(manual_seek_targets(15_000), vec![15_000]);
        assert!(manual_seek_targets(0).is_empty());

        let candidate = Candidate::default();
        let vdm = manual_hlae_vdm_text(&candidate, 46_001);
        let cfg = manual_hotkey_cfg(
            &candidate,
            46_001,
            "demos/tf2_demo_toolkit_manual/session/candidate.dem",
            &AppSettings::default(),
        );
        for (index, tick) in [15_000, 30_000, 45_000, 46_001].iter().enumerate() {
            assert!(vdm.contains(&format!(
                "commands \"tf2frag_manual_seek_{:03}\"",
                index + 1
            )));
            assert!(cfg.contains(&format!("demo_gototick {tick}")));
        }
        assert!(!vdm.contains("skiptotick"));
        assert!(vdm.contains("starttick \"46002\""));
    }

    #[test]
    fn manual_encoded_recording_sets_both_frame_rates_and_selected_preset() {
        let settings = AppSettings {
            capture_fps: 240,
            recording_format: "MP4 - Standard".into(),
            ..AppSettings::default()
        };
        let cfg = manual_recording_start_cfg(&settings, Path::new("C:/manual/capture"));
        assert!(cfg.contains("host_framerate 240"));
        assert!(cfg.contains("mirv_streams record fps 240"));
        assert!(cfg.contains("mirv_streams record screen settings tf2FragMp4"));
        assert!(cfg.contains("mirv_streams record name \"C:/manual/capture\""));
    }

    #[test]
    fn manual_outputs_use_videos_then_manual_hlae_then_category() {
        let candidate = Candidate {
            tags: vec!["confirmed_airshot".into()],
            primary_tag: "confirmed_airshot".into(),
            ..Candidate::default()
        };
        assert_eq!(
            manual_output_directory(Path::new("C:/outputs"), &candidate),
            PathBuf::from("C:/outputs")
                .join("Videos")
                .join("Manual HLAE")
                .join("Confirmed Airshot")
        );
    }

    #[test]
    fn hud_3d_confirmation_is_suppressed_before_model_setting() {
        let guard = "cl_hud_playerclass_playermodel_showed_confirm_dialog 1";
        for enabled in [false, true] {
            let settings = AppSettings { hud_player_model: enabled, ..AppSettings::default() };
            let profile = recording_profile_cfg(&settings);
            let model = format!("cl_hud_playerclass_use_playermodel {}", bool_num(enabled));
            assert!(profile.find(guard).unwrap() < profile.find(&model).unwrap());
            assert!(offline_cfg().contains(guard));
            assert!(clean_capture_screen_commands().contains(guard));
        }
    }

    #[test]
    fn item_cards_are_disabled_before_every_capture_format() {
        // Inspect release can force an item card despite the automatic-card
        // setting. Suppress both inspect actions and the separate 3D HUD prompt.
        let guards = [
            "cl_hud_playerclass_playermodel_showed_confirm_dialog 1",
            "cl_spec_carrieditems 0",
            "alias +inspect echo",
            "alias -inspect echo",
        ];
        for guard in guards {
            assert!(offline_cfg().contains(guard), "missing startup guard: {guard}");
        }
        let clip = PreparedClip {
            working_path: Some(PathBuf::from("C:/working/clip")),
            ..prepared_clip_from_manifest(&StoredRecordingClip::default())
        };
        for format in ["MP4 - Standard", "TGA - Image Sequence", "JPG - Image Sequence"] {
            let settings = AppSettings {
                recording_format: format.into(),
                ..AppSettings::default()
            };
            let capture = if format.starts_with("MP4") {
                "mirv_streams record start"
            } else {
                "startmovie"
            };
            for cfg in [
                recording_start_cfg(&clip, &settings),
                manual_recording_start_cfg(&settings, Path::new("C:/manual/capture")),
            ] {
                let start = cfg.find(capture).expect("capture command");
                for guard in guards {
                    assert!(cfg.find(guard).expect("item card guard") < start);
                }
                assert!(!cfg.contains("cl_drawhud 0"));
                assert!(!cfg.contains("unbind"));
            }
        }
    }

    fn recording_profile_suppresses_recorded_vote_and_server_message_panels() {
        let root = recovery_test_root("message-suppression");
        install_recording_message_suppression(&root).expect("install vote HUD suppression");
        let vote_hud = root
            .join(PROFILE_FOLDER)
            .join("resource/ui/votehud.res");
        let text = fs::read_to_string(&vote_hud).expect("read vote HUD suppression");
        assert!(text.contains("\"VoteActive\""));
        assert!(text.contains("\"VoteSetupDialog\""));
        assert!(text.matches("\"visible\" \"0\"").count() >= 2);
        assert!(text.matches("\"wide\" \"0\"").count() >= 2);
        assert!(offline_cfg().contains("sv_allow_votes 0"));
        assert!(offline_cfg().contains("cl_showtextmsg 0"));
        assert!(clean_capture_screen_commands().contains("cl_showpluginmessages 0"));
        fs::remove_dir_all(root).expect("remove message suppression test root");
    }

    #[test]
    fn approved_batch_settings_keep_portable_identity_and_discovery() {
        assert_eq!(batch_option_prefix("-high -threads 4").unwrap(), "-high -threads 4 ");
        assert_eq!(batch_option_prefix("").unwrap(), "");
        assert!(batch_option_prefix("+playdemo test").is_err());
        let root = recovery_test_root("batch-settings");
        let mut candidate = reliability_candidate(&root, "sample.dem", b"demo content");
        candidate.kills = vec![json!({"victim_user_id":7}), json!({"victim_user_id":7})];
        let key = recording_key(&candidate).unwrap();
        for format in ["MP4 - Standard", "AVI - Raw", "MOV - DNxHR", "TGA Image Sequence", "JPG Image Sequence"] {
            let folder = root.join(format);
            let mut settings = AppSettings {
                recording_output_directory: folder.clone(),
                recording_format: format.to_owned(),
                batch_group_victims: true,
                batch_short_names: true,
                ..Default::default()
            };
            let prepare = |s: &AppSettings| prepare_recording_clips(
                std::slice::from_ref(&candidate), "test", &root, s, false,
            ).unwrap().remove(0);
            let first = prepare(&settings);
            assert_eq!(first.recording_key, key);
            assert!(first.recording_identifier.contains("_t120__k"));
            assert!(first.final_output_path.parent().unwrap().ends_with("1 victim"));
            let output = &first.final_output_path;
            let artifact = if format.contains("Image") {
                output.join("Frames/frame0001.jpg")
            } else { output.clone() };
            fs::create_dir_all(artifact.parent().unwrap()).unwrap();
            fs::write(&artifact, b"sample").unwrap();
            assert_eq!(final_recording_outputs(&folder), [output.clone()]);
            assert!(prepare(&settings).recording_identifier.ends_with("_2"));
            settings.batch_group_victims = false;
            settings.batch_short_names = false;
            let old = prepare(&settings);
            assert_eq!(old.recording_key, key);
            assert!(old.recording_identifier.starts_with("sample__"));
            if format.contains("Image") {
                assert!(old.final_output_path.parent().unwrap().ends_with("Image Sequences"));
            }
        }
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn output_identifier_does_not_reuse_batch_names() {
        let root = std::env::temp_dir().join(format!(
            "tf2frag-recording-identifier-test-{}",
            std::process::id()
        ));
        let base = "demo__candidate__t900-1200__k1234567890abcdef";
        let mut reserved = HashSet::new();

        let first = unique_recording_identifier(&root, "Confirmed Airshot", base, true, "mp4", &reserved).unwrap();
        assert_eq!(first, base);
        assert!(!first.contains("__cam"));

        reserved.insert(first);
        let second = unique_recording_identifier(&root, "Confirmed Airshot", base, true, "mp4", &reserved).unwrap();
        assert_eq!(second, format!("{base}_2"));
    }

    #[test]
    fn overlapping_windows_are_split_without_changing_ticks() {
        let windows = vec![(40_201, 40_934), (40_535, 41_268), (42_000, 42_200)];
        let passes = partition_recording_windows(&windows);

        assert_eq!(passes, vec![vec![0, 2], vec![1]]);
        for pass in passes {
            let mut previous_finalize: Option<i64> = None;
            for index in pass {
                let (start, end) = windows[index];
                if let Some(previous) = previous_finalize {
                    assert!(start > previous + VDM_ACTION_GAP_TICKS);
                }
                previous_finalize = Some(end + RECORDING_FLUSH_TICKS);
            }
        }
        assert_eq!(windows[1], (40_535, 41_268));
    }

    #[test]
    fn compatible_windows_stay_in_one_playback_pass() {
        let windows = vec![(1_000, 1_100), (1_300, 1_400), (1_600, 1_700)];
        assert_eq!(partition_recording_windows(&windows), vec![vec![0, 1, 2]]);
    }

    #[test]
    fn recording_estimate_includes_output_working_space_and_headroom() {
        let mut candidate = Candidate::default();
        candidate.point_of_kill_ticks = vec![1_000, 1_067];
        let mut settings = AppSettings::default();
        settings.recording_output_directory = std::env::temp_dir();
        settings.recording_format = "MP4 - Standard".into();
        settings.resolution = "1920x1080".into();
        settings.capture_fps = 120;

        let estimate =
            estimate_recording_space(&[candidate], &settings).expect("recording estimate");
        assert_eq!(estimate.clip_count, 1);
        assert!(estimate.frame_count > 0);
        assert!(estimate.final_output_bytes > 0);
        assert!(estimate.peak_working_bytes > estimate.final_output_bytes);
        assert!(estimate.required_free_bytes > estimate.peak_working_bytes);
    }

    #[test]
    fn completed_session_cleanup_accepts_only_direct_managed_children() {
        let root = PathBuf::from("app-data").join("Recording Sessions");
        assert!(is_managed_recording_session(
            &root,
            &root.join("tf2_demo_toolkit_batch_20260825_120000_000")
        ));
        assert!(!is_managed_recording_session(
            &root,
            &root.join("unrelated")
        ));
        assert!(!is_managed_recording_session(
            &root,
            &root
                .join("nested")
                .join("tf2_demo_toolkit_batch_20260825_120000_000")
        ));
    }

    #[test]
    fn retained_manifest_preserves_candidate_identity_for_reindexing() {
        let stored = StoredRecordingClip {
            order: 3,
            source_demo: "C:/demos/match.dem".into(),
            candidate_id: "candidate-7".into(),
            recording_key: "portable-recording-key".into(),
            demo_content_signature: "demo-signature".into(),
            start_tick: 9_900,
            end_tick: 10_400,
            candidate_clip_start_tick: Some(10_000),
            candidate_clip_end_tick: Some(10_300),
            attacker_user_id: 17,
            recording_identifier: "clip-identifier".into(),
            expected_output_path: PathBuf::from("C:/outputs/clip.mp4"),
            native_capture_base: "capture-base".into(),
            replace_existing: true,
            ..StoredRecordingClip::default()
        };

        let clip = prepared_clip_from_manifest(&stored);
        assert_eq!(clip.recording_key, "portable-recording-key");
        assert_eq!(clip.demo_signature, "demo-signature");
        assert_eq!(clip.candidate.clip_start_tick, 10_000);
        assert_eq!(clip.candidate.clip_end_tick, 10_300);
        assert_eq!(clip.start_tick, 9_900);
        assert_eq!(clip.end_tick, 10_400);
        assert_eq!(clip.final_output_path, PathBuf::from("C:/outputs/clip.mp4"));
        assert!(clip.replace_existing);
    }

    #[test]
    fn standard_mp4_defaults_to_resolve_compatible_encoding() {
        let settings = AppSettings::default();
        assert_eq!(settings.recording_format, "MP4 - Standard");
        let encoding = effective_mp4_encoding(&settings)
            .expect("valid encoding")
            .expect("MP4 encoding");
        assert_eq!(encoding.pixel_format, "yuv420p");
        assert_eq!(encoding.ffmpeg_profile, "high");
        assert_eq!(encoding.crf, Some(18));
        assert_eq!(encoding.encoder_preset.as_deref(), Some("medium"));
        assert_eq!(encoding.audio_bitrate_kbps, 192);
        assert!(encoding.custom_hlae_preset);
    }

    #[test]
    fn resolve_hlae_command_has_one_compatible_output_format_and_profile() {
        let encoding = effective_mp4_encoding(&AppSettings::default())
            .expect("valid encoding")
            .expect("MP4 encoding");
        let command = hlae_custom_mp4_preset_command(&encoding).expect("custom HLAE command");
        assert!(command.contains("-c:v libx264"));
        assert!(command.contains("-pix_fmt yuv420p"));
        assert!(command.contains("-profile:v high"));
        assert!(command.contains("-crf 18"));
        assert_eq!(command.matches("-pix_fmt").count(), 1);
        assert_eq!(command.matches("-profile:v").count(), 1);
        assert!(command.contains("{FRAMERATE}"));
    }

    #[test]
    fn custom_pixel_format_selects_matching_h264_profile() {
        let mut settings = AppSettings::default();
        settings.mp4_compatibility = "Custom".into();
        settings.mp4_pixel_format = "yuv422p".into();
        settings.normalize_encoding_options();
        let encoding = effective_mp4_encoding(&settings)
            .expect("valid encoding")
            .expect("MP4 encoding");
        assert_eq!(encoding.h264_profile, "High 4:2:2");
        assert_eq!(encoding.ffmpeg_profile, "high422");

        settings.mp4_pixel_format = "yuv444p".into();
        settings.normalize_encoding_options();
        let encoding = effective_mp4_encoding(&settings)
            .expect("valid encoding")
            .expect("MP4 encoding");
        assert_eq!(encoding.h264_profile, "High 4:4:4 Predictive");
        assert_eq!(encoding.ffmpeg_profile, "high444");
    }

    #[test]
    fn advanced_encoding_does_not_override_requested_recording_fps() {
        let mut settings = AppSettings::default();
        settings.capture_fps = 240;
        let clip = PreparedClip {
            working_path: Some(PathBuf::from("C:/working/clip")),
            ..prepared_clip_from_manifest(&StoredRecordingClip::default())
        };
        let command = recording_start_cfg(&clip, &settings);
        assert!(command.contains("host_framerate 240"));
        assert!(command.contains("mirv_streams record fps 240"));
        assert!(command.contains("screen settings tf2FragMp4"));
    }

    #[test]
    fn maximum_color_quality_keeps_original_hlae_preset() {
        let mut settings = AppSettings::default();
        settings.mp4_compatibility = "Maximum Color Quality".into();
        let clip = PreparedClip {
            working_path: Some(PathBuf::from("C:/working/clip")),
            ..prepared_clip_from_manifest(&StoredRecordingClip::default())
        };
        let command = recording_start_cfg(&clip, &settings);
        assert!(command.contains("screen settings afxFfmpeg"));
        assert!(!command.contains("screen settings tf2FragMp4"));
    }

    #[test]
    fn lossless_and_non_mp4_formats_ignore_lossy_advanced_options() {
        for format in [
            "MP4 - Lossless",
            "MOV - DNxHR",
            "AVI - Raw",
            "TGA Image Sequence",
            "JPG Image Sequence",
        ] {
            let mut settings = AppSettings::default();
            settings.recording_format = format.into();
            assert!(effective_mp4_encoding(&settings)
                .expect("valid non-standard format")
                .is_none());
        }
    }

    #[test]
    fn avi_original_preset_remains_the_default_and_advanced_codecs_are_wired() {
        let mut settings = AppSettings::default();
        settings.recording_format = "AVI - Raw".into();
        let original = effective_avi_encoding(&settings)
            .expect("valid AVI settings")
            .expect("AVI encoding");
        assert!(!original.custom_hlae_preset);
        assert!(hlae_custom_avi_preset_command(&original).is_none());

        settings.avi_video_codec = "FFV1 Lossless".into();
        settings.normalize_encoding_options();
        let ffv1 = effective_avi_encoding(&settings)
            .expect("valid FFV1 settings")
            .expect("AVI encoding");
        let command = hlae_custom_avi_preset_command(&ffv1).expect("custom FFV1 command");
        assert!(command.contains("-c:v ffv1"));
        assert!(command.contains("-level 3"));
        assert!(command.contains("-pix_fmt bgr0"));
        assert!(command.contains("video.avi"));

        settings.avi_video_codec = "HuffYUV Lossless".into();
        settings.avi_pixel_format = "rgb24".into();
        settings.normalize_encoding_options();
        let huffyuv = effective_avi_encoding(&settings)
            .expect("valid HuffYUV settings")
            .expect("AVI encoding");
        let command = hlae_custom_avi_preset_command(&huffyuv).expect("custom HuffYUV command");
        assert!(command.contains("-c:v huffyuv"));
        assert!(command.contains("-pix_fmt rgb24"));
    }

    #[test]
    fn dnxhr_profiles_force_ffmpeg_supported_pixel_formats() {
        for (profile, ffmpeg_profile, pixel_format, bit_depth) in [
            ("LB", "dnxhr_lb", "yuv422p", 8),
            ("SQ", "dnxhr_sq", "yuv422p", 8),
            ("HQ", "dnxhr_hq", "yuv422p", 8),
            ("HQX", "dnxhr_hqx", "yuv422p10le", 10),
            ("444", "dnxhr_444", "gbrp10le", 10),
        ] {
            let mut settings = AppSettings::default();
            settings.recording_format = "MOV - DNxHR".into();
            settings.dnxhr_profile = profile.into();
            let encoding = effective_dnxhr_encoding(&settings)
                .expect("valid DNxHR settings")
                .expect("DNxHR encoding");
            assert_eq!(encoding.ffmpeg_profile, ffmpeg_profile);
            assert_eq!(encoding.pixel_format, pixel_format);
            assert_eq!(encoding.bit_depth, bit_depth);
            let command = hlae_custom_dnxhr_preset_command(&encoding);
            let expected_profile = format!("-profile:v {ffmpeg_profile}");
            let expected_pixel_format = format!("-pix_fmt {pixel_format}");
            assert!(command.contains("-c:v dnxhd"));
            assert!(command.contains(expected_profile.as_str()));
            assert!(command.contains(expected_pixel_format.as_str()));
            assert!(command.contains("video.mov"));
        }
    }

    #[test]
    fn dnxhr_and_avi_keep_requested_recording_fps_and_select_their_presets() {
        let clip = PreparedClip {
            working_path: Some(PathBuf::from("C:/working/clip")),
            ..prepared_clip_from_manifest(&StoredRecordingClip::default())
        };
        let mut settings = AppSettings::default();
        settings.capture_fps = 480;
        settings.recording_format = "MOV - DNxHR".into();
        let command = recording_start_cfg(&clip, &settings);
        assert!(command.contains("host_framerate 480"));
        assert!(command.contains("mirv_streams record fps 480"));
        assert!(command.contains("screen settings tf2FragDnxhr"));
        assert_eq!(encoded_extension(&settings), "mov");

        settings.recording_format = "AVI - Raw".into();
        settings.avi_video_codec = "FFV1 Lossless".into();
        settings.normalize_encoding_options();
        let command = recording_start_cfg(&clip, &settings);
        assert!(command.contains("screen settings tf2FragAvi"));
        assert_eq!(encoded_extension(&settings), "avi");
    }
}
