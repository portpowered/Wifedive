//! `skydive-roborock`: the model drives a robot vacuum through its camera.
//!
//! ```text
//! skydive-roborock --robot sim --instructions "Find the red ball."     # the model drives the simulator
//! skydive-roborock --robot sim --no-agent --script moves.txt          # a script drives it instead
//! skydive-roborock --robot sim --record run1                          # also record into ./run1
//! skydive-roborock --robot portos --endpoint me/ep/<id>                # the owner's Roborock
//! skydive-roborock --robot sim --session kitchen-tour                 # save the agent's session
//! skydive-roborock --robot sim --macros shapes.json                   # the owner's macros, read only
//! skydive-roborock --config robot.toml --log json                     # settings from a file, JSON logs
//! skydive-roborock check                                              # everything a run needs, no moves
//! skydive-roborock sessions                                           # list saved sessions
//! skydive-roborock --robot portos --endpoint me/ep/<id> --hear robot   # the model hears the robot only
//! skydive-roborock --robot sim --view                                 # watch what the model sees
//! ```
//!
//! `--robot portos` drives the robot through Port OS Cloud with this computer's Port OS link
//! (`portos cloud link`; the home is `--portos-home`, `PORTOS_HOME` or the default), or with an
//! injected access token (`--portos-token-file`). The camera's PIN, when the robot asks for one,
//! comes from the file `SKYDIVE_ROBOROCK_PIN_FILE` names. Secrets come only from files.
//!
//! Start: the sign-ins, remote control, the camera session, the first picture, then the call. Stop
//! with Ctrl-C, `SIGTERM` or `--seconds` (or the model hangs up): the queue is cleared and the
//! robot halted (`stop-session`) at once, then the call ends, remote control ends and the camera
//! disconnects. A second Ctrl-C halts the robot again (waiting at most 1 s) and exits. Nothing is
//! written unless `--record` names a directory or `--session` names a session (see
//! `skydive_roborock::sessions`); a session keeps its macros in `macros.json` in its folder, and
//! every run that got as far as opening it, failed or not, adds a line to its run log. The exit
//! code says why it stopped (`skydive_roborock::exit`); `measure` exits through the same codes.

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use portos_cloud::controller::BlockingController;
use portos_cloud::{FileGrantStore, GrantStore as _, TokenSource};
use serde_json::json;
use skydive::{Config, Credentials, Event, Size, Stop};
use skydive_roborock::app::{App, MacroFiles, Parts};
use skydive_roborock::check::{self, Outcome, PortOsSignIn};
use skydive_roborock::config::{self, Flags, LogFormat, RobotConfig, RobotKind, Settings};
use skydive_roborock::exit::Failure;
use skydive_roborock::log::Log;
use skydive_roborock::measure;
use skydive_roborock::mic::{self, MicPump, OwnerFeed, OwnerMic, TalkKey};
use skydive_roborock::mixer::{self, HeardSpeaker, Mixer, SourceHandle};
use skydive_roborock::portos::{CameraOptions, EndpointMessenger, IdKind, PortOsRig, full_id, is_sign_in_error};
use skydive_roborock::recorder::Recorder;
use skydive_roborock::robot::stop_within;
use skydive_roborock::rtc::{RtcCamera, SimRig};
use skydive_roborock::sessions::{self, RunLine};
use skydive_roborock::timeline::Timeline;
use skydive_roborock::view::View;
use skydive_roborock::{Bounds, LocalSim, Panel, Robot as _, World, script};
use skydive_rtc::UdpPath;

/// The panel the model sees: a size the model is sent unscaled (`skydive::fitted` keeps it).
const PANEL: Size = Size::new(1024, 576);
/// The environment variable that once held the PIN itself; it is refused now (a file only).
const OLD_PIN_ENV: &str = "SKYDIVE_ROBOROCK_PIN";

// Command-line switches are bools by nature.
#[allow(clippy::struct_excessive_bools)]
#[derive(Parser, Debug)]
#[command(name = "skydive-roborock", version, about = "The model drives a robot vacuum through its camera.")]
struct Args {
    /// Settings from a TOML file (endpoint, instructions, step sizes, session, ...); flags win.
    #[arg(long, global = true)]
    config: Option<PathBuf>,
    /// Which robot [default: sim].
    #[arg(long, value_enum)]
    robot: Option<RobotKind>,
    /// What the model should do: text, or @file to read it from a file.
    #[arg(long)]
    instructions: Option<String>,
    /// Record the camera, what the model saw and the timeline into this directory.
    #[arg(long)]
    record: Option<PathBuf>,
    /// Drive with a script instead of the model (see `--script`).
    #[arg(long)]
    no_agent: bool,
    /// The script for `--no-agent`, one step a line: `click <button>`, `hold <button> <ms>`,
    /// `wait <ms>`, `line <tokens>`, `stop`, `home` (a built-in demo when not given).
    #[arg(long)]
    script: Option<PathBuf>,
    /// Stop after this many seconds.
    #[arg(long)]
    seconds: Option<u64>,
    /// Codex's auth.json, when not in the usual place.
    #[arg(long, global = true)]
    codex_auth: Option<PathBuf>,
    /// `--robot portos`: the robot's Port OS endpoint ID: `me/ep/...` as Port OS shows it, a UUID
    /// or the full `port1/principals/.../endpoints/...`.
    #[arg(long, global = true)]
    endpoint: Option<String>,
    /// `--robot portos`: one of the endpoint's routes, when Port OS should not pick.
    #[arg(long, global = true)]
    route: Option<String>,
    /// `--robot portos`: STUN servers that tell the camera socket its public address
    /// [default: stun.l.google.com:19302].
    #[arg(long, global = true)]
    stun: Vec<String>,
    /// `check`: a TURN relay (`host:port`) to reach.
    #[arg(long, global = true)]
    turn: Option<String>,
    /// `--robot portos`: the Port OS home holding this computer's link.
    #[arg(long, global = true)]
    portos_home: Option<PathBuf>,
    /// `--robot portos`: a file holding an injected Port OS access token (`portos cloud token
    /// --export`), used instead of this computer's link and never refreshed.
    #[arg(long, global = true)]
    portos_token_file: Option<PathBuf>,
    /// Start or continue the saved session with this name (lower-case letters, digits and `-`,
    /// up to 40). Without it nothing is saved.
    #[arg(long)]
    session: Option<String>,
    /// Start a new session; refused if the name exists. Without `--session` it is named
    /// `run-YYYYMMDD-HHMM`.
    #[arg(long)]
    new: bool,
    /// Keep the session's tasks and notes and forget its conversation.
    #[arg(long)]
    fresh: bool,
    /// Where sessions are saved (or `SKYDIVE_STORE`); the platform's data folder otherwise.
    #[arg(long, global = true)]
    store: Option<PathBuf>,
    /// The owner's macros (a `macros.json`), read only and shared by every session: the writer
    /// opens them but saves a copy under a new name.
    #[arg(long)]
    macros: Option<PathBuf>,
    /// `text` for people on stderr, or `json`: one object a line on stdout [default: text].
    #[arg(long, value_enum, global = true)]
    log: Option<LogFormat>,
    /// What the model hears, mixed: `robot` (its microphone), `owner` (this computer's
    /// microphone), `ours` (the sounds and notes we play).
    #[arg(long, value_enum, value_delimiter = ',', default_values = ["robot", "owner"])]
    hear: Vec<Hear>,
    /// This computer's microphone: `on`, `hold` (only while Space is held in the `--view`
    /// window) or `off`. Windows only for now; `on` there, `off` elsewhere and with a test server.
    #[arg(long, value_enum)]
    owner_mic: Option<OwnerMicArg>,
    /// The robot's microphone reaches the model only when louder than this (1 to 32767; motor
    /// noise is about 4000). Off by default.
    #[arg(long, value_parser = clap::value_parser!(i16).range(1..))]
    robot_mic_gate: Option<i16>,
    /// Open a window with the panel the model sees, live, and the call's status in its title.
    #[arg(long)]
    view: bool,
    /// A test model server on this computer, with made-up credentials (for tests).
    #[arg(long, hide = true)]
    test_server: Option<String>,
    #[command(subcommand)]
    command: Option<Command>,
}

/// A source the model hears (`--hear`).
#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum Hear {
    Robot,
    Owner,
    Ours,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, ValueEnum)]
enum OwnerMicArg {
    On,
    Hold,
    Off,
}

impl Args {
    /// `--owner-mic`, or its default: on on Windows (the only system that opens it for now), off
    /// elsewhere and with `--test-server` (a test never opens the developer's microphone).
    fn owner_mic(&self) -> OwnerMic {
        match self.owner_mic {
            Some(OwnerMicArg::On) => OwnerMic::On,
            Some(OwnerMicArg::Hold) => OwnerMic::Hold,
            Some(OwnerMicArg::Off) => OwnerMic::Off,
            None if cfg!(windows) && self.test_server.is_none() => OwnerMic::On,
            None => OwnerMic::Off,
        }
    }
}

/// Refuses hearing flags that cannot work, before anything starts (a usage error, exit 2).
fn check_hearing(args: &Args) -> Result<(), Failure> {
    if args.no_agent {
        return Ok(());
    }
    match args.owner_mic() {
        OwnerMic::Hold if !args.view => Err(Failure::usage("--owner-mic hold needs --view: hold Space in its window to talk")),
        OwnerMic::On | OwnerMic::Hold if !cfg!(windows) => {
            Err(Failure::usage("this computer's microphone opens only on Windows for now: use --owner-mic off"))
        }
        _ => Ok(()),
    }
}

/// What the owner is told when their microphone opens, and when it changes.
fn mic_opened_line(mode: OwnerMic) -> &'static str {
    match mode {
        OwnerMic::Hold => "this computer's microphone is on while you hold Space in the view window (--owner-mic off to stop)",
        _ => "this computer's microphone is on: the model hears it (--owner-mic off to stop)",
    }
}

/// A line for the owner about their microphone's state; `None` for a passing state.
#[cfg_attr(not(windows), allow(dead_code))]
fn mic_state_line(state: &skydive::MicState) -> Option<String> {
    use skydive::MicState;
    match state {
        MicState::Live(name) => {
            Some(format!("this computer's microphone is live{}", name.as_ref().map_or_else(String::new, |n| format!(": {n}"))))
        }
        MicState::Reopening => None,
        MicState::Lost(reason) => Some(format!(
            "this computer's microphone was lost{}: the model does not hear you until it is back",
            reason.as_ref().map_or_else(String::new, |r| format!(" ({r})"))
        )),
        MicState::Absent => Some("no microphone on this computer: the model does not hear you until one is plugged in".into()),
        MicState::Stopped(e) => Some(format!("this computer's microphone stopped ({e}): the model no longer hears you")),
    }
}

#[derive(Subcommand, Debug)]
enum Command {
    /// List the saved sessions (or show or remove one).
    Sessions {
        #[command(subcommand)]
        action: Option<SessionsAction>,
    },
    /// Scripted checks of how the robot behaves, measured with its camera (spec 8.1). They drive
    /// the robot: on the real one, run them only when you mean to.
    Measure {
        /// start, stop, takeover, short-moves, turn, square, chain, idle or home.
        check: String,
        /// The robot to measure: this flag, else `--robot` before `measure`, else the `--config`
        /// file's `robot` key, else `sim`. A robot.toml that says `portos` makes this drive the real
        /// robot. The two `--robot` flags must agree. The connection options (`--endpoint`,
        /// `--config`, ...) may go before or after `measure`.
        #[arg(long, value_enum)]
        robot: Option<RobotKind>,
        /// Write the JSON report here; it goes to standard output otherwise.
        #[arg(long)]
        out: Option<PathBuf>,
        /// The idle check's still pause, in seconds.
        #[arg(long, default_value_t = 35)]
        idle_secs: u64,
        /// The share of pixels, in percent, that must change for two pictures to count as different.
        #[arg(long, default_value_t = 0.05)]
        threshold: f64,
    },
    /// Check everything a run needs, without moving the robot: the sign-ins, the robot's endpoint,
    /// chatgpt.com, STUN and the TURN relay. Prints each round trip.
    Check,
}

#[derive(Subcommand, Debug)]
enum SessionsAction {
    /// A session's tasks, notes and run log.
    Show { name: String },
    /// Remove a session (asks first).
    Rm {
        name: String,
        /// Do not ask.
        #[arg(long)]
        yes: bool,
    },
}

/// The robot the panel drives.
enum Rig {
    Sim(SimRig),
    PortOs(PortOsRig),
}

impl Rig {
    fn camera(&self) -> &RtcCamera {
        match self {
            Rig::Sim(r) => &r.camera,
            Rig::PortOs(r) => r.camera.rtc(),
        }
    }

    fn parts(&self) -> Parts {
        match self {
            Rig::Sim(r) => r.parts(),
            Rig::PortOs(r) => r.parts(),
        }
    }

    fn stop(&self) {
        match self {
            Rig::Sim(r) => r.stop(),
            Rig::PortOs(r) => r.stop(),
        }
    }
}

/// What the model hears (`--hear`, `--owner-mic`, `--robot-mic-gate`): the mixer feeding the
/// call's audio input, and its sources.
struct Hearing {
    mixer: Mixer,
    samples: Option<skydive::Samples>,
    robot: Option<SourceHandle>,
    ours: Option<SourceHandle>,
    owner: Option<Arc<OwnerFeed>>,
    mode: OwnerMic,
    #[cfg(windows)]
    owner_mic: Option<skydive::Microphone>,
}

impl Hearing {
    /// The mixer and the sources `--hear` names (flags checked by [`check_hearing`]). No device is
    /// opened: the owner's microphone opens in [`Hearing::open_mic`], just before the call.
    /// Nothing is mixed until [`Hearing::start`]. `talk` is the push-to-talk key, when there is a
    /// window to hold it in.
    fn new(args: &Args, talk: Option<&TalkKey>) -> Result<Hearing, Failure> {
        check_hearing(args)?;
        let mode = args.owner_mic();
        let talk = talk.cloned().unwrap_or_default();
        let (audio, samples) = skydive::audio_in(mixer::RATE);
        let mixer = Mixer::into_audio_in(audio);
        let hears = |h: Hear| args.hear.contains(&h);
        let robot = hears(Hear::Robot).then(|| mixer.source("robot"));
        if let (Some(robot), Some(level)) = (&robot, args.robot_mic_gate) {
            robot.set_gate(level);
        }
        // A whole sound or note line (up to 10 s) is queued at once and played out in real time.
        let ours = hears(Hear::Ours).then(|| mixer.source_with_backlog("ours", Duration::from_secs(12)));
        let owner =
            (hears(Hear::Owner) && mode != OwnerMic::Off).then(|| Arc::new(OwnerFeed::new(mode, talk.clone(), mixer.source("owner"))));
        Ok(Hearing {
            mixer,
            samples: Some(samples),
            robot,
            ours,
            owner,
            mode,
            #[cfg(windows)]
            owner_mic: None,
        })
    }

    /// Opens this computer's microphone when the model is to hear it, and tells the owner through
    /// the log (a JSON line with `--log json`); its later losses and returns are told too.
    #[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))] // only Windows can fail to open it
    fn open_mic(&mut self, log: &Log) -> Result<(), Failure> {
        let Some(feed) = &self.owner else {
            return Ok(());
        };
        #[cfg(windows)]
        {
            let feed = Arc::clone(feed);
            let told_log = log.clone();
            let mut first = true;
            let mic = skydive::microphone(
                move |block| feed.push(block),
                move |state| {
                    // The first live state was already told by the "is on" line.
                    let told = first && matches!(state, skydive::MicState::Live(_));
                    first = false;
                    if let Some(line) = mic_state_line(&state).filter(|_| !told) {
                        if matches!(state, skydive::MicState::Live(_)) {
                            told_log.say("mic", &line);
                        } else {
                            told_log.warn("mic", &line);
                        }
                    }
                },
            )
            .map_err(|e| Failure::other("OWNER_MIC_FAILED", format!("this computer's microphone: {e}")))?;
            self.owner_mic = Some(mic);
        }
        #[cfg(not(windows))]
        let _ = feed;
        log.say("mic", mic_opened_line(self.mode));
        Ok(())
    }

    /// The robot's parts, its speaker also heard by the model with `--hear ours`.
    fn parts(&self, mut parts: Parts) -> Parts {
        if let Some(ours) = &self.ours {
            parts.speaker = Arc::new(HeardSpeaker::new(parts.speaker, ours.clone()));
        }
        parts
    }

    /// Mixes from now on: a block every 20 ms into the call.
    fn start(&self) -> Result<(), Failure> {
        self.mixer.start().map_err(|e| Failure::other("AUDIO_FAILED", format!("the mixer thread: {e}")))
    }

    /// Stops the microphone and the mixer; what was mixed, for the timeline.
    fn stop(&mut self) -> serde_json::Value {
        #[cfg(windows)]
        if let Some(m) = &mut self.owner_mic {
            m.stop();
        }
        self.mixer.stop();
        let mut stats = self.mixer.stats();
        if let Some(feed) = &self.owner {
            let (passed, held_back) = feed.counts();
            stats["owner_mic"] = json!({ "passed": passed, "held_back": held_back });
        }
        stats
    }
}

/// What the model hears and the robot's microphone pump: none without the model; the robot's
/// microphone, shut while it plays a sound, goes into the mixer's `robot` source.
fn listen(args: &Args, rig: &Rig, view: Option<&View>) -> Result<(Option<Hearing>, Option<MicPump>), Failure> {
    let hearing = if args.no_agent { None } else { Some(Hearing::new(args, view.map(View::talk))?) };
    let robot_source = hearing.as_ref().and_then(|h| h.robot.clone());
    let microphone = match rig {
        Rig::PortOs(r) => MicPump::start(r.camera.rtc().microphone(), r.mic_gate(mic::DEFAULT_TAIL), move |pcm: &[i16]| {
            if let Some(robot) = &robot_source {
                robot.push(pcm);
            }
        })
        .ok(),
        Rig::Sim(_) => None,
    };
    Ok((hearing, microphone))
}

/// What a call takes besides the panel: the saved store and what the model hears.
struct CallParts<'a> {
    store: Option<skydive::Store>,
    hearing: Option<&'a mut Hearing>,
    /// `--view`: the call's status goes in its title.
    view: Option<&'a View>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    let settings = match settings(&args) {
        Ok(s) => s,
        Err(f) => {
            Log::stdout(args.log.unwrap_or_default()).failure(&f);
            return ExitCode::from(f.exit);
        }
    };
    let log = Log::stdout(settings.log);
    init_tracing(&log);
    for id in settings.endpoint.iter().chain(&settings.route) {
        log.redact_id(id);
    }
    let view = (args.view && args.command.is_none()).then(|| View::new(args.owner_mic() == OwnerMic::Hold));
    let result = with_view(view.as_ref(), &log, || match &args.command {
        Some(Command::Sessions { action }) => sessions_command(&settings, action.as_ref()),
        Some(Command::Check) => check_command(&args, &settings, &log),
        Some(Command::Measure { check, robot, out, idle_secs, threshold }) => {
            let m = MeasureArgs { check, robot: *robot, out: out.as_deref(), idle_secs: *idle_secs, threshold: *threshold };
            measure_main(&args, &settings, &log, &m)
        }
        None => run(&args, &settings, &log, view.as_ref()),
    });
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            log.failure(&f);
            ExitCode::from(f.exit)
        }
    }
}

/// Runs `run`, with the `--view` window on this (the main) thread while it goes: macOS draws
/// windows only there. A window that cannot open, or is closed, leaves the run going.
fn with_view(view: Option<&View>, log: &Log, run: impl FnOnce() -> Result<(), Failure> + Send) -> Result<(), Failure> {
    let Some(view) = view else {
        return run();
    };
    std::thread::scope(|scope| {
        let running = scope.spawn(run);
        let shown = view.run_window(|| running.is_finished());
        if !running.is_finished() {
            let why = shown.err().unwrap_or_else(|| "the view window was closed".into());
            let talk = if view.hold() { " push-to-talk is off for the rest of the run: the model no longer hears you." } else { "" };
            log.warn("view", &format!("{why}; the run goes on without it.{talk}"));
        }
        // A panic in the run is the process's panic, as without the window.
        running.join().unwrap_or_else(|panic| std::panic::resume_unwind(panic))
    })
}

/// Flags, then `--config`, then the defaults.
fn settings(args: &Args) -> Result<Settings, Failure> {
    let file = args.config.as_deref().map(RobotConfig::load).transpose()?.unwrap_or_default();
    let flags = Flags {
        robot: args.robot,
        endpoint: args.endpoint.clone(),
        route: args.route.clone(),
        instructions: args.instructions.clone(),
        session: args.session.clone(),
        store: args.store.clone(),
        portos_token_file: args.portos_token_file.clone(),
        pin_file: std::env::var_os(config::PIN_FILE_ENV).filter(|v| !v.is_empty()).map(PathBuf::from),
        codex_auth: args.codex_auth.clone(),
        stun: args.stun.clone(),
        turn: args.turn.clone(),
        log: args.log,
        macros: args.macros.clone(),
    };
    Settings::merge(flags, file)
}

fn init_tracing(log: &Log) {
    use tracing_subscriber::layer::SubscriberExt as _;
    use tracing_subscriber::util::SubscriberInitExt as _;
    use tracing_subscriber::{EnvFilter, Layer as _};
    match log.format() {
        LogFormat::Text => tracing_subscriber::fmt().with_env_filter(EnvFilter::from_default_env()).with_writer(std::io::stderr).init(),
        LogFormat::Json => {
            let filter = EnvFilter::try_from_default_env().unwrap_or_else(|_| EnvFilter::new("warn"));
            tracing_subscriber::registry().with(log.layer().with_filter(filter)).init();
        }
    }
}

/// The Port OS controller, its principal, and the camera's PIN, for `--robot portos`.
type PortOsStart = ((BlockingController, Option<String>), Option<String>);

/// What is checked before a session opens or the robot starts: the command line, the PIN file and
/// the sign-ins. An expired or missing sign-in ends the run here with its own exit code; nothing
/// retries.
fn preflight(args: &Args, settings: &Settings, log: &Log) -> Result<Option<PortOsStart>, Failure> {
    refuse_old_pin_env()?;
    let portos = match settings.robot {
        RobotKind::Portos => Some(portos_preflight(args, settings, log)?),
        RobotKind::Sim => None,
    };
    if !args.no_agent && args.test_server.is_none() {
        chatgpt_ready(settings, log)?;
    }
    Ok(portos)
}

/// `SKYDIVE_ROBOROCK_PIN` held the PIN itself once; it is refused now.
fn refuse_old_pin_env() -> Result<(), Failure> {
    if std::env::var_os(OLD_PIN_ENV).is_some_and(|v| !v.is_empty()) {
        return Err(Failure::usage(format!(
            "{OLD_PIN_ENV} is no longer read: put the PIN in a file and name it with {}",
            config::PIN_FILE_ENV
        )));
    }
    Ok(())
}

/// What the real robot needs before it starts (a run's or `measure`'s): `--endpoint`, the PIN file
/// (redacted from every later line) and the Port OS sign-in. The caller has refused the old PIN
/// variable ([`refuse_old_pin_env`]).
fn portos_preflight(args: &Args, settings: &Settings, log: &Log) -> Result<PortOsStart, Failure> {
    if settings.endpoint.is_none() {
        return Err(Failure::usage("--robot portos needs --endpoint <id>"));
    }
    let pin = read_pin(settings.pin_file.as_deref())?;
    if let Some(pin) = &pin {
        log.redact_exact(pin);
    }
    Ok((portos_controller(args, settings, log)?, pin))
}

/// `--record DIR`: the timeline written there and the recorder; the timeline in memory otherwise.
/// Its rows are redacted by the run's log.
fn recording(args: &Args, log: &Log) -> Result<(Arc<Timeline>, Option<Arc<Recorder>>), Failure> {
    let failed = |e: std::io::Error| Failure::other("RECORD_FAILED", format!("cannot record: {e}"));
    let Some(dir) = &args.record else {
        return Ok((Arc::new(Timeline::memory().redacted_by(log)), None));
    };
    std::fs::create_dir_all(dir).map_err(|e| Failure::other("RECORD_FAILED", format!("cannot create {}: {e}", dir.display())))?;
    let timeline = Arc::new(Timeline::recording(dir).map_err(failed)?.redacted_by(log));
    let recorder = Arc::new(Recorder::create(dir, Arc::clone(&timeline)).map_err(failed)?);
    Ok((timeline, Some(recorder)))
}

fn run(args: &Args, settings: &Settings, log: &Log, view: Option<&View>) -> Result<(), Failure> {
    // Flags that cannot work are refused before the session or the robot starts.
    check_hearing(args)?;
    let portos = preflight(args, settings, log)?;

    // The session next: one in use, or a store that cannot be written, is refused before the
    // robot starts.
    let request = sessions::Request { session: settings.session.clone(), new: args.new, fresh: args.fresh, store: settings.store.clone() };
    let mut session = sessions::open(&request, sessions::wall_now())?;
    if let Some(s) = &session {
        log.say("session", &s.banner());
        if let Some(notice) = s.notice() {
            log.say("session", sessions::notice_line(notice));
        }
    }
    let started = (sessions::wall_now(), Instant::now());
    let stop = Stop::new();
    let last_stop = LastStop::default();
    watch_ctrl_c(&stop, &last_stop, log);
    if let Some(s) = args.seconds {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(s));
            stop.stop();
        });
    }
    // From here on every run, failed or not, is noted in the session's run log.
    let mut moves = 0;
    let result = drive_run(args, settings, log, view, portos, &stop, &last_stop, session.as_mut(), &mut moves);
    if let Some(s) = session {
        let ended = result.as_ref().ok();
        let end_reason = match &result {
            Ok(e) => e.reason.clone(),
            // A sign-in that went away is why the run ended, whatever the call said.
            Err(f) if f.exit == skydive_roborock::exit::NOT_SIGNED_IN || f.exit == skydive_roborock::exit::LINK_REVOKED => {
                f.reason().unwrap_or("signed_out").to_ascii_lowercase()
            }
            Err(_) => "error".to_owned(),
        };
        let line = RunLine {
            start: started.0,
            seconds: started.1.elapsed().as_secs_f64(),
            end_reason,
            moves,
            reaction_ms: ended.and_then(|e| e.reaction_ms),
            recording: args.record.clone(),
        };
        match (s.finish(&line), &result) {
            (Err(e), Ok(_)) => return Err(e.into()),
            // The run's own failure decides the exit code; the lost run line is a warning.
            (Err(e), Err(_)) => log.warn("session", &format!("the session's run log was not saved: {e}")),
            (Ok(()), _) => {}
        }
    }
    result.map(drop)
}

/// The run once its session is open: start, drive, stop. `moves` gets the moves answered.
#[allow(clippy::too_many_arguments)]
fn drive_run(
    args: &Args,
    settings: &Settings,
    log: &Log,
    view: Option<&View>,
    portos: Option<PortOsStart>,
    stop: &Stop,
    last_stop: &LastStop,
    session: Option<&mut sessions::Session>,
    moves: &mut u64,
) -> Result<Ended, Failure> {
    let (timeline, recorder) = recording(args, log)?;

    // Start: remote control and the camera, the first picture, then the panel and the call.
    let mut messenger = None;
    let rig = if let Some((signed_in, pin)) = portos {
        let (rig, m) = start_portos(settings, log, signed_in, pin, stop)?;
        messenger = Some(m);
        Rig::PortOs(rig)
    } else {
        log.say("state", "starting the simulated robot and its camera ...");
        Rig::Sim(SimRig::start(World::demo(), Bounds::default())?)
    };
    last_stop.arm(&rig);
    if let Some(rec) = &recorder {
        let rec = Arc::clone(rec);
        rig.camera().on_packet(move |p| rec.packet(&p));
    }
    let (mut hearing, mut microphone) = listen(args, &rig, view).inspect_err(|_| rig.stop())?;
    if !first_picture(&rig, stop, messenger.as_deref(), log)? {
        return Ok(Ended { reason: "user_stop".into(), reaction_ms: None });
    }
    timeline.row("camera", json!({ "what": "first picture" }));

    let (surface, frames) = skydive::surface(PANEL);
    let files = MacroFiles { own: session.as_ref().map(|s| s.dir.join("macros.json")), shared: settings.macros.clone() };
    let parts = hearing.as_ref().map_or_else(|| rig.parts(), |h| h.parts(rig.parts()));
    let app = match App::start_with(parts, frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline), &files) {
        Ok(app) => app,
        Err(e) => {
            rig.stop();
            return Err(e.into());
        }
    };
    set_up_panel(&app, &timeline, settings, log, view);

    let result = if args.no_agent {
        drive_by_script(args, &app, stop)
            .map(|()| Ended { reason: if stop.is_stopped() { "user_stop" } else { "script_done" }.into(), reaction_ms: None })
    } else {
        let store = session.and_then(sessions::Session::take_store);
        let call = CallParts { store, hearing: hearing.as_mut(), view };
        drive_by_model(args, settings, log, &app, surface, recorder.as_deref(), &rig, stop, call)
    };

    // Stop: the call has ended; the robot halted, no new move, remote control off, camera off.
    app.stop();
    rig.stop();
    if let Some(m) = &mut microphone {
        m.stop();
        let s = m.stats();
        timeline.row("microphone", json!({ "passed_samples": s.passed, "gated_samples": s.gated }));
    }
    if let Some(h) = &mut hearing {
        timeline.row("audio", h.stop());
    }
    if let Some(rec) = &recorder {
        rec.flush();
    }
    let summary = timeline.summary();
    match log.format() {
        LogFormat::Text => println!("{summary}"),
        LogFormat::Json => log.line("info", "summary", json!({ "msg": summary, "moves": timeline.moves_answered() })),
    }
    *moves = timeline.moves_answered();
    // A sign-in that went away mid-run is why the run ended, whatever the call said.
    match signed_out(messenger.as_deref()) {
        Some(f) => Err(f),
        None => result,
    }
}

/// How a second Ctrl-C halts the robot before the process exits, once the robot has started.
type Halt = Arc<dyn Fn() -> Result<(), skydive_roborock::RobotError> + Send + Sync>;

/// The [`Halt`] for the robot of this run, set once it has started.
#[derive(Clone, Default)]
struct LastStop(Arc<Mutex<Option<Halt>>>);

impl LastStop {
    /// The rig's robot: the simulated one, or the real one while a stop is owed (one sent home is
    /// left to dock).
    fn arm(&self, rig: &Rig) {
        match rig {
            Rig::Sim(_) => self.arm_robot(rig.parts().robot),
            Rig::PortOs(r) => self.arm_portos(&r.robot),
        }
    }

    fn arm_robot(&self, robot: Arc<dyn skydive_roborock::Robot>) {
        self.set(Arc::new(move || robot.stop()));
    }

    fn arm_portos(&self, robot: &Arc<skydive_roborock::portos::PortOsRobot>) {
        let robot = Arc::clone(robot);
        self.set(Arc::new(move || if robot.halt_owed() { robot.stop() } else { Ok(()) }));
    }

    fn set(&self, halt: Halt) {
        *self.0.lock().unwrap_or_else(PoisonError::into_inner) = Some(halt);
    }

    fn halt(&self) -> Option<Halt> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Tells the macro files' problems and gives the controls the run's step sizes (the one source the
/// buttons, Rec and the model's guide read), warning when one robot move cannot cover a step;
/// `--view` gets every panel picture from now on.
fn set_up_panel(app: &App, timeline: &Timeline, settings: &Settings, log: &Log, view: Option<&View>) {
    if let Some(v) = view {
        let v = v.clone();
        app.on_frame(move |w, h, rgba| v.show(w, h, rgba));
    }
    for row in timeline.rows("macros") {
        log.warn("macros", row["problem"].as_str().unwrap_or_default());
    }
    app.controls().set_steps(settings.steps);
    if let Some(warning) = skydive_roborock::steps_beyond(settings.steps, &app.controls().bounds()) {
        log.warn("steps", &format!("{warning}; the step is cut to that"));
    }
}

/// Waits up to 30 s for the camera's first picture: true when it came, false when a stop
/// (Ctrl-C, `SIGTERM`, `--seconds`) came first, which is a stop and not a fault. The rig is stopped
/// unless the picture came.
fn first_picture(rig: &Rig, stop: &Stop, messenger: Option<&EndpointMessenger>, log: &Log) -> Result<bool, Failure> {
    let first = Duration::from_secs(30);
    if wait_for(stop, first, || rig.camera().frames_received() > 0).is_some() {
        return Ok(true);
    }
    rig.stop();
    if let Some(f) = signed_out(messenger) {
        return Err(f);
    }
    if stop.is_stopped() {
        log.say("state", "stopped before the first camera picture");
        return Ok(false);
    }
    Err(Failure::robot_unavailable(format!("no camera picture within {} s", first.as_secs())))
}

/// The robot's sign-in failure, if one ended the run.
fn signed_out(messenger: Option<&EndpointMessenger>) -> Option<Failure> {
    messenger.and_then(EndpointMessenger::signed_out).map(Failure::from)
}

/// How a run's driving ended, for the session's run log.
struct Ended {
    reason: String,
    reaction_ms: Option<u64>,
}

/// `skydive-roborock sessions [show <name> | rm <name> [--yes]]`.
fn sessions_command(settings: &Settings, action: Option<&SessionsAction>) -> Result<(), Failure> {
    let root = sessions::store_root(settings.store.as_deref());
    let out = match action {
        None => sessions::list(&root),
        Some(SessionsAction::Show { name }) => sessions::show(&root, name)?,
        Some(SessionsAction::Rm { name, yes }) => sessions::remove(&root, name, *yes, ask)?,
    };
    print!("{out}");
    Ok(())
}

/// `skydive-roborock check`: each rung on its own line (or JSON line), then the first failure's
/// exit code.
fn check_command(args: &Args, settings: &Settings, log: &Log) -> Result<(), Failure> {
    let portos = match &settings.portos_token_file {
        Some(path) => {
            if let Ok(token) = std::fs::read_to_string(path) {
                log.redact(&token);
            }
            PortOsSignIn::TokenFile(path.clone())
        }
        None => PortOsSignIn::Link(home(args)?),
    };
    let chatgpt_auth = check::codex_auth_path(settings.codex_auth.as_deref());
    if let Some(s) = chatgpt_auth.as_deref().and_then(|p| check::read_chatgpt(p).ok()) {
        log.redact(&s.access_token);
        if let Some(account) = &s.account_id {
            log.redact(account);
        }
    }
    let endpoint = settings.endpoint.as_ref().map(|_| {
        Box::new(move || {
            let messenger = messenger(args, settings, log)?;
            messenger.read_remote_control().map_err(Failure::from)
        }) as check::EndpointRead<'_>
    });
    let plan = check::Plan {
        portos,
        chatgpt_auth,
        endpoint,
        chatgpt: check::CHATGPT.to_owned(),
        stun: settings.stun.clone(),
        turn: settings.turn.clone(),
        now: portos_cloud::unix_now(),
    };
    let result = check::run(plan, |rung| match log.format() {
        LogFormat::Text => println!("{}", rung.line()),
        LogFormat::Json => log.line(if matches!(rung.outcome, Outcome::Failed(_)) { "error" } else { "info" }, "check", rung.json()),
    });
    if result.is_ok() {
        log.say("check", "every check passed");
    }
    result
}

/// The Port OS home `--portos-home`, `PORTOS_HOME` or the default names.
fn home(args: &Args) -> Result<portos_config::Home, Failure> {
    portos_config::Home::resolve(args.portos_home.clone())
        .map_err(|e| Failure::invalid_config("PORTOS_HOME_INVALID", format!("the Port OS home {}: {}", e.path.display(), e.message)))
}

/// The Port OS service the home's `portos.toml` names; Port OS Cloud itself without one (as in the
/// container, which has a token file and no home).
fn device_client(args: &Args, log: &Log) -> portos_config::model::DeviceClientSection {
    let Ok(home) = portos_config::Home::resolve(args.portos_home.clone()) else {
        return portos_config::model::DeviceClientSection::default();
    };
    match portos_config::load_config(&home) {
        Ok(c) => c.device_client,
        Err(e) => {
            if home.config_file().exists() {
                log.warn("config", &format!("{}: {e}; using Port OS Cloud's defaults", home.config_file().display()));
            }
            portos_config::model::DeviceClientSection::default()
        }
    }
}

/// The controller for the robot, over the injected token or this computer's link, and the
/// principal short IDs belong to. An expired token or a missing link fails here, before anything
/// is sent.
fn portos_controller(args: &Args, settings: &Settings, log: &Log) -> Result<(BlockingController, Option<String>), Failure> {
    let device_client = device_client(args, log);
    let (controller, principal) = if let Some(path) = &settings.portos_token_file {
        let source = TokenSource::file(path);
        let token = source.access_token().map_err(|e| check::token_failure(&e))?;
        log.redact(&token);
        let principal = source.principal();
        (BlockingController::from_token_source(source, &device_client)?, principal)
    } else {
        let home = home(args)?;
        let controller = BlockingController::from_link(&home, &device_client)?;
        (controller, FileGrantStore::new(&home).load().ok().flatten().and_then(|g| g.principal()))
    };
    if let Some(p) = &principal {
        log.redact_id(p);
    }
    Ok((controller, principal))
}

/// The messenger to the endpoint the settings name.
fn messenger(args: &Args, settings: &Settings, log: &Log) -> Result<EndpointMessenger, Failure> {
    let signed_in = portos_controller(args, settings, log)?;
    endpoint_messenger(settings, log, signed_in)
}

fn endpoint_messenger(
    settings: &Settings,
    log: &Log,
    (controller, principal): (BlockingController, Option<String>),
) -> Result<EndpointMessenger, Failure> {
    let endpoint = settings.endpoint.as_deref().ok_or_else(|| Failure::usage("--robot portos needs --endpoint <id>"))?;
    // Short IDs (`me/ep/...`, a bare UUID) are the signed-in principal's.
    let endpoint = full_id(endpoint, IdKind::Endpoint, principal.as_deref()).map_err(Failure::usage)?;
    log.redact_id(&endpoint);
    let route = settings.route.as_deref().map(|r| full_id(r, IdKind::Route, principal.as_deref())).transpose().map_err(Failure::usage)?;
    if let Some(r) = &route {
        log.redact_id(r);
    }
    Ok(EndpointMessenger::new(controller, endpoint, route))
}

/// The ChatGPT sign-in, read locally: a missing file is left to the call (it finds it as Codex
/// does), an expired token ends the run now.
fn chatgpt_ready(settings: &Settings, log: &Log) -> Result<(), Failure> {
    let Some(path) = check::codex_auth_path(settings.codex_auth.as_deref()).filter(|p| p.exists()) else {
        return Ok(());
    };
    let sign_in = check::read_chatgpt(&path)?;
    log.redact(&sign_in.access_token);
    if let Some(account) = &sign_in.account_id {
        log.redact(account);
    }
    sign_in.valid_at(portos_cloud::unix_now())
}

/// The camera's PIN from the file `SKYDIVE_ROBOROCK_PIN_FILE` (or `pin_file`) names.
fn read_pin(path: Option<&Path>) -> Result<Option<String>, Failure> {
    let Some(path) = path else { return Ok(None) };
    let text = std::fs::read_to_string(path)
        .map_err(|e| Failure::invalid_config("PIN_FILE_UNREADABLE", format!("cannot read the PIN file {}: {e}", path.display())))?;
    let pin = text.trim();
    if pin.is_empty() {
        return Err(Failure::invalid_config("PIN_FILE_INVALID", format!("the PIN file {} is empty", path.display())));
    }
    Ok(Some(pin.to_owned()))
}

/// Asks on the terminal; anything but `y` or `yes` is no.
fn ask(question: &str) -> bool {
    use std::io::Write as _;
    eprint!("{question}");
    let _ = std::io::stderr().flush();
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer).is_ok() && matches!(answer.trim().to_ascii_lowercase().as_str(), "y" | "yes")
}

/// `--test-server`: only a server on this computer: an `http` or `https` URL whose host is
/// `localhost`, an address in 127.0.0.0/8 or `[::1]`, with no user part.
fn test_server(url: &str) -> Result<&str, String> {
    let refused = || format!("--test-server takes a server on this computer, not {url}");
    let rest = url.strip_prefix("http://").or_else(|| url.strip_prefix("https://")).ok_or_else(refused)?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    if authority.contains('@') {
        return Err(refused());
    }
    let host = match authority.strip_prefix('[') {
        Some(v6) => v6.split_once(']').map(|(h, _)| h).ok_or_else(refused)?,
        None => authority.split(':').next().unwrap_or_default(),
    };
    let loopback = host.eq_ignore_ascii_case("localhost") || host.parse::<std::net::IpAddr>().is_ok_and(|ip| ip.is_loopback());
    if loopback { Ok(url) } else { Err(refused()) }
}

/// Remote control and the camera of the robot behind `--endpoint`, through Port OS Cloud. A
/// sign-in that goes away later stops the run (`stop`).
fn start_portos(
    settings: &Settings,
    log: &Log,
    signed_in: (BlockingController, Option<String>),
    pin: Option<String>,
    stop: &Stop,
) -> Result<(PortOsRig, Arc<EndpointMessenger>), Failure> {
    let messenger = Arc::new(endpoint_messenger(settings, log, signed_in)?);
    {
        let stop = stop.clone();
        messenger.on_signed_out(move || stop.stop());
    }
    let remote_control = match messenger.read_remote_control() {
        Ok(Some(rc)) => rc,
        Ok(None) => {
            log.warn("bounds", "the robot's remote-control bounds are unknown; using the defaults");
            Bounds::default().into()
        }
        Err(e) if is_sign_in_error(&e) => return Err(e.into()),
        Err(e) => {
            log.warn("bounds", &format!("cannot read the robot's endpoint ({e}); using the default bounds"));
            Bounds::default().into()
        }
    };

    // No trickle ICE: the offer must already carry the public address the robot can reach.
    let host = skydive_rtc::stun::default_route_addr().ok_or_else(|| Failure::robot_unavailable("no network route for the camera"))?;
    let servers: Vec<SocketAddr> = settings
        .stun
        .iter()
        .filter_map(|s| s.to_socket_addrs().map_err(|e| log.warn("stun", &format!("STUN server {s}: {e}"))).ok())
        .flatten()
        .filter(SocketAddr::is_ipv4)
        .collect();
    let path = UdpPath::bind_with_stun(host, &servers, Duration::from_secs(2))
        .map_err(|e| Failure::robot_unavailable(format!("camera socket: {e}")))?;
    if path.reflexive_addr().is_none() {
        log.warn("stun", "no STUN answer; the robot may not reach the camera");
    }
    let opts = CameraOptions { pin, ..CameraOptions::default() };
    log.say("state", "starting remote control and the robot's camera ...");
    let dyn_messenger: Arc<dyn skydive_roborock::portos::Messenger> = messenger.clone();
    let rig = PortOsRig::start(dyn_messenger, remote_control, Box::new(path), &opts)
        .map_err(|e| signed_out(Some(&messenger)).unwrap_or_else(|| e.into()))?;
    Ok((rig, messenger))
}

/// `measure`: settles which robot (`--robot` after `measure`, else the run's: the flag before it,
/// `--config`, then `sim`; the two flags must agree), installs the Ctrl-C stop hook and runs the
/// check.
fn measure_main(args: &Args, settings: &Settings, log: &Log, m: &MeasureArgs<'_>) -> Result<(), Failure> {
    refuse_old_pin_env()?;
    let robot = match (args.robot, m.robot) {
        (Some(a), Some(b)) if a != b => {
            return Err(Failure::usage(format!("--robot {a:?} before measure and --robot {b:?} after it disagree; give it once")));
        }
        (_, Some(b)) => b,
        (_, None) => settings.robot,
    };
    let stop = Stop::new();
    let last_stop = LastStop::default();
    watch_ctrl_c(&stop, &last_stop, log);
    let options = measure::Options { idle: Duration::from_secs(m.idle_secs), threshold: m.threshold, stop, ..measure::Options::default() };
    measure_command(args, settings, log, robot, m, &options, &last_stop)
}

/// `measure`'s own arguments.
struct MeasureArgs<'a> {
    check: &'a str,
    robot: Option<RobotKind>,
    out: Option<&'a Path>,
    idle_secs: u64,
    threshold: f64,
}

/// `skydive-roborock measure <check>`: runs the check on the simulator, or (when the owner asks) the
/// robot behind `--endpoint`, and prints the JSON report or writes it to `out`, redacted as the log
/// is. A failed check still reports what it measured, then fails (`MEASURE_FAILED`, exit 1); a
/// check stopped by Ctrl-C reports and succeeds. A sign-in that went away exits with its own code
/// (11 or 12) and a message that may have reached the robot unanswered with 6, as a run does
/// ([`measure::Outcome::verdict`]).
fn measure_command(
    args: &Args,
    settings: &Settings,
    log: &Log,
    robot: RobotKind,
    m: &MeasureArgs<'_>,
    options: &measure::Options,
    last_stop: &LastStop,
) -> Result<(), Failure> {
    let check = measure::Check::parse(m.check).map_err(Failure::usage)?;
    let unwritable = |path: &Path, e: std::io::Error| Failure::other("REPORT_UNWRITABLE", format!("cannot write {}: {e}", path.display()));
    // The report's file first: a path that cannot be written is found before the robot moves.
    let mut file = m.out.map(|path| std::fs::File::create(path).map_err(|e| unwritable(path, e))).transpose()?;
    let mut messenger = None;
    let outcome = match robot {
        RobotKind::Sim => {
            let sim = LocalSim::start(World::demo(), Bounds::default());
            last_stop.arm_robot(Arc::clone(&sim) as _);
            let pose = Arc::clone(&sim);
            let rig = measure::Rig {
                robot: Arc::clone(&sim) as _,
                camera: Arc::clone(&sim) as _,
                pose: Some(Arc::new(move || pose.pose())),
                label: "sim".into(),
            };
            let outcome = measure::run(check, &rig, options);
            sim.shutdown();
            outcome
        }
        RobotKind::Portos => {
            let (signed_in, pin) = portos_preflight(args, settings, log)?;
            log.warn("measure", "measuring on the real robot: it will drive");
            let (rig, endpoint) = start_portos(settings, log, signed_in, pin, &options.stop)?;
            messenger = Some(endpoint);
            last_stop.arm_portos(&rig.robot);
            let parts = rig.parts();
            let measured = measure::Rig { robot: parts.robot, camera: parts.camera, pose: None, label: "portos".into() };
            let outcome = measure::run(check, &measured, options);
            rig.stop();
            outcome
        }
    };
    // Port OS errors in `messages` may name an ID, the token or the PIN: the report is redacted.
    let report = log.redacted(outcome.report.clone());
    let pretty = || serde_json::to_string_pretty(&report).unwrap_or_else(|_| report.to_string());
    match (&mut file, m.out) {
        (Some(f), Some(path)) => {
            use std::io::Write as _;
            f.write_all(format!("{}\n", pretty()).as_bytes()).map_err(|e| unwritable(path, e))?;
        }
        _ => match log.format() {
            LogFormat::Text => println!("{}", pretty()),
            // One JSON object a line on stdout, as every other line of a JSON log.
            LogFormat::Json => log.line("info", "measure", json!({ "report": report })),
        },
    }
    // A sign-in that went away stopped the check (or failed it): that is why it ended.
    if let Some(f) = signed_out(messenger.as_deref()) {
        return Err(f);
    }
    outcome.verdict(check)
}

fn drive_by_script(args: &Args, app: &App, stop: &Stop) -> Result<(), Failure> {
    let text = match &args.script {
        Some(path) => std::fs::read_to_string(path).map_err(|e| Failure::usage(format!("cannot read {}: {e}", path.display())))?,
        None => script::DEMO.to_owned(),
    };
    let steps = script::parse(&text).map_err(Failure::usage)?;
    script::run(app, &steps, || stop.is_stopped());
    // Let the last move finish before stopping.
    wait_for(stop, Duration::from_secs(10), || app.controls().status().running.is_none());
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn drive_by_model(
    args: &Args,
    settings: &Settings,
    log: &Log,
    app: &App,
    surface: skydive::Surface,
    recorder: Option<&Recorder>,
    rig: &Rig,
    stop: &Stop,
    extra: CallParts<'_>,
) -> Result<Ended, Failure> {
    let CallParts { store, mut hearing, view } = extra;
    let instructions = match settings.instructions.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).map_err(|e| Failure::usage(format!("cannot read {path}: {e}")))?,
        None => settings.instructions.clone(),
    };
    let mut builder = Config::builder().surface(surface).input(app.input()).instructions(format!("{}\n\n{instructions}", app.guide()));
    if let Some(path) = &settings.codex_auth {
        builder = builder.credentials(Credentials::CodexFile(path.clone()));
    }
    if let Some(url) = &args.test_server {
        builder = builder.credentials(Credentials::Fake).endpoint(test_server(url).map_err(Failure::usage)?).loopback();
    }
    if let Some(store) = store {
        builder = builder.store(store);
    }
    if let Some(rec) = recorder {
        builder = builder.on_sent(rec.sent_tap());
    }
    if let Some(samples) = hearing.as_mut().and_then(|h| h.samples.take()) {
        builder = builder.audio_in(samples);
    }
    let config = builder.build()?;
    if let Some(h) = &mut hearing {
        h.open_mic(log)?;
        h.start()?;
    }
    log.say("state", "connecting to the model ...");
    let mut call = skydive::start(config)?;
    // An unreadable store was told at the start.
    if let Some(notice) = call.notice().filter(|n| *n != skydive::StoreNotice::Unreadable) {
        log.say("session", sessions::notice_line(notice));
    }
    log.say("state", "the call is open: the model is driving (Ctrl-C to stop)");
    let mut reaction_ms = None;
    let mut events = Vec::new();
    let mut last_row = Instant::now();
    while !stop.is_stopped() && !call.is_finished() {
        events.clear();
        call.poll_events(&mut events);
        for e in &events {
            if let Event::Closed { reason } = e {
                log.say("call", &format!("the call ended: {reason}"));
            }
        }
        if last_row.elapsed() >= Duration::from_secs(1) {
            last_row = Instant::now();
            let s = call.status();
            let t = s.timing;
            reaction_ms = t.reaction_ms.or(reaction_ms);
            // A round trip is a few hundred milliseconds at most: clamped and non-negative.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let camera_rtt = rig.camera().stats().rtt_ms.map(|ms| ms.clamp(0.0, 1e9).round() as u64);
            let row = json!({ "reaction_ms": t.reaction_ms, "agent_ms": t.agent_ms, "action_ms": t.action_ms, "network_ms": t.network_ms,
                "model_ms": t.model_ms, "camera_rtt_ms": camera_rtt, "actions": s.actions, "clicks": s.clicks });
            app.timeline().row("call", row.clone());
            let st = app.controls().status();
            log.numbers("status", row, || {
                format!(
                    "{} · actions {} · reaction {} (model ~{}, network {}, ours {})",
                    skydive_roborock::status_line(&st),
                    s.actions,
                    show(t.reaction_ms),
                    show(t.model_ms),
                    show(t.network_ms),
                    show(t.action_ms)
                )
            });
            if let Some(v) = view {
                v.set_status(format!("{} · actions {} · reaction {}", skydive_roborock::status_line(&st), s.actions, show(t.reaction_ms)));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    // Stopped or hung up: the robot halts now, not after the call has wound down.
    app.halt();
    let report = call.end();
    log.say(
        "call",
        &format!(
            "call ended ({}): {} actions, {} pictures sent",
            report.reason.as_deref().unwrap_or("closed"),
            report.actions,
            report.frames_sent
        ),
    );
    Ok(Ended { reason: report.reason.unwrap_or_else(|| "closed".into()), reaction_ms })
}

fn show(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".into(), |ms| format!("{ms} ms"))
}

/// Polls `done` until it holds, the deadline passes, or `stop` is set.
fn wait_for(stop: &Stop, limit: Duration, done: impl Fn() -> bool) -> Option<()> {
    let deadline = Instant::now() + limit;
    while Instant::now() < deadline && !stop.is_stopped() {
        if done() {
            return Some(());
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    done().then_some(())
}

/// How long a second Ctrl-C waits for the robot to take its stop before the process exits.
const LAST_STOP: Duration = Duration::from_secs(1);

/// Ctrl-C (or `SIGTERM`, as `docker stop` sends) sets `stop` the first time; a second one sends the
/// robot `stop-session` (waiting at most [`LAST_STOP`]) and ends the process.
fn watch_ctrl_c(stop: &Stop, last_stop: &LastStop, log: &Log) {
    let stop = stop.clone();
    let last_stop = last_stop.clone();
    let log = log.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async {
            if interrupted().await {
                log.say("state", "stopping: the robot halts, then remote control off and camera off (Ctrl-C again to quit now)");
                stop.stop();
            }
            if interrupted().await {
                if let Some(halt) = last_stop.halt() {
                    match stop_within(move || halt(), LAST_STOP) {
                        Some(Ok(())) => {}
                        Some(Err(e)) => log.warn("state", &format!("the robot did not take the stop: {e}")),
                        None => log.warn("state", &format!("the robot did not answer the stop within {} s", LAST_STOP.as_secs())),
                    }
                }
                std::process::exit(130);
            }
        });
    });
}

/// The next Ctrl-C or `SIGTERM`; false when neither can be watched.
async fn interrupted() -> bool {
    #[cfg(unix)]
    {
        use tokio::signal::unix::{SignalKind, signal};
        let Ok(mut term) = signal(SignalKind::terminate()) else {
            return tokio::signal::ctrl_c().await.is_ok();
        };
        tokio::select! {
            r = tokio::signal::ctrl_c() => r.is_ok(),
            r = term.recv() => r.is_some(),
        }
    }
    #[cfg(not(unix))]
    {
        tokio::signal::ctrl_c().await.is_ok()
    }
}

#[cfg(test)]
mod tests {
    use clap::Parser as _;

    use super::{Args, Hear, Hearing, check_hearing, mic_opened_line, mic_state_line, test_server};

    fn args(extra: &[&str]) -> Args {
        Args::try_parse_from(std::iter::once("skydive-roborock").chain(extra.iter().copied())).unwrap_or_else(|e| unreachable!("{e}"))
    }

    #[test]
    fn the_model_hears_the_robot_and_the_owner_by_default_and_any_list_given() {
        assert_eq!(args(&[]).hear, [Hear::Robot, Hear::Owner]);
        assert_eq!(args(&["--hear", "robot,ours"]).hear, [Hear::Robot, Hear::Ours]);
        assert_eq!(args(&["--robot-mic-gate", "4000"]).robot_mic_gate, Some(4000));
        assert_eq!(args(&[]).robot_mic_gate, None, "no gate unless asked");
        for bad in [&["--hear", "robot,cat"][..], &["--robot-mic-gate", "0"], &["--robot-mic-gate", "40000"], &["--owner-mic", "loud"]] {
            assert!(Args::try_parse_from(std::iter::once("skydive-roborock").chain(bad.iter().copied())).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn hearing_opens_only_the_sources_named_and_hold_needs_a_window() {
        // `--owner-mic off`: no microphone is opened in a test.
        let h = Hearing::new(&args(&["--hear", "robot,ours", "--owner-mic", "off", "--robot-mic-gate", "4000"]), None)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert!(h.robot.is_some() && h.ours.is_some() && h.owner.is_none());
        let h = Hearing::new(&args(&["--hear", "owner", "--owner-mic", "off"]), None).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(h.robot.is_none() && h.ours.is_none() && h.owner.is_none(), "the owner's microphone is off");
        let refused = Hearing::new(&args(&["--owner-mic", "hold"]), None).err();
        assert!(refused.is_some_and(|e| e.to_string().contains("--view") && e.exit == skydive_roborock::exit::USAGE));
    }

    #[test]
    fn the_owner_mic_defaults_off_with_a_test_server_and_bad_flags_are_refused_up_front() {
        use skydive_roborock::mic::OwnerMic;
        assert_eq!(args(&["--test-server", "http://127.0.0.1:1"]).owner_mic(), OwnerMic::Off, "a test never opens the microphone");
        let default = if cfg!(windows) { OwnerMic::On } else { OwnerMic::Off };
        assert_eq!(args(&[]).owner_mic(), default);
        assert_eq!(args(&["--owner-mic", "hold"]).owner_mic(), OwnerMic::Hold);
        assert!(check_hearing(&args(&["--owner-mic", "hold"])).is_err_and(|e| e.to_string().contains("--view")));
        assert_eq!(check_hearing(&args(&["--owner-mic", "hold", "--no-agent"])), Ok(()), "no call, nothing heard");
        assert_eq!(check_hearing(&args(&["--owner-mic", "off"])), Ok(()));
        let on = check_hearing(&args(&["--owner-mic", "on"]));
        assert_eq!(on.is_ok(), cfg!(windows), "{on:?}");
    }

    #[test]
    fn the_owner_is_told_about_their_microphone() {
        use skydive::MicState;
        assert!(mic_opened_line(skydive_roborock::mic::OwnerMic::On).contains("--owner-mic off"));
        assert!(mic_opened_line(skydive_roborock::mic::OwnerMic::Hold).contains("hold Space"));
        assert_eq!(mic_state_line(&MicState::Reopening), None);
        for (state, needle) in [
            (MicState::Lost(Some("access denied".into())), "lost (access denied)"),
            (MicState::Absent, "no microphone"),
            (MicState::Stopped("codec".into()), "stopped (codec)"),
            (MicState::Live(Some("Headset".into())), "live: Headset"),
        ] {
            assert!(mic_state_line(&state).is_some_and(|l| l.contains(needle)), "{state:?}");
        }
    }

    #[test]
    fn the_test_server_must_be_on_this_computer() {
        for ok in ["http://127.0.0.1:8080/", "http://127.9.0.1:1", "http://localhost:1/x", "http://[::1]:9/", "https://LOCALHOST"] {
            assert_eq!(test_server(ok), Ok(ok), "{ok}");
        }
        for bad in [
            "http://localhost:1@example.com/",
            "http://user@127.0.0.1:1/",
            "http://example.com/http://127.0.0.1:1",
            "http://localhost.example.com:1/",
            "http://128.0.0.1:1/",
            "http://[::2]:1/",
            "ftp://127.0.0.1/",
            "127.0.0.1:1",
        ] {
            assert!(test_server(bad).is_err(), "{bad}");
        }
    }
}
