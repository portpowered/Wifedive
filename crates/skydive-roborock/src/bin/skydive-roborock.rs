//! `skydive-roborock`: the model drives a robot vacuum through its camera.
//!
//! ```text
//! skydive-roborock --robot sim --instructions "Find the red ball."     # the model drives the simulator
//! skydive-roborock --robot sim --no-agent --script moves.txt          # a script drives it instead
//! skydive-roborock --robot sim --record run1                          # also record into ./run1
//! skydive-roborock --robot portos --endpoint me/ep/<id>                # the owner's Roborock
//! skydive-roborock --robot sim --session kitchen-tour                 # save the agent's session
//! skydive-roborock sessions                                           # list saved sessions
//! skydive-roborock --robot portos --endpoint me/ep/<id> --hear robot   # the model hears the robot only
//! skydive-roborock --robot sim --view                                 # watch what the model sees
//! ```
//!
//! `--robot portos` drives the robot through Port OS Cloud with this computer's Port OS link
//! (`portos cloud link`; the home is `--portos-home`, `PORTOS_HOME` or the default). The camera's
//! PIN, when the robot asks for one, comes from `--pin` or `SKYDIVE_ROBOROCK_PIN`.
//!
//! Start: remote control, the camera session, the first picture, then the call. Stop with Ctrl-C,
//! `SIGTERM` or `--seconds`: the call ends, no new move is sent (a running move finishes),
//! remote control ends and the camera disconnects. Nothing is written unless `--record` names a
//! directory or `--session` names a session (see `skydive_roborock::sessions`).

use std::net::{SocketAddr, ToSocketAddrs};
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, Subcommand, ValueEnum};
use portos_cloud::controller::BlockingController;
use portos_cloud::{FileGrantStore, GrantStore as _};
use serde_json::json;
use skydive::{Config, Credentials, Event, Size, Stop};
use skydive_roborock::app::{App, PANEL_GUIDE, Parts};
use skydive_roborock::mic::{self, MicPump, OwnerFeed, OwnerMic, TalkKey};
use skydive_roborock::mixer::{self, HeardSpeaker, Mixer, SourceHandle};
use skydive_roborock::portos::{CameraOptions, EndpointMessenger, IdKind, PortOsRig, full_id};
use skydive_roborock::recorder::Recorder;
use skydive_roborock::rtc::{RtcCamera, SimRig};
use skydive_roborock::sessions::{self, RunLine};
use skydive_roborock::timeline::Timeline;
use skydive_roborock::view::View;
use skydive_roborock::{Bounds, Panel, World, script};
use skydive_rtc::UdpPath;

/// The panel the model sees: a size the model is sent unscaled (`skydive::fitted` keeps it).
const PANEL: Size = Size::new(1024, 576);

#[derive(Clone, Copy, Debug, ValueEnum)]
enum RobotKind {
    /// The simulated room, with the camera over local WebRTC.
    Sim,
    /// The owner's Roborock through Port OS Cloud (needs `--endpoint`).
    Portos,
}

// Command-line switches are bools by nature.
#[allow(clippy::struct_excessive_bools)]
#[derive(Parser, Debug)]
#[command(name = "skydive-roborock", version, about = "The model drives a robot vacuum through its camera.")]
struct Args {
    /// Which robot.
    #[arg(long, value_enum, default_value = "sim")]
    robot: RobotKind,
    /// What the model should do: text, or @file to read it from a file.
    #[arg(long, default_value = "Look around the room and drive to the red ball. Play Happy when you reach it.")]
    instructions: String,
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
    #[arg(long)]
    codex_auth: Option<PathBuf>,
    /// `--robot portos`: the robot's Port OS endpoint ID: `me/ep/...` as Port OS shows it, a UUID
    /// or the full `port1/principals/.../endpoints/...`.
    #[arg(long)]
    endpoint: Option<String>,
    /// `--robot portos`: one of the endpoint's routes, when Port OS should not pick.
    #[arg(long)]
    route: Option<String>,
    /// `--robot portos`: the camera's PIN (or `SKYDIVE_ROBOROCK_PIN`), when the robot asks for one.
    #[arg(long)]
    pin: Option<String>,
    /// `--robot portos`: STUN servers that tell the camera socket its public address.
    #[arg(long, default_value = "stun.l.google.com:19302")]
    stun: Vec<String>,
    /// `--robot portos`: the Port OS home holding this computer's link.
    #[arg(long)]
    portos_home: Option<PathBuf>,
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

/// Refuses hearing flags that cannot work, before anything starts.
fn check_hearing(args: &Args) -> Result<(), String> {
    if args.no_agent {
        return Ok(());
    }
    match args.owner_mic() {
        OwnerMic::Hold if !args.view => Err("--owner-mic hold needs --view: hold Space in its window to talk".into()),
        OwnerMic::On | OwnerMic::Hold if !cfg!(windows) => {
            Err("this computer's microphone opens only on Windows for now: use --owner-mic off".into())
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
    fn new(args: &Args, talk: Option<&TalkKey>) -> Result<Hearing, String> {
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

    /// Opens this computer's microphone when the model is to hear it, and tells the owner; its
    /// later losses and returns are told on stderr too.
    #[cfg_attr(not(windows), allow(clippy::unnecessary_wraps))] // only Windows can fail to open it
    fn open_mic(&mut self) -> Result<(), String> {
        let Some(feed) = &self.owner else {
            return Ok(());
        };
        #[cfg(windows)]
        {
            let feed = Arc::clone(feed);
            let mut first = true;
            let mic = skydive::microphone(
                move |block| feed.push(block),
                move |state| {
                    // The first live state was already told by the "is on" line.
                    let told = first && matches!(state, skydive::MicState::Live(_));
                    first = false;
                    if let Some(line) = mic_state_line(&state).filter(|_| !told) {
                        eprintln!("{line}");
                    }
                },
            )
            .map_err(|e| format!("this computer's microphone: {e}"))?;
            self.owner_mic = Some(mic);
        }
        #[cfg(not(windows))]
        let _ = feed;
        eprintln!("{}", mic_opened_line(self.mode));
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
    fn start(&self) -> Result<(), String> {
        self.mixer.start().map_err(|e| format!("the mixer thread: {e}"))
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
fn listen(args: &Args, rig: &Rig, view: Option<&View>) -> Result<(Option<Hearing>, Option<MicPump>), String> {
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
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let args = Args::parse();
    let view = (args.view && args.command.is_none()).then(|| View::new(args.owner_mic() == OwnerMic::Hold));
    match with_view(view.as_ref(), || run(&args, view.as_ref())) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("skydive-roborock: {e}");
            ExitCode::FAILURE
        }
    }
}

/// Runs `run`, with the `--view` window on this (the main) thread while it goes: macOS draws
/// windows only there. A window that cannot open, or is closed, leaves the run going.
fn with_view(view: Option<&View>, run: impl FnOnce() -> Result<(), String> + Send) -> Result<(), String> {
    let Some(view) = view else {
        return run();
    };
    std::thread::scope(|scope| {
        let running = scope.spawn(run);
        let shown = view.run_window(|| running.is_finished());
        if !running.is_finished() {
            let why = shown.err().unwrap_or_else(|| "the view window was closed".into());
            let talk = if view.hold() { " push-to-talk is off for the rest of the run: the model no longer hears you." } else { "" };
            eprintln!("warning: {why}; the run goes on without it.{talk}");
        }
        running.join().unwrap_or_else(|_| Err("the run panicked".into()))
    })
}

fn run(args: &Args, view: Option<&View>) -> Result<(), String> {
    if let Some(Command::Sessions { action }) = &args.command {
        return sessions_command(args, action.as_ref());
    }
    // Flags that cannot work are refused before the session or the robot starts.
    check_hearing(args)?;
    // The session first: one in use, or a store that cannot be written, is refused before the
    // robot starts.
    let request = sessions::Request { session: args.session.clone(), new: args.new, fresh: args.fresh, store: args.store.clone() };
    let mut session = sessions::open(&request, sessions::wall_now())?;
    if let Some(s) = &session {
        eprintln!("{}", s.banner());
        if let Some(notice) = s.notice() {
            eprintln!("{}", sessions::notice_line(notice));
        }
    }
    let started = (sessions::wall_now(), Instant::now());
    let stop = Stop::new();
    watch_ctrl_c(&stop);
    if let Some(s) = args.seconds {
        let stop = stop.clone();
        std::thread::spawn(move || {
            std::thread::sleep(Duration::from_secs(s));
            stop.stop();
        });
    }
    if let Some(dir) = &args.record {
        std::fs::create_dir_all(dir).map_err(|e| format!("cannot create {}: {e}", dir.display()))?;
    }
    let timeline = Arc::new(match &args.record {
        Some(dir) => Timeline::recording(dir).map_err(|e| format!("cannot record: {e}"))?,
        None => Timeline::memory(),
    });
    let recorder = match &args.record {
        Some(dir) => Some(Arc::new(Recorder::create(dir, Arc::clone(&timeline)).map_err(|e| format!("cannot record: {e}"))?)),
        None => None,
    };

    // Start: remote control and the camera, the first picture, then the panel and the call.
    let rig = match args.robot {
        RobotKind::Sim => {
            eprintln!("starting the simulated robot and its camera ...");
            Rig::Sim(SimRig::start(World::demo(), Bounds::default()).map_err(|e| e.to_string())?)
        }
        RobotKind::Portos => Rig::PortOs(start_portos(args)?),
    };
    if let Some(rec) = &recorder {
        let rec = Arc::clone(rec);
        rig.camera().on_packet(move |p| rec.packet(&p));
    }
    let (mut hearing, mut microphone) = listen(args, &rig, view).inspect_err(|_| rig.stop())?;
    let first = Duration::from_secs(30);
    if wait_for(&stop, first, || rig.camera().frames_received() > 0).is_none() {
        rig.stop();
        return Err(format!("no camera picture within {} s", first.as_secs()));
    }
    timeline.row("camera", json!({ "what": "first picture" }));

    let (surface, frames) = skydive::surface(PANEL);
    let parts = hearing.as_ref().map_or_else(|| rig.parts(), |h| h.parts(rig.parts()));
    let app = App::start(parts, frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline)).map_err(|e| {
        rig.stop();
        e.to_string()
    })?;
    if let Some(v) = view {
        let v = v.clone();
        app.on_frame(move |w, h, rgba| v.show(w, h, rgba));
    }

    let result = if args.no_agent {
        drive_by_script(args, &app, &stop)
            .map(|()| Ended { reason: if stop.is_stopped() { "user_stop" } else { "script_done" }.into(), reaction_ms: None })
    } else {
        let store = session.as_mut().and_then(sessions::Session::take_store);
        drive_by_model(args, &app, surface, recorder.as_deref(), &rig, &stop, CallParts { store, hearing: hearing.as_mut(), view })
    };

    // Stop: the call has ended; no new move, remote control off, camera off.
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
    println!("{}", timeline.summary());
    if let Some(s) = session {
        let ended = result.as_ref().ok();
        let line = RunLine {
            start: started.0,
            seconds: started.1.elapsed().as_secs_f64(),
            end_reason: ended.map_or_else(|| "error".to_owned(), |e| e.reason.clone()),
            moves: timeline.moves_answered(),
            reaction_ms: ended.and_then(|e| e.reaction_ms),
            recording: args.record.clone(),
        };
        s.finish(&line)?;
    }
    result.map(drop)
}

/// How a run's driving ended, for the session's run log.
struct Ended {
    reason: String,
    reaction_ms: Option<u64>,
}

/// `skydive-roborock sessions [show <name> | rm <name> [--yes]]`.
fn sessions_command(args: &Args, action: Option<&SessionsAction>) -> Result<(), String> {
    let root = sessions::store_root(args.store.as_deref());
    let out = match action {
        None => sessions::list(&root),
        Some(SessionsAction::Show { name }) => sessions::show(&root, name)?,
        Some(SessionsAction::Rm { name, yes }) => sessions::remove(&root, name, *yes, ask)?,
    };
    print!("{out}");
    Ok(())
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

/// Remote control and the camera of the robot behind `--endpoint`, through Port OS Cloud.
fn start_portos(args: &Args) -> Result<PortOsRig, String> {
    let endpoint = args.endpoint.clone().ok_or("--robot portos needs --endpoint <id>")?;
    let home = portos_config::Home::resolve(args.portos_home.clone())
        .map_err(|e| format!("the Port OS home {}: {}", e.path.display(), e.message))?;
    // A home holding only the link (as in the container) has no portos.toml: Port OS Cloud itself.
    let device_client = match portos_config::load_config(&home) {
        Ok(c) => c.device_client,
        Err(e) => {
            if home.config_file().exists() {
                eprintln!("warning: {}: {e}; using Port OS Cloud's defaults", home.config_file().display());
            }
            portos_config::model::DeviceClientSection::default()
        }
    };
    let controller = BlockingController::from_link(&home, &device_client).map_err(|e| e.to_string())?;
    // Short IDs (`me/ep/...`, a bare UUID) are the linked principal's.
    let principal = FileGrantStore::new(&home).load().ok().flatten().and_then(|g| g.principal());
    let endpoint = full_id(&endpoint, IdKind::Endpoint, principal.as_deref())?;
    let route = args.route.as_deref().map(|r| full_id(r, IdKind::Route, principal.as_deref())).transpose()?;
    let messenger = Arc::new(EndpointMessenger::new(controller, endpoint, route));
    let remote_control = messenger.remote_control().unwrap_or_else(|| {
        eprintln!("warning: the robot's remote-control bounds are unknown; using the defaults");
        Bounds::default().into()
    });

    // No trickle ICE: the offer must already carry the public address the robot can reach.
    let host = skydive_rtc::stun::default_route_addr().ok_or("no network route for the camera")?;
    let servers: Vec<SocketAddr> = args
        .stun
        .iter()
        .filter_map(|s| s.to_socket_addrs().map_err(|e| eprintln!("warning: STUN server {s}: {e}")).ok())
        .flatten()
        .filter(SocketAddr::is_ipv4)
        .collect();
    let path = UdpPath::bind_with_stun(host, &servers, Duration::from_secs(2)).map_err(|e| format!("camera socket: {e}"))?;
    if path.reflexive_addr().is_none() {
        eprintln!("warning: no STUN answer; the robot may not reach the camera");
    }
    let pin = args.pin.clone().or_else(|| std::env::var("SKYDIVE_ROBOROCK_PIN").ok().filter(|p| !p.is_empty()));
    let opts = CameraOptions { pin, ..CameraOptions::default() };
    eprintln!("starting remote control and the robot's camera ...");
    PortOsRig::start(messenger, remote_control, Box::new(path), &opts).map_err(|e| e.to_string())
}

fn drive_by_script(args: &Args, app: &App, stop: &Stop) -> Result<(), String> {
    let text = match &args.script {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("cannot read {}: {e}", path.display()))?,
        None => script::DEMO.to_owned(),
    };
    let steps = script::parse(&text)?;
    script::run(app, &steps, || stop.is_stopped());
    // Let the last move finish before stopping.
    wait_for(stop, Duration::from_secs(10), || app.controls().status().running.is_none());
    Ok(())
}

fn drive_by_model(
    args: &Args,
    app: &App,
    surface: skydive::Surface,
    recorder: Option<&Recorder>,
    rig: &Rig,
    stop: &Stop,
    extra: CallParts<'_>,
) -> Result<Ended, String> {
    let CallParts { store, mut hearing, view } = extra;
    let instructions = match args.instructions.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?,
        None => args.instructions.clone(),
    };
    let mut builder = Config::builder().surface(surface).input(app.input()).instructions(format!("{PANEL_GUIDE}\n\n{instructions}"));
    if let Some(path) = &args.codex_auth {
        builder = builder.credentials(Credentials::CodexFile(path.clone()));
    }
    if let Some(url) = &args.test_server {
        builder = builder.credentials(Credentials::Fake).endpoint(test_server(url)?).loopback();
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
    let config = builder.build().map_err(|e| e.to_string())?;
    if let Some(h) = &mut hearing {
        h.open_mic()?;
        h.start()?;
    }
    eprintln!("connecting to the model ...");
    let mut call = skydive::start(config).map_err(|e| e.to_string())?;
    // An unreadable store was told at the start.
    if let Some(notice) = call.notice().filter(|n| *n != skydive::StoreNotice::Unreadable) {
        eprintln!("{}", sessions::notice_line(notice));
    }
    eprintln!("the call is open: the model is driving (Ctrl-C to stop)");
    let mut reaction_ms = None;
    let mut events = Vec::new();
    let mut last_row = Instant::now();
    while !stop.is_stopped() && !call.is_finished() {
        events.clear();
        call.poll_events(&mut events);
        for e in &events {
            if let Event::Closed { reason } = e {
                eprintln!("the call ended: {reason}");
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
            app.timeline().row(
                "call",
                json!({ "reaction_ms": t.reaction_ms, "agent_ms": t.agent_ms, "action_ms": t.action_ms, "network_ms": t.network_ms,
                    "model_ms": t.model_ms, "camera_rtt_ms": camera_rtt, "actions": s.actions, "clicks": s.clicks }),
            );
            let st = app.controls().status();
            eprintln!(
                "{} · actions {} · reaction {} (model ~{}, network {}, ours {})",
                skydive_roborock::status_line(&st),
                s.actions,
                show(t.reaction_ms),
                show(t.model_ms),
                show(t.network_ms),
                show(t.action_ms)
            );
            if let Some(v) = view {
                v.set_status(format!("{} · actions {} · reaction {}", skydive_roborock::status_line(&st), s.actions, show(t.reaction_ms)));
            }
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    let report = call.end();
    eprintln!(
        "call ended ({}): {} actions, {} pictures sent",
        report.reason.as_deref().unwrap_or("closed"),
        report.actions,
        report.frames_sent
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

/// Ctrl-C (or `SIGTERM`, as `docker stop` sends) sets `stop` the first time; a second one ends the
/// process.
fn watch_ctrl_c(stop: &Stop) {
    let stop = stop.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async {
            if interrupted().await {
                eprintln!("stopping: no new move, then remote control off and camera off (Ctrl-C again to quit now)");
                stop.stop();
            }
            if interrupted().await {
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
        assert!(refused.is_some_and(|e| e.contains("--view")));
    }

    #[test]
    fn the_owner_mic_defaults_off_with_a_test_server_and_bad_flags_are_refused_up_front() {
        use skydive_roborock::mic::OwnerMic;
        assert_eq!(args(&["--test-server", "http://127.0.0.1:1"]).owner_mic(), OwnerMic::Off, "a test never opens the microphone");
        let default = if cfg!(windows) { OwnerMic::On } else { OwnerMic::Off };
        assert_eq!(args(&[]).owner_mic(), default);
        assert_eq!(args(&["--owner-mic", "hold"]).owner_mic(), OwnerMic::Hold);
        assert!(check_hearing(&args(&["--owner-mic", "hold"])).is_err_and(|e| e.contains("--view")));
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
