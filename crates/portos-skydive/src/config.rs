//! The instance's settings (`plugin/config.schema.json`).

use std::ops::RangeInclusive;
use std::path::PathBuf;
use std::time::Duration;

use portos_computer_use::DisplaySelection;
use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_input::chord::{DEFAULT_SHORTCUT, shortcut};
use portos_skydive_input::deadzone::DEFAULT_DEADZONE_PX;
use portos_skydive_input::executor::{Config as ExecutorConfig, DEFAULT_STEP};
use portos_skydive_media::pace::{self, Pacing};
use portos_skydive_media::setup::{CaptureMethod, GPU_PRIORITY, GPU_PRIORITY_RANGE, QUALITY_VS_SPEED, QUALITY_VS_SPEED_RANGE};
use portos_skydive_media::{CONTEXT_BITRATE, INSPECT_BITRATE};
use serde_json::{Value, json};

/// Which display the call sees and may act on: `"off"`, `"primary"` or `"monitor:<name>"`, read by
/// the computer-use engine's parser (one syntax with its `display_grant`). An absent setting is
/// `"off"`: no grant until the person gives one (OOBE step 5 or Settings, with the tick, or a CLI
/// user who sets it on purpose), so every call is refused with `DISPLAY_GRANT_REQUIRED`.
pub type DisplayChoice = DisplaySelection;

/// The skydive instance's settings.
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent on/off settings, each its own key
pub struct SkydiveConfig {
    pub display: DisplayChoice,
    /// The Codex sign-in file; the default location when `None`.
    pub auth_file: Option<PathBuf>,
    /// For tests only: the server to call instead of the real one. Refused
    /// unless it is on this computer (loopback).
    pub endpoint: Option<String>,
    /// Write a redacted trace of the call.
    pub trace: bool,
    /// The shortcut the avatar may reserve for Talk and End call.
    pub hotkey: Option<String>,
    /// Save a local recording of the call, including text.
    pub record: bool,
    /// Publish the call's performance numbers (`perf`) about once a second, for the droid's
    /// performance panel (Settings, Ease of use: Show performance stats). Off by default.
    pub performance_stats: bool,
    /// Age and count limits for unreferenced completed tasks.
    pub task_retention_days: u32,
    pub done_tasks_max: u32,
    /// The microphone a call uses, by its Windows name (OOBE step 4, Settings); `None`: the
    /// default communications microphone, followed as Windows switches it.
    pub microphone: Option<String>,
    /// Anonymous usage statistics are allowed (OOBE step 6, Settings; on unless turned off): W21
    /// sends them when this is on, no opt-out is set and the build has a sender (plan §9.4).
    pub analytics: bool,
    /// For tests only: where usage statistics go instead of Google (the fake in `portos-testkit`).
    /// Refused unless it is on this computer (loopback); used only by a build with a sender.
    pub analytics_endpoint: Option<String>,
    /// How long desktop commands wait after real pointer input ends.
    pub pointer_quiet_period_ms: u32,
    /// The same after real keyboard input.
    pub keyboard_quiet_period_ms: u32,
    /// The same after a real click.
    pub click_quiet_period_ms: u32,
    /// How far, in logical pixels, the pointer must move from where it rested before the movement
    /// counts as the user's input; 0: any movement does.
    pub pointer_deadzone_px: u32,
    /// How long a secure desktop (a UAC prompt, the sign-in screen) may hold the call.
    pub secure_desktop_wait_ms: u32,
    /// The context video's bitrate, kilobits a second.
    pub context_bitrate_kbps: u32,
    /// The inspect stills' bitrate, kilobits a second.
    pub inspect_bitrate_kbps: u32,
    /// Context frames a second while the screen is still (the steady rate).
    pub video_base_fps: u32,
    /// The most context frames a second: a change goes out once 1/this has passed since the last
    /// frame. The stream's level is chosen for this rate.
    pub video_max_fps: u32,
    /// The refresh, counted from the next one after an injected click or key press, whose
    /// composite a steady frame may wait for; 0 turns prediction off.
    pub video_predict_refreshes: u32,
    /// The H.264 encoders' quality against speed, 0 (fastest) to 100 (best quality):
    /// `CODECAPI_AVEncCommonQualityVsSpeed`.
    pub encoder_quality_vs_speed: u32,
    /// The GPU scheduling priority of the call's capture, scaling and encoding device, 0 (Windows's
    /// default) to 7 (`IDXGIDevice::SetGPUThreadPriority`).
    pub video_gpu_priority: u32,
    /// How the call captures the display: `"duplication"` (DXGI Desktop Duplication, the default) or
    /// `"graphics_capture"` (Windows Graphics Capture, also the fallback when Desktop Duplication
    /// cannot start).
    pub video_capture: CaptureMethod,
    /// For this long after any injected input step, a steady frame is held so the input's change
    /// finds the slot free; 0 turns it off.
    pub video_hold_steady_ms: u32,
    /// While a click or key press waits for its result, a change composed too early to show it
    /// (the pointer drawn by the move just before a click) is held, at most `video_hold_steady_ms`,
    /// so the result finds the slot free.
    pub video_hold_early_changes: bool,
    /// The first picture composed after an input step goes out without waiting for its change
    /// reading if it arrives within this long of the input; 0 turns it off.
    pub video_after_action_ms: u32,
    /// The pause between the steps of a drag or a long scroll.
    pub input_step_ms: u32,
    /// Log actions above this duration, or disable with 0.
    pub slow_action_threshold_ms: u32,
    /// Not a setting: the instance's data directory (`<data>`, where `skydive-held.json` lives),
    /// from the instance start.
    pub data_dir: Option<PathBuf>,
    /// Not a setting: the droid's own top-level windows (`start-call {own_windows}`), off limits
    /// to the call.
    pub own_windows: Vec<u64>,
    /// Not a setting: the droid's processes (`start-call {own_processes}`), every window of which
    /// is off limits.
    pub own_processes: Vec<u32>,
}

impl Default for SkydiveConfig {
    fn default() -> Self {
        Self {
            display: DisplayChoice::Off,
            auth_file: None,
            endpoint: None,
            trace: false,
            hotkey: None,
            record: false,
            performance_stats: false,
            task_retention_days: DEFAULT_TASK_RETENTION_DAYS,
            done_tasks_max: DEFAULT_DONE_TASKS_MAX,
            microphone: None,
            analytics: true,
            analytics_endpoint: None,
            pointer_quiet_period_ms: 0,
            keyboard_quiet_period_ms: 0,
            click_quiet_period_ms: 0,
            pointer_deadzone_px: DEFAULT_DEADZONE_PX,
            secure_desktop_wait_ms: SECURE_WAIT_MS,
            context_bitrate_kbps: CONTEXT_BITRATE / BITS_PER_KBIT,
            inspect_bitrate_kbps: INSPECT_BITRATE / BITS_PER_KBIT,
            video_base_fps: pace::DEFAULT_BASE_FPS,
            video_max_fps: pace::DEFAULT_MAX_FPS,
            video_predict_refreshes: pace::DEFAULT_PREDICT_REFRESHES,
            encoder_quality_vs_speed: QUALITY_VS_SPEED,
            video_gpu_priority: GPU_PRIORITY,
            video_capture: CaptureMethod::Duplication,
            video_hold_steady_ms: pace::DEFAULT_HOLD_STEADY_MS,
            video_hold_early_changes: pace::DEFAULT_HOLD_EARLY_CHANGES,
            video_after_action_ms: pace::DEFAULT_AFTER_ACTION_MS,
            input_step_ms: STEP_MS,
            slow_action_threshold_ms: portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
            data_dir: None,
            own_windows: Vec::new(),
            own_processes: Vec::new(),
        }
    }
}

/// The longest `microphone` name (the schema's `maxLength`).
pub const MAX_MICROPHONE_CHARS: usize = 256;

/// The longest quiet period a setting may ask for.
pub const MAX_QUIET_PERIOD_MS: u64 = 10_000;

/// `secure_desktop_wait_ms` by default: the edge's 30 s (CX C5).
#[allow(clippy::cast_possible_truncation)]
const SECURE_WAIT_MS: u32 = portos_skydive_session::edge::desktop::SECURE_WAIT.as_millis() as u32;
/// From a second to ten minutes.
const SECURE_WAIT_RANGE: RangeInclusive<u32> = 1_000..=600_000;
const BITS_PER_KBIT: u32 = 1_000;
/// From 100 kbit/s to 100 Mbit/s.
const BITRATE_RANGE: RangeInclusive<u32> = 100..=100_000;
/// `input_step_ms` by default: the executor's 8 ms.
#[allow(clippy::cast_possible_truncation)]
const STEP_MS: u32 = DEFAULT_STEP.as_millis() as u32;
/// Up to 100 ms: a drag's most steps (240) then take 24 s.
const STEP_RANGE: RangeInclusive<u32> = 1..=100;
// Unreferenced done tasks, as specified by the Wifedive retention settings in config.md.
const TASK_RETENTION_RANGE: RangeInclusive<u32> = 1..=365;
const DONE_TASKS_RANGE: RangeInclusive<u32> = 0..=1_000;
const DEFAULT_TASK_RETENTION_DAYS: u32 = 7;
const DEFAULT_DONE_TASKS_MAX: u32 = 50;
/// Up to 100 logical pixels; 0 turns the dead zone off.
const DEADZONE_RANGE: RangeInclusive<u32> = 0..=100;
/// Zero disables slow warnings. The upper bound matches the ten-minute duration setting limit.
const SLOW_THRESHOLD_RANGE: RangeInclusive<u32> = 0..=600_000;

fn invalid(reason: &str, message: String) -> RpcError {
    RpcError::new(error_codes::INVALID_CONFIG, message).with_data("type", json!("INVALID_CONFIG")).with_data("reason", json!(reason))
}

fn string(config: &Value, key: &str) -> Result<Option<String>, RpcError> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(s)) => Ok(Some(s.clone())),
        Some(_) => Err(invalid("SETTING_TYPE", format!("{key} must be a string"))),
    }
}

/// `true` or `false`, `default` when absent.
fn flag(config: &Value, key: &str, default: bool) -> Result<bool, RpcError> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(Value::Bool(b)) => Ok(*b),
        Some(_) => Err(invalid("SETTING_TYPE", format!("{key} must be true or false"))),
    }
}

pub(crate) fn hotkey(value: &Value) -> Result<Option<String>, RpcError> {
    let text = match value {
        Value::Null | Value::Bool(false) => return Ok(None),
        Value::Bool(true) => DEFAULT_SHORTCUT,
        Value::String(text) => text.trim(),
        _ => return Err(invalid("SETTING_TYPE", "hotkey must be a key chord or off".to_owned())),
    };
    if text.is_empty() || text.eq_ignore_ascii_case("off") {
        return Ok(None);
    }
    shortcut(text).map_err(|message| invalid("HOTKEY_INVALID", message))?;
    Ok(Some(text.to_ascii_lowercase()))
}

fn quiet_period(config: &Value, key: &str) -> Result<u32, RpcError> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(0),
        Some(v) => match v.as_u64() {
            Some(ms) if ms <= MAX_QUIET_PERIOD_MS => Ok(u32::try_from(ms).unwrap_or(0)),
            Some(_) => Err(invalid("QUIET_PERIOD_RANGE", format!("{key} must be from 0 to {MAX_QUIET_PERIOD_MS} milliseconds"))),
            None => Err(invalid("SETTING_TYPE", format!("{key} must be a whole number of milliseconds"))),
        },
    }
}

/// A whole number in `range` (of `unit`), `default` when absent.
fn ranged(config: &Value, key: &str, default: u32, range: RangeInclusive<u32>, unit: &str) -> Result<u32, RpcError> {
    match config.get(key) {
        None | Some(Value::Null) => Ok(default),
        Some(v) => match v.as_u64().map(u32::try_from) {
            Some(Ok(n)) if range.contains(&n) => Ok(n),
            Some(_) => Err(invalid("SETTING_RANGE", format!("{key} must be from {} to {} {unit}", range.start(), range.end()))),
            None => Err(invalid("SETTING_TYPE", format!("{key} must be a whole number of {unit}"))),
        },
    }
}

/// `video_capture`: one of [`CaptureMethod::ALL`]'s labels, Desktop Duplication when absent.
fn capture_method(config: &Value) -> Result<CaptureMethod, RpcError> {
    let Some(value) = string(config, "video_capture")? else { return Ok(CaptureMethod::default()) };
    CaptureMethod::parse(&value)
        .ok_or_else(|| invalid("SETTING_RANGE", "video_capture must be \"duplication\" or \"graphics_capture\"".to_owned()))
}

/// Whether `endpoint` (`http(s)://host[:port][/path]`) names this computer.
#[must_use]
pub fn is_loopback(endpoint: &str) -> bool {
    let Some((scheme, rest)) = endpoint.split_once("://") else { return false };
    if !matches!(scheme, "http" | "https" | "ws" | "wss") {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    // `user@host` would send the request somewhere else than it reads.
    if authority.contains('@') {
        return false;
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split(']').next().unwrap_or_default(),
        None => authority.split(':').next().unwrap_or_default(),
    };
    if host.eq_ignore_ascii_case("localhost") {
        return true;
    }
    host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback())
}

/// The frame pacing keys (`video_*`), read and checked together.
struct VideoKeys {
    base_fps: u32,
    max_fps: u32,
    predict_refreshes: u32,
    hold_steady_ms: u32,
    hold_early_changes: bool,
    after_action_ms: u32,
}

impl VideoKeys {
    fn read(config: &Value) -> Result<Self, RpcError> {
        let base_fps = ranged(config, "video_base_fps", pace::DEFAULT_BASE_FPS, pace::FPS_RANGE, "frames a second")?;
        let max_fps = ranged(config, "video_max_fps", pace::DEFAULT_MAX_FPS, pace::FPS_RANGE, "frames a second")?;
        if base_fps > max_fps {
            return Err(invalid("VIDEO_FPS_ORDER", "video_base_fps must not be higher than video_max_fps".into()));
        }
        Ok(Self {
            base_fps,
            max_fps,
            predict_refreshes: ranged(
                config,
                "video_predict_refreshes",
                pace::DEFAULT_PREDICT_REFRESHES,
                pace::PREDICT_RANGE,
                "refreshes",
            )?,
            hold_steady_ms: ranged(config, "video_hold_steady_ms", pace::DEFAULT_HOLD_STEADY_MS, pace::HOLD_STEADY_RANGE, "milliseconds")?,
            hold_early_changes: flag(config, "video_hold_early_changes", pace::DEFAULT_HOLD_EARLY_CHANGES)?,
            after_action_ms: ranged(
                config,
                "video_after_action_ms",
                pace::DEFAULT_AFTER_ACTION_MS,
                pace::AFTER_ACTION_RANGE,
                "milliseconds",
            )?,
        })
    }
}

impl SkydiveConfig {
    /// Reads the settings; a wrong one is `INVALID_CONFIG`.
    pub fn from_value(config: &Value) -> Result<Self, RpcError> {
        let display = string(config, "display")?.map_or(Ok(DisplayChoice::Off), |t| DisplaySelection::parse(&t))?;
        let endpoint = string(config, "endpoint")?;
        if let Some(e) = &endpoint
            && !is_loopback(e)
        {
            return Err(invalid("ENDPOINT_NOT_LOOPBACK", "endpoint is for tests and must be on this computer (loopback)".into()));
        }
        let analytics_endpoint = string(config, "analytics_endpoint")?;
        if analytics_endpoint.as_deref().is_some_and(|e| !is_loopback(e)) {
            return Err(invalid("ENDPOINT_NOT_LOOPBACK", "analytics_endpoint is for tests and must be on this computer (loopback)".into()));
        }
        let microphone = string(config, "microphone")?.filter(|m| !m.is_empty());
        if microphone.as_ref().is_some_and(|m| m.chars().count() > MAX_MICROPHONE_CHARS) {
            return Err(invalid("SETTING_RANGE", format!("microphone must be at most {MAX_MICROPHONE_CHARS} characters")));
        }
        let video = VideoKeys::read(config)?;
        Ok(Self {
            video_base_fps: video.base_fps,
            video_max_fps: video.max_fps,
            video_predict_refreshes: video.predict_refreshes,
            video_hold_steady_ms: video.hold_steady_ms,
            video_hold_early_changes: video.hold_early_changes,
            video_after_action_ms: video.after_action_ms,
            encoder_quality_vs_speed: ranged(config, "encoder_quality_vs_speed", QUALITY_VS_SPEED, QUALITY_VS_SPEED_RANGE, "levels")?,
            video_gpu_priority: ranged(config, "video_gpu_priority", GPU_PRIORITY, GPU_PRIORITY_RANGE, "levels")?,
            video_capture: capture_method(config)?,
            display,
            auth_file: string(config, "auth_file")?.map(PathBuf::from),
            endpoint,
            hotkey: hotkey(&config["hotkey"])?,
            trace: flag(config, "trace", false)?,
            record: flag(config, "record", false)?,
            performance_stats: flag(config, "performance_stats", false)?,
            task_retention_days: ranged(config, "task_retention_days", DEFAULT_TASK_RETENTION_DAYS, TASK_RETENTION_RANGE, "days")?,
            done_tasks_max: ranged(config, "done_tasks_max", DEFAULT_DONE_TASKS_MAX, DONE_TASKS_RANGE, "tasks")?,
            microphone,
            analytics: flag(config, "analytics", true)?,
            analytics_endpoint,
            pointer_quiet_period_ms: quiet_period(config, "pointer_quiet_period_ms")?,
            keyboard_quiet_period_ms: quiet_period(config, "keyboard_quiet_period_ms")?,
            click_quiet_period_ms: quiet_period(config, "click_quiet_period_ms")?,
            pointer_deadzone_px: ranged(config, "pointer_deadzone_px", DEFAULT_DEADZONE_PX, DEADZONE_RANGE, "pixels")?,
            secure_desktop_wait_ms: ranged(config, "secure_desktop_wait_ms", SECURE_WAIT_MS, SECURE_WAIT_RANGE, "milliseconds")?,
            context_bitrate_kbps: ranged(config, "context_bitrate_kbps", CONTEXT_BITRATE / BITS_PER_KBIT, BITRATE_RANGE, "kbit/s")?,
            inspect_bitrate_kbps: ranged(config, "inspect_bitrate_kbps", INSPECT_BITRATE / BITS_PER_KBIT, BITRATE_RANGE, "kbit/s")?,
            input_step_ms: ranged(config, "input_step_ms", STEP_MS, STEP_RANGE, "milliseconds")?,
            slow_action_threshold_ms: ranged(
                config,
                "slow_action_threshold_ms",
                portos_skydive_session::latency::DEFAULT_SLOW_ACTION_MS,
                SLOW_THRESHOLD_RANGE,
                "milliseconds",
            )?,
            ..Self::default()
        })
    }

    /// The Guard's quiet periods (`SessionDeps::quiet`): each 0, commands resume at once, unless
    /// set.
    #[must_use]
    pub const fn quiet_periods(&self) -> QuietPeriods {
        QuietPeriods {
            pointer_ms: self.pointer_quiet_period_ms,
            keyboard_ms: self.keyboard_quiet_period_ms,
            click_ms: self.click_quiet_period_ms,
        }
    }

    /// The executor's settings: its defaults, stepping at `input_step_ms`.
    #[must_use]
    pub fn executor(&self) -> ExecutorConfig {
        ExecutorConfig { step: Duration::from_millis(u64::from(self.input_step_ms)), ..ExecutorConfig::default() }
    }

    /// `secure_desktop_wait_ms` as a duration.
    #[must_use]
    pub fn secure_wait(&self) -> Duration {
        Duration::from_millis(u64::from(self.secure_desktop_wait_ms))
    }

    /// The context video's bitrate in bits a second.
    #[must_use]
    pub const fn context_bitrate(&self) -> u32 {
        self.context_bitrate_kbps.saturating_mul(BITS_PER_KBIT)
    }

    /// The inspect stills' bitrate in bits a second.
    #[must_use]
    pub const fn inspect_bitrate(&self) -> u32 {
        self.inspect_bitrate_kbps.saturating_mul(BITS_PER_KBIT)
    }

    /// How the context video is paced.
    #[must_use]
    pub const fn pacing(&self) -> Pacing {
        Pacing {
            base_fps: self.video_base_fps,
            max_fps: self.video_max_fps,
            predict_refreshes: self.video_predict_refreshes,
            hold_steady_ms: self.video_hold_steady_ms,
            hold_early_changes: self.video_hold_early_changes,
            after_action_ms: self.video_after_action_ms,
        }
    }

    /// The configured hotkey and tunable settings, as `get-status` reports them (`settings`): every number the
    /// instance may set, each its default unless set. A call reads them when it starts, so one
    /// already running keeps the values it started with.
    #[must_use]
    pub fn settings_json(&self) -> Value {
        json!({
            "hotkey": self.hotkey.as_deref().unwrap_or("off"),
            "record": self.record,
            "performance_stats": self.performance_stats,
            "task_retention_days": self.task_retention_days,
            "done_tasks_max": self.done_tasks_max,
            "pointer_quiet_period_ms": self.pointer_quiet_period_ms,
            "keyboard_quiet_period_ms": self.keyboard_quiet_period_ms,
            "click_quiet_period_ms": self.click_quiet_period_ms,
            "pointer_deadzone_px": self.pointer_deadzone_px,
            "secure_desktop_wait_ms": self.secure_desktop_wait_ms,
            "context_bitrate_kbps": self.context_bitrate_kbps,
            "inspect_bitrate_kbps": self.inspect_bitrate_kbps,
            "video_base_fps": self.video_base_fps,
            "video_max_fps": self.video_max_fps,
            "video_predict_refreshes": self.video_predict_refreshes,
            "encoder_quality_vs_speed": self.encoder_quality_vs_speed,
            "video_gpu_priority": self.video_gpu_priority,
            "video_capture": self.video_capture.label(),
            "video_hold_steady_ms": self.video_hold_steady_ms,
            "video_hold_early_changes": self.video_hold_early_changes,
            "video_after_action_ms": self.video_after_action_ms,
            "input_step_ms": self.input_step_ms,
            "slow_action_threshold_ms": self.slow_action_threshold_ms,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults() {
        assert_eq!(SkydiveConfig::from_value(&json!({})).unwrap_or_default(), SkydiveConfig::default());
    }

    #[test]
    fn reads_every_key() {
        let c = SkydiveConfig::from_value(
            &json!({"display": "monitor:DP-2", "auth_file": "a.json", "endpoint": "http://127.0.0.1:9", "trace": true, "record": true}),
        );
        let c = c.unwrap_or_default();
        assert_eq!(c.display, DisplayChoice::Monitor("DP-2".into()));
        let off = SkydiveConfig::from_value(&json!({"display": "off"})).unwrap();
        assert_eq!(off.display, DisplayChoice::Off, "the engine's syntax: a call is refused, not the setting");
        assert_eq!(SkydiveConfig::from_value(&json!({})).unwrap().display, DisplayChoice::Off, "absent is off: no grant");
        assert_eq!(SkydiveConfig::from_value(&json!({"display": null})).unwrap().display, DisplayChoice::Off, "null is absent");
        assert_eq!(SkydiveConfig::from_value(&json!({"display": "primary"})).unwrap().display, DisplayChoice::Primary);
        assert_eq!(c.auth_file, Some(PathBuf::from("a.json")));
        assert!(c.trace);
        assert!(c.record);
    }

    #[test]
    fn the_microphone_and_the_analytics_choice() {
        let d = SkydiveConfig::from_value(&json!({})).unwrap();
        assert_eq!((d.microphone.as_deref(), d.analytics), (None, true), "the default microphone; statistics on");
        let c = SkydiveConfig::from_value(&json!({"microphone": "Headset (USB)", "analytics": false})).unwrap();
        assert_eq!((c.microphone.as_deref(), c.analytics), (Some("Headset (USB)"), false));
        assert_eq!(SkydiveConfig::from_value(&json!({"microphone": ""})).unwrap().microphone, None, "empty is the default");
        for (bad, reason) in [
            (json!({"analytics": "no"}), "SETTING_TYPE"),
            (json!({"microphone": 1}), "SETTING_TYPE"),
            (json!({"microphone": "m".repeat(MAX_MICROPHONE_CHARS + 1)}), "SETTING_RANGE"),
        ] {
            assert_eq!(SkydiveConfig::from_value(&bad).unwrap_err().data.unwrap()["reason"], reason, "{bad}");
        }
    }

    #[test]
    fn refuses_what_is_wrong() {
        for (bad, reason) in [
            (json!({"display": "left"}), "DISPLAY_INVALID"),
            (json!({"display": "monitor:"}), "DISPLAY_INVALID"),
            (json!({"trace": "yes"}), "SETTING_TYPE"),
            (json!({"record": "yes"}), "SETTING_TYPE"),
            (json!({"auth_file": 3}), "SETTING_TYPE"),
            (json!({"endpoint": "https://chatgpt.com"}), "ENDPOINT_NOT_LOOPBACK"),
            (json!({"analytics_endpoint": "https://www.example.com"}), "ENDPOINT_NOT_LOOPBACK"),
        ] {
            let e = SkydiveConfig::from_value(&bad).err().map(|e| e.data.unwrap_or_default()["reason"].clone());
            assert_eq!(e, Some(json!(reason)), "{bad}");
        }
    }

    #[test]
    fn each_quiet_period_defaults_to_zero_and_takes_a_valid_value() {
        let d = SkydiveConfig::from_value(&json!({})).unwrap();
        assert_eq!((d.pointer_quiet_period_ms, d.keyboard_quiet_period_ms, d.click_quiet_period_ms), (0, 0, 0));
        assert_eq!(d.quiet_periods(), QuietPeriods::default(), "the Guard's default: no quiet period");
        for key in ["pointer_quiet_period_ms", "keyboard_quiet_period_ms", "click_quiet_period_ms"] {
            let c = SkydiveConfig::from_value(&json!({key: 250})).unwrap();
            let got = [c.pointer_quiet_period_ms, c.keyboard_quiet_period_ms, c.click_quiet_period_ms];
            let want = match key {
                "pointer_quiet_period_ms" => [250, 0, 0],
                "keyboard_quiet_period_ms" => [0, 250, 0],
                _ => [0, 0, 250],
            };
            assert_eq!(got, want, "{key}");
            let q = c.quiet_periods();
            assert_eq!([q.pointer_ms, q.keyboard_ms, q.click_ms], want, "{key} reaches the Guard");
            assert!(SkydiveConfig::from_value(&json!({key: 10000})).is_ok());
            for (bad, reason) in [
                (json!(10001), "QUIET_PERIOD_RANGE"),
                (json!(-1), "SETTING_TYPE"),
                (json!("5"), "SETTING_TYPE"),
                (json!(1.5), "SETTING_TYPE"),
            ] {
                let e = SkydiveConfig::from_value(&json!({key: bad})).unwrap_err();
                assert_eq!(e.code, error_codes::INVALID_CONFIG, "{key} {bad}");
                assert_eq!(e.data.unwrap()["reason"], reason, "{key} {bad}");
            }
        }
    }

    #[test]
    fn the_pointer_dead_zone_defaults_to_eight_pixels_and_takes_a_valid_value() {
        assert_eq!(SkydiveConfig::from_value(&json!({})).unwrap().pointer_deadzone_px, DEFAULT_DEADZONE_PX);
        assert_eq!(DEFAULT_DEADZONE_PX, 8);
        for ok in [0, 12, 100] {
            assert_eq!(SkydiveConfig::from_value(&json!({"pointer_deadzone_px": ok})).unwrap().pointer_deadzone_px, ok);
        }
        assert_eq!(SkydiveConfig::from_value(&json!({"pointer_deadzone_px": 3})).unwrap().settings_json()["pointer_deadzone_px"], 3);
        for (bad, reason) in
            [(json!(101), "SETTING_RANGE"), (json!(-1), "SETTING_TYPE"), (json!("8"), "SETTING_TYPE"), (json!(1.5), "SETTING_TYPE")]
        {
            let e = SkydiveConfig::from_value(&json!({"pointer_deadzone_px": bad})).unwrap_err();
            assert_eq!(e.code, error_codes::INVALID_CONFIG, "{bad}");
            assert_eq!(e.data.unwrap()["reason"], reason, "{bad}");
        }
    }

    #[test]
    fn the_tunables_default_to_todays_values_and_reach_their_users() {
        let d = SkydiveConfig::from_value(&json!({})).unwrap();
        assert_eq!(d.secure_wait(), portos_skydive_session::edge::desktop::SECURE_WAIT);
        assert_eq!((d.context_bitrate(), d.inspect_bitrate()), (CONTEXT_BITRATE, INSPECT_BITRATE));
        assert_eq!(d.executor(), ExecutorConfig::default(), "the executor's own defaults");
        let c = SkydiveConfig::from_value(
            &json!({"secure_desktop_wait_ms": 1000, "context_bitrate_kbps": 100, "inspect_bitrate_kbps": 100_000, "input_step_ms": 100}),
        )
        .unwrap();
        assert_eq!(c.secure_wait(), Duration::from_secs(1));
        assert_eq!((c.context_bitrate(), c.inspect_bitrate()), (100_000, 100_000_000));
        assert_eq!(c.executor().step, Duration::from_millis(100));
        assert_eq!(c.executor().text_chunk, ExecutorConfig::default().text_chunk, "only the step changes");
    }

    #[test]
    fn a_tunable_out_of_range_or_of_the_wrong_type_is_refused() {
        for (key, low, high) in [
            ("secure_desktop_wait_ms", 999, 600_001),
            ("context_bitrate_kbps", 99, 100_001),
            ("inspect_bitrate_kbps", 99, 100_001),
            ("input_step_ms", 0, 101),
        ] {
            for (bad, reason) in [
                (json!(low), "SETTING_RANGE"),
                (json!(high), "SETTING_RANGE"),
                (json!(u64::MAX), "SETTING_RANGE"),
                (json!(-1), "SETTING_TYPE"),
                (json!("5"), "SETTING_TYPE"),
                (json!(1.5), "SETTING_TYPE"),
            ] {
                let e = SkydiveConfig::from_value(&json!({key: bad})).unwrap_err();
                assert_eq!(e.code, error_codes::INVALID_CONFIG, "{key} {bad}");
                assert_eq!(e.data.unwrap()["reason"], reason, "{key} {bad}");
            }
        }
    }

    #[test]
    fn video_pacing_defaults_to_a_steady_30_fps_and_checks_its_order() {
        let d = SkydiveConfig::from_value(&json!({})).unwrap();
        assert_eq!(d.pacing(), Pacing::default());
        assert_eq!((d.video_base_fps, d.video_max_fps, d.video_predict_refreshes), (30, 30, 1));
        assert_eq!((d.video_hold_steady_ms, d.video_after_action_ms), (100, 0), "a 100 ms hold, the after-action skip off");
        assert!(d.video_hold_early_changes, "a change too early to show a click is held");
        let c = SkydiveConfig::from_value(&json!({
            "video_base_fps": 20, "video_max_fps": 60, "video_predict_refreshes": 0,
            "video_hold_steady_ms": 0, "video_hold_early_changes": false, "video_after_action_ms": 0,
        }))
        .unwrap();
        assert_eq!(
            c.pacing(),
            Pacing { base_fps: 20, max_fps: 60, predict_refreshes: 0, hold_steady_ms: 0, hold_early_changes: false, after_action_ms: 0 },
            "each behaviour turns off on its own"
        );
        assert!(c.pacing().problem().is_none());
        let schema: Value = serde_json::from_str(include_str!("../plugin/config.schema.json")).unwrap();
        for (key, min, max, default) in [
            ("video_base_fps", 1, 240, 30),
            ("video_max_fps", 1, 240, 30),
            ("video_predict_refreshes", 0, 8, 1),
            ("video_hold_steady_ms", 0, 1000, 100),
            ("video_after_action_ms", 0, 1000, 0),
        ] {
            assert_eq!(schema["properties"][key], json!({"type":"integer","minimum":min,"maximum":max,"default":default}), "{key}");
            assert_eq!(SkydiveConfig::default().settings_json()[key], default);
            for (bad, reason) in [(json!(max + 1), "SETTING_RANGE"), (json!("30"), "SETTING_TYPE"), (json!(1.5), "SETTING_TYPE")] {
                let e = SkydiveConfig::from_value(&json!({key: bad})).unwrap_err();
                assert_eq!(e.data.unwrap()["reason"], reason, "{key} {bad}");
            }
        }
        assert_eq!(schema["properties"]["video_hold_early_changes"], json!({"type":"boolean","default":true}));
        assert_eq!(SkydiveConfig::default().settings_json()["video_hold_early_changes"], true);
        let e = SkydiveConfig::from_value(&json!({"video_hold_early_changes": "yes"})).unwrap_err();
        assert_eq!(e.data.unwrap()["reason"], "SETTING_TYPE");
        assert_eq!(SkydiveConfig::from_value(&json!({"video_base_fps": 0})).unwrap_err().data.unwrap()["reason"], "SETTING_RANGE");
        // The steady rate above the maximum: raising the base alone is refused.
        let e = SkydiveConfig::from_value(&json!({"video_base_fps": 60})).unwrap_err();
        assert_eq!(e.code, error_codes::INVALID_CONFIG);
        assert_eq!(e.data.unwrap()["reason"], "VIDEO_FPS_ORDER");
    }

    #[test]
    fn the_encoder_defaults_to_the_fastest_encode_at_the_highest_gpu_priority() {
        let d = SkydiveConfig::from_value(&json!({})).unwrap();
        assert_eq!((d.encoder_quality_vs_speed, d.video_gpu_priority), (0, 7));
        let c = SkydiveConfig::from_value(&json!({"encoder_quality_vs_speed": 100, "video_gpu_priority": 0})).unwrap();
        assert_eq!((c.encoder_quality_vs_speed, c.video_gpu_priority), (100, 0));
        let schema: Value = serde_json::from_str(include_str!("../plugin/config.schema.json")).unwrap();
        for (key, min, max, default) in [("encoder_quality_vs_speed", 0, 100, 0), ("video_gpu_priority", 0, 7, 7)] {
            assert_eq!(schema["properties"][key], json!({"type":"integer","minimum":min,"maximum":max,"default":default}), "{key}");
            assert_eq!(SkydiveConfig::default().settings_json()[key], default);
            for (bad, reason) in
                [(json!(max + 1), "SETTING_RANGE"), (json!(-1), "SETTING_TYPE"), (json!("7"), "SETTING_TYPE"), (json!(1.5), "SETTING_TYPE")]
            {
                let e = SkydiveConfig::from_value(&json!({key: bad})).unwrap_err();
                assert_eq!(e.data.unwrap()["reason"], reason, "{key} {bad}");
            }
        }
    }

    #[test]
    fn capture_defaults_to_desktop_duplication_and_takes_graphics_capture() {
        assert_eq!(SkydiveConfig::from_value(&json!({})).unwrap().video_capture, CaptureMethod::Duplication);
        let c = SkydiveConfig::from_value(&json!({"video_capture": "graphics_capture"})).unwrap();
        assert_eq!(c.video_capture, CaptureMethod::GraphicsCapture);
        assert_eq!(c.settings_json()["video_capture"], "graphics_capture");
        assert_eq!(SkydiveConfig::from_value(&json!({"video_capture": null})).unwrap().video_capture, CaptureMethod::Duplication);
        let schema: Value = serde_json::from_str(include_str!("../plugin/config.schema.json")).unwrap();
        assert_eq!(
            schema["properties"]["video_capture"],
            json!({"type": "string", "enum": ["duplication", "graphics_capture"], "default": "duplication"})
        );
        assert_eq!(SkydiveConfig::default().settings_json()["video_capture"], "duplication");
        for (bad, reason) in
            [(json!("wgc"), "SETTING_RANGE"), (json!(""), "SETTING_RANGE"), (json!(1), "SETTING_TYPE"), (json!(true), "SETTING_TYPE")]
        {
            let e = SkydiveConfig::from_value(&json!({"video_capture": bad})).unwrap_err();
            assert_eq!(e.data.unwrap()["reason"], reason, "{bad}");
        }
    }

    #[test]
    fn task_limits_match_the_schema_and_reject_invalid_values() {
        let schema: Value = serde_json::from_str(include_str!("../plugin/config.schema.json")).unwrap();
        for (key, min, max, default) in [("task_retention_days", 1, 365, 7), ("done_tasks_max", 0, 1000, 50)] {
            assert_eq!(schema["properties"][key], json!({"type":"integer","minimum":min,"maximum":max,"default":default}));
            assert_eq!(SkydiveConfig::default().settings_json()[key], default);
            for n in [min, max] {
                assert_eq!(SkydiveConfig::from_value(&json!({(key):n})).unwrap().settings_json()[key], n);
            }
            for n in [json!(min - 1), json!(max + 1), json!(0.5), json!("7")] {
                let err = SkydiveConfig::from_value(&json!({(key):n})).unwrap_err();
                assert_eq!(err.kind(), Some("INVALID_CONFIG"));
                assert!(matches!(err.data.unwrap()["reason"].as_str(), Some("SETTING_RANGE" | "SETTING_TYPE")));
            }
        }
    }

    #[test]
    fn local_slow_action_logging_threshold_is_typed_and_can_be_disabled() {
        assert_eq!(SkydiveConfig::default().slow_action_threshold_ms, 250);
        assert_eq!(SkydiveConfig::from_value(&json!({"slow_action_threshold_ms": 0})).unwrap().slow_action_threshold_ms, 0);
        for (setting, reason) in [(json!("slow"), "SETTING_TYPE"), (json!(600_001), "SETTING_RANGE")] {
            let err = SkydiveConfig::from_value(&json!({"slow_action_threshold_ms": setting})).unwrap_err();
            assert_eq!(err.code, error_codes::INVALID_CONFIG);
            assert_eq!(err.data.unwrap()["reason"], reason);
        }
    }

    #[test]
    fn loopback_only() {
        for ok in ["http://127.0.0.1:8080/x", "https://localhost", "http://[::1]:1/", "ws://127.9.9.9"] {
            assert!(is_loopback(ok), "{ok}");
        }
        for bad in [
            "http://example.com",
            "http://127.0.0.1@evil.com/",
            "http://localhost.evil.com",
            "127.0.0.1",
            "ftp://127.0.0.1",
            "http://10.0.0.1",
        ] {
            assert!(!is_loopback(bad), "{bad}");
        }
    }
}
