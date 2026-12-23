//! `--config <robot.toml>`: the run's settings in a file, as the container mounts it. Every key is
//! optional; a flag on the command line wins over the file, and the file over the defaults.
//!
//! ```toml
//! robot = "portos"                                  # or "sim"
//! endpoint = "me/ep/..."                            # as Port OS shows it
//! route = "me/r/..."                                # optional
//! instructions = "@instructions.txt"                # text, or @file (relative to this file)
//! session = "kitchen-tour"
//! store = "/data/sessions"
//! portos_token_file = "/run/secrets/portos/token"   # instead of this computer's link
//! pin_file = "/run/secrets/pin"                     # only when the camera asks for a PIN
//! codex_auth = "/run/secrets/codex/auth.json"
//! stun = ["stun.l.google.com:19302"]
//! turn = "relay.example.net:3478"                   # for `check`, `answer` and `join`
//! turn_credentials = "/run/secrets/turn/turn.json"  # the relay's sign-in, for `answer` and `join`
//! log = "json"                                      # or "text"
//! macros = "/data/macros.json"                      # the owner's macros, read only
//! stationary = true                                 # camera only: the robot never moves
//! camera_session = "shared"                         # or "single" (the default); "shared" for a Ring
//! pan_tilt = true                                   # a pan-tilt camera: turns pan it, nothing drives
//!
//! [steps]
//! drive_m = 0.3                                     # Forward and Back
//! turn_deg = 30                                     # Turn left and right
//! ```
//!
//! Relative paths are relative to the file's folder. Secrets are never values here: the file names
//! the files that hold them.

use std::path::{Path, PathBuf};

use serde::Deserialize;

use crate::exit::Failure;
use crate::moves::Steps;
use crate::portos::CameraSession;

/// The default instructions when neither a flag nor the file gives any.
pub const DEFAULT_INSTRUCTIONS: &str = "Look around the room and drive to the red ball. Play Happy when you reach it.";
/// The STUN server when neither a flag nor the file names one.
pub const DEFAULT_STUN: &str = "stun.l.google.com:19302";
/// The environment variable naming the file that holds the camera's PIN.
pub const PIN_FILE_ENV: &str = "SKYDIVE_ROBOROCK_PIN_FILE";

/// Which robot.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum RobotKind {
    /// The simulated room, with the camera over local WebRTC.
    #[default]
    Sim,
    /// The owner's Roborock through Port OS Cloud (needs `--endpoint`).
    Portos,
}

/// How the run reports.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, clap::ValueEnum)]
#[serde(rename_all = "lowercase")]
pub enum LogFormat {
    /// Lines for people on stderr.
    #[default]
    Text,
    /// One JSON object a line on stdout: timings, states and errors; never a token, an ID or audio.
    Json,
}

/// `robot.toml` as written. Unknown keys are refused, so a typo is not silently ignored.
#[derive(Debug, Default, Clone, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RobotConfig {
    pub robot: Option<RobotKind>,
    pub endpoint: Option<String>,
    pub route: Option<String>,
    pub instructions: Option<String>,
    pub session: Option<String>,
    pub store: Option<PathBuf>,
    pub portos_token_file: Option<PathBuf>,
    pub pin_file: Option<PathBuf>,
    pub codex_auth: Option<PathBuf>,
    pub stun: Option<Vec<String>>,
    pub turn: Option<String>,
    pub turn_credentials: Option<PathBuf>,
    pub log: Option<LogFormat>,
    pub macros: Option<PathBuf>,
    pub stationary: Option<bool>,
    pub camera_session: Option<CameraSession>,
    pub pan_tilt: Option<bool>,
    pub steps: Option<StepsConfig>,
}

/// `[steps]`.
#[derive(Debug, Default, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct StepsConfig {
    pub drive_m: Option<f64>,
    pub turn_deg: Option<f64>,
}

impl RobotConfig {
    /// Reads `path`; relative paths in it become relative to its folder.
    ///
    /// # Errors
    /// The file cannot be read (`CONFIG_UNREADABLE`) or is not valid (`CONFIG_INVALID`; the message
    /// names the line, never the line's text).
    pub fn load(path: &Path) -> Result<RobotConfig, Failure> {
        let text = std::fs::read_to_string(path)
            .map_err(|e| Failure::invalid_config("CONFIG_UNREADABLE", format!("cannot read --config {}: {e}", path.display())))?;
        let mut config =
            RobotConfig::parse(&text).map_err(|why| Failure::invalid_config("CONFIG_INVALID", format!("{}: {why}", path.display())))?;
        config.relative_to(path.parent().unwrap_or_else(|| Path::new(".")));
        Ok(config)
    }

    /// Parses the file's text. The error names the line and the problem, not the line's text (it
    /// may hold an ID).
    ///
    /// # Errors
    /// Not TOML, an unknown key, or a value of the wrong type.
    pub fn parse(text: &str) -> Result<RobotConfig, String> {
        toml::from_str(text).map_err(|e: toml::de::Error| {
            let line = e.span().map(|s| text.get(..s.start).unwrap_or(text).matches('\n').count() + 1);
            let why = e.message().lines().next().unwrap_or("not valid").to_owned();
            line.map_or(why.clone(), |n| format!("line {n}: {why}"))
        })
    }

    fn relative_to(&mut self, dir: &Path) {
        let fix = |p: &mut Option<PathBuf>| {
            if let Some(path) = p.as_mut()
                && path.is_relative()
            {
                *path = dir.join(&*path);
            }
        };
        fix(&mut self.store);
        fix(&mut self.portos_token_file);
        fix(&mut self.pin_file);
        fix(&mut self.codex_auth);
        fix(&mut self.macros);
        fix(&mut self.turn_credentials);
        if let Some(rest) = self.instructions.as_deref().and_then(|i| i.strip_prefix('@'))
            && Path::new(rest).is_relative()
        {
            self.instructions = Some(format!("@{}", dir.join(rest).display()));
        }
    }
}

/// What the command line said (`None` or empty: not given).
#[derive(Debug, Default, Clone)]
pub struct Flags {
    pub robot: Option<RobotKind>,
    pub endpoint: Option<String>,
    pub route: Option<String>,
    pub instructions: Option<String>,
    pub session: Option<String>,
    pub store: Option<PathBuf>,
    pub portos_token_file: Option<PathBuf>,
    /// `SKYDIVE_ROBOROCK_PIN_FILE`.
    pub pin_file: Option<PathBuf>,
    pub codex_auth: Option<PathBuf>,
    pub stun: Vec<String>,
    pub turn: Option<String>,
    /// `--turn-credentials`.
    pub turn_credentials: Option<PathBuf>,
    pub log: Option<LogFormat>,
    /// `--macros`.
    pub macros: Option<PathBuf>,
    /// `--stationary` (`Some(true)` when given).
    pub stationary: Option<bool>,
    /// `--camera-session`.
    pub camera_session: Option<CameraSession>,
    /// `--pan-tilt` (`Some(true)` when given).
    pub pan_tilt: Option<bool>,
}

/// The run's settings: flags, then the file, then the defaults.
#[derive(Debug, Clone, PartialEq)]
pub struct Settings {
    pub robot: RobotKind,
    pub endpoint: Option<String>,
    pub route: Option<String>,
    pub instructions: String,
    pub session: Option<String>,
    pub store: Option<PathBuf>,
    pub portos_token_file: Option<PathBuf>,
    pub pin_file: Option<PathBuf>,
    pub codex_auth: Option<PathBuf>,
    pub stun: Vec<String>,
    pub turn: Option<String>,
    /// The file holding the relay's username and password (`answer`, `join`).
    pub turn_credentials: Option<PathBuf>,
    pub log: LogFormat,
    /// The owner's read-only macros file.
    pub macros: Option<PathBuf>,
    /// A camera-only run: remote control is never started, every move and sound is refused.
    pub stationary: bool,
    /// The kind of camera session (`--robot portos`).
    pub camera_session: CameraSession,
    /// A pan-tilt camera run: camera only, and a turn pans the camera. Implies `stationary`
    /// (remote control is never started), so every check on it holds here too.
    pub pan_tilt: bool,
    pub steps: Steps,
}

impl Settings {
    /// Flags win over `config`, and `config` over the defaults.
    ///
    /// # Errors
    /// Step sizes out of range (`CONFIG_INVALID`).
    pub fn merge(flags: Flags, config: RobotConfig) -> Result<Settings, Failure> {
        let defaults = Steps::default();
        let s = config.steps.unwrap_or_default();
        let steps = Steps::new(s.drive_m.unwrap_or(defaults.drive_m), s.turn_deg.unwrap_or(defaults.turn_deg))
            .map_err(|why| Failure::invalid_config("CONFIG_INVALID", format!("[steps]: {why}")))?;
        let stun = if flags.stun.is_empty() {
            config.stun.filter(|s| !s.is_empty()).unwrap_or_else(|| vec![DEFAULT_STUN.to_owned()])
        } else {
            flags.stun
        };
        let pan_tilt = flags.pan_tilt.or(config.pan_tilt).unwrap_or(false);
        Ok(Settings {
            robot: flags.robot.or(config.robot).unwrap_or_default(),
            endpoint: flags.endpoint.or(config.endpoint),
            route: flags.route.or(config.route),
            instructions: flags.instructions.or(config.instructions).unwrap_or_else(|| DEFAULT_INSTRUCTIONS.to_owned()),
            session: flags.session.or(config.session),
            store: flags.store.or(config.store),
            portos_token_file: flags.portos_token_file.or(config.portos_token_file),
            pin_file: flags.pin_file.or(config.pin_file),
            codex_auth: flags.codex_auth.or(config.codex_auth),
            stun,
            turn: flags.turn.or(config.turn),
            turn_credentials: flags.turn_credentials.or(config.turn_credentials),
            log: flags.log.or(config.log).unwrap_or_default(),
            macros: flags.macros.or(config.macros),
            stationary: pan_tilt || flags.stationary.or(config.stationary).unwrap_or(false),
            camera_session: flags.camera_session.or(config.camera_session).unwrap_or_default(),
            pan_tilt,
            steps,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const FILE: &str = r#"
robot = "portos"
endpoint = "me/ep/from-file"
instructions = "@steer.txt"
session = "kitchen"
store = "data"
portos_token_file = "/run/secrets/portos/token"
stun = ["a:1", "b:2"]
log = "json"
macros = "shapes.json"
turn_credentials = "turn.json"
stationary = true

[steps]
drive_m = 0.5
turn_deg = 45
"#;

    #[test]
    fn file_values_apply() {
        let mut c = RobotConfig::parse(FILE).unwrap_or_else(|e| unreachable!("{e}"));
        c.relative_to(Path::new("cfg"));
        let s = Settings::merge(Flags::default(), c).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(s.robot, RobotKind::Portos);
        assert_eq!(s.endpoint.as_deref(), Some("me/ep/from-file"));
        assert_eq!(s.instructions, format!("@{}", Path::new("cfg").join("steer.txt").display()));
        assert_eq!(s.session.as_deref(), Some("kitchen"));
        assert_eq!(s.store, Some(Path::new("cfg").join("data")));
        assert_eq!(s.portos_token_file, Some(PathBuf::from("/run/secrets/portos/token")), "absolute paths stay");
        assert_eq!(s.stun, ["a:1", "b:2"]);
        assert_eq!(s.log, LogFormat::Json);
        assert_eq!(s.macros, Some(Path::new("cfg").join("shapes.json")));
        assert_eq!(s.turn_credentials, Some(Path::new("cfg").join("turn.json")));
        assert!(s.stationary);
        assert_eq!(s.steps, Steps { drive_m: 0.5, turn_deg: 45.0 });
    }

    #[test]
    fn flags_win() {
        let c = RobotConfig::parse(FILE).unwrap_or_else(|e| unreachable!("{e}"));
        let flags = Flags {
            robot: Some(RobotKind::Sim),
            endpoint: Some("me/ep/flag".into()),
            instructions: Some("go".into()),
            session: Some("hall".into()),
            stun: vec!["c:3".into()],
            log: Some(LogFormat::Text),
            ..Flags::default()
        };
        let s = Settings::merge(flags, c).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((s.robot, s.endpoint.as_deref(), s.instructions.as_str()), (RobotKind::Sim, Some("me/ep/flag"), "go"));
        assert_eq!((s.session.as_deref(), s.stun.as_slice(), s.log), (Some("hall"), ["c:3".to_owned()].as_slice(), LogFormat::Text));
    }

    #[test]
    fn nothing_given_is_the_defaults() {
        let s = Settings::merge(Flags::default(), RobotConfig::default()).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((s.robot, s.log, s.steps), (RobotKind::Sim, LogFormat::Text, Steps::default()));
        assert!(!s.stationary, "a run drives unless it is told not to");
        assert_eq!((s.instructions.as_str(), s.stun.as_slice()), (DEFAULT_INSTRUCTIONS, [DEFAULT_STUN.to_owned()].as_slice()));
    }

    #[test]
    fn stationary_comes_from_the_flag_then_the_file() {
        let merged = |flag: Option<bool>, file: &str| {
            let flags = Flags { stationary: flag, ..Flags::default() };
            Settings::merge(flags, RobotConfig::parse(file).unwrap_or_else(|e| unreachable!("{e}"))).map(|s| s.stationary)
        };
        assert_eq!(merged(None, "stationary = true").ok(), Some(true), "the file alone");
        assert_eq!(merged(Some(true), "").ok(), Some(true), "the flag alone");
        assert_eq!(merged(Some(true), "stationary = false").ok(), Some(true), "the flag wins over the file");
        assert_eq!(merged(Some(false), "stationary = true").ok(), Some(false), "a flag's no wins too");
        assert_eq!(merged(None, "").ok(), Some(false));
        assert!(RobotConfig::parse("stationary = \"yes\"").is_err(), "a bool only");
    }

    #[test]
    fn a_pan_tilt_run_is_camera_only() {
        let merged = |flag: Option<bool>, file: &str| {
            let flags = Flags { pan_tilt: flag, ..Flags::default() };
            Settings::merge(flags, RobotConfig::parse(file).unwrap_or_else(|e| unreachable!("{e}"))).map(|s| (s.pan_tilt, s.stationary))
        };
        assert_eq!(merged(None, "pan_tilt = true").ok(), Some((true, true)), "the file alone, and it never starts remote control");
        assert_eq!(merged(Some(true), "").ok(), Some((true, true)), "the flag alone");
        assert_eq!(merged(Some(false), "pan_tilt = true").ok(), Some((false, false)), "a flag's no wins");
        assert_eq!(merged(None, "").ok(), Some((false, false)));
    }

    #[test]
    fn the_camera_session_comes_from_the_flag_then_the_file() {
        let merged = |flag: Option<CameraSession>, file: &str| {
            let flags = Flags { camera_session: flag, ..Flags::default() };
            Settings::merge(flags, RobotConfig::parse(file).unwrap_or_else(|e| unreachable!("{e}"))).map(|s| s.camera_session)
        };
        assert_eq!(merged(None, "").ok(), Some(CameraSession::Single), "single by default");
        assert_eq!(merged(None, "camera_session = \"shared\"").ok(), Some(CameraSession::Shared));
        assert_eq!(merged(Some(CameraSession::Single), "camera_session = \"shared\"").ok(), Some(CameraSession::Single));
        assert!(RobotConfig::parse("camera_session = \"SHARED\"").is_err(), "lower case, as written in the docs");
        assert_eq!((CameraSession::Single.wire(), CameraSession::Shared.wire()), ("SINGLE_PEER", "SHARED"));
    }

    #[test]
    fn a_bad_file_names_the_line_not_its_text() {
        let e = RobotConfig::parse("robot = \"sim\"\nendpont = \"me/ep/SECRETID\"\n").unwrap_err();
        assert!(e.contains("line 2") && e.contains("endpont") && !e.contains("SECRETID"), "{e}");
        assert!(RobotConfig::parse("robot = \"tank\"").is_err());
        let steps = RobotConfig::parse("[steps]\ndrive_m = 9").unwrap_or_else(|e| unreachable!("{e}"));
        let f = Settings::merge(Flags::default(), steps).unwrap_err();
        assert_eq!((f.exit, f.reason()), (crate::exit::INVALID_CONFIG, Some("CONFIG_INVALID")));
    }

    #[test]
    fn a_missing_file_is_invalid_config() {
        let f = RobotConfig::load(Path::new("no/such/robot.toml")).unwrap_err();
        assert_eq!((f.exit, f.reason()), (crate::exit::INVALID_CONFIG, Some("CONFIG_UNREADABLE")));
    }
}
