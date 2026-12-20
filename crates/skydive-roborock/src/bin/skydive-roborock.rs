//! `skydive-roborock`: the model drives a robot vacuum through its camera.
//!
//! ```text
//! skydive-roborock --robot sim --instructions "Find the red ball."     # the model drives the simulator
//! skydive-roborock --robot sim --no-agent --script moves.txt          # a script drives it instead
//! skydive-roborock --robot sim --record run1                          # also record into ./run1
//! ```
//!
//! Stop with Ctrl-C (or `--seconds`): no new move is sent, a running move finishes, remote
//! control ends and the camera disconnects. Nothing is written unless `--record` names a
//! directory.

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;
use std::time::{Duration, Instant};

use clap::{Parser, ValueEnum};
use serde_json::json;
use skydive::{Config, Credentials, Event, Size, Stop};
use skydive_roborock::app::{App, PANEL_GUIDE};
use skydive_roborock::recorder::Recorder;
use skydive_roborock::rtc::SimRig;
use skydive_roborock::timeline::Timeline;
use skydive_roborock::{Bounds, Panel, World, script};

/// The panel the model sees: a size the model is sent unscaled (`skydive::fitted` keeps it).
const PANEL: Size = Size::new(1024, 576);

#[derive(Clone, Copy, Debug, ValueEnum)]
enum RobotKind {
    /// The simulated room, with the camera over local WebRTC.
    Sim,
}

#[derive(Parser, Debug)]
#[command(name = "skydive-roborock", about = "The model drives a robot vacuum through its camera.")]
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
    /// The script for `--no-agent` (a built-in demo when not given).
    #[arg(long)]
    script: Option<PathBuf>,
    /// Stop after this many seconds.
    #[arg(long)]
    seconds: Option<u64>,
    /// Codex's auth.json, when not in the usual place.
    #[arg(long)]
    codex_auth: Option<PathBuf>,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("skydive-roborock: {e}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> Result<(), String> {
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

    // Start: the robot and its camera, the first picture, then the panel and the call.
    let RobotKind::Sim = args.robot;
    eprintln!("starting the simulated robot and its camera ...");
    let rig = SimRig::start(World::demo(), Bounds::default()).map_err(|e| e.to_string())?;
    if let Some(rec) = &recorder {
        let rec = Arc::clone(rec);
        rig.camera.on_packet(move |p| rec.packet(&p));
    }
    wait_for(&stop, Duration::from_secs(15), || rig.camera.frames_received() > 0).ok_or("no camera picture within 15 s")?;
    timeline.row("camera", json!({ "what": "first picture" }));

    let (surface, frames) = skydive::surface(PANEL);
    let app = App::start(rig.parts(), frames, Panel::new(PANEL.width, PANEL.height), Arc::clone(&timeline)).map_err(|e| e.to_string())?;

    let result = if args.no_agent {
        drive_by_script(args, &app, &stop)
    } else {
        drive_by_model(args, &app, surface, recorder.as_deref(), &rig, &stop)
    };

    // Stop: the call has ended; no new move, remote control off, camera off.
    app.stop();
    rig.stop();
    if let Some(rec) = &recorder {
        rec.flush();
    }
    println!("{}", timeline.summary());
    result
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
    rig: &SimRig,
    stop: &Stop,
) -> Result<(), String> {
    let instructions = match args.instructions.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).map_err(|e| format!("cannot read {path}: {e}"))?,
        None => args.instructions.clone(),
    };
    let mut builder = Config::builder().surface(surface).input(app.input()).instructions(format!("{PANEL_GUIDE}\n\n{instructions}"));
    if let Some(path) = &args.codex_auth {
        builder = builder.credentials(Credentials::CodexFile(path.clone()));
    }
    if let Some(rec) = recorder {
        builder = builder.on_sent(rec.sent_tap());
    }
    let config = builder.build().map_err(|e| e.to_string())?;
    eprintln!("connecting to the model ...");
    let mut call = skydive::start(config).map_err(|e| e.to_string())?;
    eprintln!("the call is open: the model is driving (Ctrl-C to stop)");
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
            // A round trip is a few hundred milliseconds at most: clamped and non-negative.
            #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
            let camera_rtt = rig.camera.stats().rtt_ms.map(|ms| ms.clamp(0.0, 1e9).round() as u64);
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
    Ok(())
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

/// Ctrl-C sets `stop` (the first time); a second Ctrl-C ends the process.
fn watch_ctrl_c(stop: &Stop) {
    let stop = stop.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async {
            if tokio::signal::ctrl_c().await.is_ok() {
                eprintln!("stopping: no new move, then remote control off and camera off (Ctrl-C again to quit now)");
                stop.stop();
            }
            if tokio::signal::ctrl_c().await.is_ok() {
                std::process::exit(130);
            }
        });
    });
}
