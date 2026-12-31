//! `wifedive` runs an application, a game or desktop control.
//!
//! ```text
//! wifedive run --grid                                  # the model plays the grid game
//! wifedive run --grid --no-agent                       # a scripted walker plays it instead (no model)
//! wifedive run --desktop --no-agent                    # one capture of this desktop (Windows, Linux X11)
//! wifedive run --desktop --display-grant primary       # the model drives the primary monitor (Linux X11)
//! wifedive run --grid --session practice               # save the agent's session
//! wifedive run --race --seconds 60 --report race.json  # the click race, timed hit by hit
//! wifedive stream --endpoint-id <ID> --to <ADDRESS>    # a camera as HLS, for a Chromecast
//! wifedive check                                       # what this computer can run
//! wifedive test [--input] [--takeover]                 # live checks of this desktop
//! wifedive sessions [show <name> | rm <name> [--yes]]  # saved sessions
//! ```
//!
//! Nothing is written unless `--session` names a session (or `--new` makes one). Stop with
//! Ctrl-C, `SIGTERM` or `--seconds`. Exit codes: [`skydive_cli::exit`].

mod apps;
#[cfg(all(target_os = "macos", feature = "mac-computer"))]
mod computer;
mod grok;
mod stream;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, PoisonError};
use std::time::{Duration, Instant};

use clap::{ArgGroup, Args, Parser, Subcommand};
use skydive::sessions::{self, RunLine, Session};
use skydive::{Config, Credentials, Event, Frame, Frames, InputSink as _, Stop};
use skydive_cli::exit::Failure;
use skydive_cli::grid::{self, GridInput};
use skydive_cli::race::{self, Race, RaceInput};

/// The scripted walker's pace: a step, then this long before the next.
const STEP_PACE: Duration = Duration::from_millis(20);
/// The doors the scripted walker reaches before it stops (without `--seconds`).
const SCRIPT_DOORS: u64 = 3;
/// The click race's target sequence: fixed, so runs are compared on the same jumps.
const RACE_SEED: u64 = 0x5EED_2026;
/// How often the grid is drawn while a call takes pictures.
const DRAW_EVERY: Duration = Duration::from_millis(33);

#[derive(Parser, Debug)]
#[command(name = "wifedive", bin_name = "wifedive", version, about = "Run applications, the grid game, the click race or desktop control.")]
struct Cli {
    /// Where sessions are saved (or `SKYDIVE_STORE`); the platform's data folder otherwise.
    #[arg(long, global = true)]
    store: Option<PathBuf>,
    #[command(subcommand)]
    command: Command,
}

#[derive(Subcommand, Debug)]
enum Command {
    /// Open Grok voice settings or run a task through the installed Port OS droid.
    Grok(grok::Options),
    /// Local JSON-RPC computer-use session on macOS, scoped to explicit bundle IDs.
    #[cfg(all(target_os = "macos", feature = "mac-computer"))]
    ComputerUse {
        #[arg(long, required = true)]
        app_id: Vec<String>,
    },
    /// Operate an application, run a game, or drive the desktop.
    Run(Box<RunArgs>),
    /// Serve a camera's live picture as an HLS stream on this network, for a player such as a Chromecast.
    Stream(stream::StreamArgs),
    /// Say what this computer can run, and what this check does not cover yet.
    Check {
        #[arg(long)]
        json: bool,
    },
    /// Live checks of this desktop: displays, capture and (when allowed) real input and takeover.
    Test(TestArgs),
    /// List the saved sessions (or show or remove one).
    Sessions {
        #[command(subcommand)]
        action: Option<SessionsAction>,
    },
}

#[derive(Args, Debug)]
#[allow(clippy::struct_excessive_bools)] // command-line switches
#[command(group(ArgGroup::new("what").required(true).args(["grid", "race", "desktop", "application"])))]
struct RunArgs {
    /// Start a tabbed workspace. Requires --session-id or --new.
    #[arg(long, value_enum)]
    application: Option<apps::Tab>,
    /// Port OS endpoint for the starting device tab.
    #[arg(long, requires = "application", conflicts_with = "simulate")]
    endpoint_id: Option<String>,
    /// Local device fixtures, without Port OS.
    #[arg(long, requires = "application")]
    simulate: bool,
    /// Start a Ring gesture or sound once video arrives (e.g. nod, shake, pop, chirp).
    #[arg(long = "macro", requires = "application")]
    ring_macro: Option<String>,
    /// Save a Ring macro in this session, e.g. glance=left,pause,right.
    #[arg(long, requires = "application")]
    define_macro: Vec<String>,
    /// Follow a distinct colored target using bounded pan/tilt steps.
    #[arg(long, requires = "application", value_enum, conflicts_with = "ring_macro")]
    follow: Option<apps::Target>,
    /// Undo acknowledged Ring steps at normal exit.
    #[arg(long, requires = "application")]
    return_home: bool,
    /// Show the interactive panel (viewer build).
    #[arg(long, requires = "application")]
    view: bool,
    /// Write per-action and model latency samples in this session.
    #[arg(long, requires = "application")]
    timings: bool,
    /// Capture the panel and incoming audio immediately.
    #[arg(long, requires = "application")]
    record: bool,
    /// Save incoming Ring or Roborock audio to a local WAV and enable timings for this run.
    #[arg(long, requires = "application", conflicts_with = "no_record_voice")]
    record_voice: bool,
    /// Skip a scheduled voice recording on this run.
    #[arg(long, requires = "application")]
    no_record_voice: bool,
    /// Save an initial picture in session memories.
    #[arg(long, requires = "application")]
    snapshot: bool,
    /// The toy grid game, drawn in-process (every OS).
    #[arg(long)]
    grid: bool,
    /// The click race: click the blue square each time it jumps on a 16×16 board, timed hit by hit
    /// (a stand-in for the click trials' Grid race, drawn in-process).
    #[arg(long)]
    race: bool,
    /// `--race`: the board's size in pixels, width x height (even, 64 to 4096; default 512x512).
    #[arg(long, value_name = "WxH", value_parser = parse_size, requires = "race")]
    size: Option<skydive::Size>,
    /// How hard the model thinks before acting: minimal, low, medium, high or xhigh (the recorded
    /// app's, and the default).
    #[arg(long, visible_aliases=["thinking","reasoning-effort"], value_parser = parse_effort)]
    effort: Option<skydive::Effort>,
    /// Frames a second sent to the model, 5 to 120 (default 30): for measuring how the frame rate
    /// changes the model's reaction.
    #[arg(long, value_name = "N")]
    fps: Option<u32>,
    /// `--race`: write the run's measurements here as JSON (every reaction, and every engine stage).
    #[arg(long, value_name = "FILE", requires = "race")]
    report: Option<PathBuf>,
    /// `--race`, for measuring only: after each hit hold back the new picture or the click's result
    /// for a time drawn at random (the seed fixes the order), and report every hit's times.
    #[arg(long, value_name = "SEED", requires = "report", hide = true)]
    hold_test: Option<u64>,
    /// `--hold-test`: only these holds of the picture, in milliseconds (0 holds nothing), such as `0,5`.
    #[arg(long, value_name = "MS,...", value_delimiter = ',', value_parser = clap::value_parser!(u64).range(0..=1000), requires = "hold_test", hide = true)]
    hold_picture_ms: Vec<u64>,
    /// This computer's desktop (Windows, and Linux under X11, for now). On Linux the model drives
    /// the real mouse and keyboard only inside `--display-grant`, and stops whenever you use your own
    /// keyboard or mouse. On Windows only with `--no-agent` for now.
    #[arg(long)]
    desktop: bool,
    /// Linux, `--desktop` with the model: the one monitor it may drive, `primary` or
    /// `monitor:<name>` (the names `wifedive check` lists). Required there.
    #[arg(long, value_name = "primary|monitor:NAME")]
    display_grant: Option<String>,
    /// What the model should do: text, or @file to read it from a file.
    #[arg(long)]
    instructions: Option<String>,
    /// No model. `--grid`: a scripted walker plays (three doors, or `--seconds`). `--desktop`: one
    /// capture of the screen, reported; no input is sent.
    #[arg(long)]
    no_agent: bool,
    /// Stop after this many seconds.
    #[arg(long)]
    seconds: Option<u64>,
    /// Codex's auth.json, when not in the usual place.
    #[arg(long)]
    codex_auth: Option<PathBuf>,
    /// Start or continue the saved session with this name (lower-case letters, digits and `-`,
    /// up to 40). Without it nothing is saved.
    #[arg(long, visible_alias = "session-id")]
    session: Option<String>,
    /// Start a new session; refused if the name exists. Without `--session` it is named
    /// `run-YYYYMMDD-HHMM`.
    #[arg(long)]
    new: bool,
    /// Keep the session's tasks and notes and forget its conversation.
    #[arg(long)]
    fresh: bool,
    /// A test model server on this computer, with made-up credentials (for tests).
    #[arg(long, hide = true)]
    test_server: Option<String>,
}

#[derive(Args, Debug)]
struct TestArgs {
    /// Also send real input: a pointer move of a few pixels and back (and on Windows F24, a key no
    /// normal keyboard has, and the pointer to every display's corners). Keep your hands off the
    /// mouse and keyboard while it runs.
    #[arg(long)]
    input: bool,
    /// Also check the takeover: you press a key or move the mouse when asked. Implies `--input`.
    #[arg(long)]
    takeover: bool,
    /// How long the capture check takes pictures, in seconds.
    #[arg(long, default_value_t = 3, value_parser = clap::value_parser!(u64).range(1..=60))]
    seconds: u64,
    /// How long `--takeover` waits for you, in seconds.
    #[arg(long, default_value_t = 15, value_parser = clap::value_parser!(u64).range(1..=120))]
    wait: u64,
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

fn main() -> ExitCode {
    tracing_subscriber::fmt().with_env_filter(tracing_subscriber::EnvFilter::from_default_env()).with_writer(std::io::stderr).init();
    let cli = if cfg!(feature = "viewer")
        && std::env::args_os().len() == 1
        && (grok::default_app() || std::env::current_exe().is_ok_and(|p| p.ends_with("Wifedive")))
    {
        if grok::default_app() {
            Cli::parse_from(["wifedive", "grok"])
        } else {
            Cli::parse_from(["wifedive", "run", "--application", "notes", "--session-id", "workspace", "--no-agent", "--view"])
        }
    } else {
        Cli::parse()
    };
    let result = match &cli.command {
        Command::Grok(options) => match grok::run(options) {
            Ok(code) => return code,
            Err(error) => Err(error),
        },
        #[cfg(all(target_os = "macos", feature = "mac-computer"))]
        Command::ComputerUse { app_id } => computer::run(app_id),
        Command::Run(args) => run(cli.store.as_deref(), args),
        Command::Check { json } => {
            if *json {
                println!(
                    "{}",
                    serde_json::json!({"platform":os_name(),"version":env!("CARGO_PKG_VERSION"),"capabilities":{"applications":true,"viewer":cfg!(feature="viewer"),"computer_use":cfg!(all(target_os="macos",feature="mac-computer")),"desktop":DESKTOP_GUARDED}})
                );
            } else {
                check(cli.store.as_deref());
            }
            Ok(())
        }
        Command::Stream(args) => {
            let stop = Stop::new();
            watch_ctrl_c(&stop);
            stream::run(args, &|| stop.is_stopped())
        }
        Command::Test(args) => test_command(args),
        Command::Sessions { action } => sessions_command(cli.store.as_deref(), action.as_ref()),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(f) => {
            eprintln!("wifedive: {}", f.message());
            if std::env::var("SKYDIVE_ERROR_FORMAT").is_ok_and(|v| v == "json") {
                eprintln!("{}", f.json_line());
            }
            ExitCode::from(f.code())
        }
    }
}

/// This OS's name, as the refusal says it.
fn os_name() -> &'static str {
    match std::env::consts::OS {
        "linux" => "Linux",
        "macos" => "macOS",
        "windows" => "Windows",
        other => other,
    }
}

/// Whether this OS has a desktop add-on built in.
const DESKTOP_BUILT: bool = cfg!(any(windows, target_os = "linux"));
/// Whether this OS's add-on has the guarded live input the model needs (display grant, takeover,
/// revocation): Linux under X11.
const DESKTOP_GUARDED: bool = cfg!(target_os = "linux");

/// What the model is told when it drives the desktop.
#[cfg(target_os = "linux")]
const DESKTOP_INSTRUCTIONS: &str = "You see this computer's screen and can use its mouse and keyboard, on one monitor only. \
     The person can take over at any moment by using their own keyboard or mouse; then your input is refused \
     (USER_ACTIVE) until they have been still for a moment: wait and look again. Input outside the granted \
     monitor or into this program's own windows is refused too.";

/// How a run's driving ended, for the session's run log.
struct Ended {
    recording: Option<PathBuf>,
    reason: String,
    moves: u64,
    reaction_ms: Option<u64>,
}

fn run(store: Option<&Path>, args: &RunArgs) -> Result<(), Failure> {
    apps::validate(args)?;
    // Refused before anything is opened or written.
    if args.desktop && !DESKTOP_BUILT {
        return Err(Failure::platform_unsupported(os_name()));
    }
    let live_desktop = args.desktop && !args.no_agent;
    if live_desktop && !DESKTOP_GUARDED {
        return Err(Failure::desktop_policy_missing());
    }
    if args.display_grant.is_some() && !live_desktop {
        return Err(Failure::usage("--display-grant is only for `wifedive run --desktop` with the model"));
    }
    if live_desktop && args.display_grant.is_none() {
        return Err(Failure::display_grant_required(
            "`wifedive run --desktop` with the model needs --display-grant primary (or monitor:<name>): the one monitor it may drive",
        ));
    }
    if args.desktop {
        desktop_session()?;
    }
    let request =
        sessions::Request { session: args.session.clone(), new: args.new, fresh: args.fresh, store: store.map(Path::to_path_buf) };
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
            std::thread::sleep(Duration::from_secs(s)); // the run's length, not a wait for state
            stop.stop();
        });
    }
    let mut progress = apps::Progress::default();
    let result = if let Some(tab) = args.application {
        apps::run(tab, args, &stop, session.as_mut(), &mut progress)
    } else if args.grid {
        run_grid(args, &stop, session.as_mut())
    } else if args.race {
        run_race(args, &stop, session.as_mut())
    } else if args.no_agent {
        run_desktop()
    } else {
        run_desktop_live(args, &stop, session.as_mut())
    };
    if let Some(s) = session {
        let ended = result.as_ref().ok();
        let line = RunLine {
            start: started.0,
            seconds: started.1.elapsed().as_secs_f64(),
            end_reason: ended.map_or_else(|| "error".to_owned(), |e| e.reason.clone()),
            moves: ended.map_or(progress.moves, |e| e.moves),
            reaction_ms: ended.and_then(|e| e.reaction_ms),
            recording: ended.and_then(|e| e.recording.clone()).or(progress.recording),
        };
        match (s.finish(&line), &result) {
            (Err(e), Ok(_)) => return Err(e.into()),
            // The run's own failure decides the exit code; the lost run line is a warning.
            (Err(e), Err(_)) => eprintln!("wifedive: warning: the session's run log was not saved: {e}"),
            (Ok(()), _) => {}
        }
    }
    result.map(drop)
}

fn push(frames: &Frames, pixels: &[u8], seen: u64) {
    let (width, height) = (grid::SIZE.width, grid::SIZE.height);
    frames.push_seen(Frame::Rgba { width, height, stride: width as usize * 4, pixels }, Instant::now(), seen);
}

fn run_grid(args: &RunArgs, stop: &Stop, session: Option<&mut Session>) -> Result<Ended, Failure> {
    let world: grid::Shared = Arc::default();
    let (surface, frames) = skydive::surface(grid::SIZE);
    let snapshot = |world: &grid::Shared| world.lock().unwrap_or_else(PoisonError::into_inner).clone();
    if args.no_agent {
        // The walker drives the game through its input, as the model would.
        let mut input = GridInput::new(Arc::clone(&world));
        let mut pixels = Vec::new();
        let mut drawn = 0u64;
        while !stop.is_stopped() {
            let w = snapshot(&world);
            w.draw(&mut pixels);
            push(&frames, &pixels, w.seen);
            drawn += 1;
            if args.seconds.is_none() && w.doors >= SCRIPT_DOORS {
                break;
            }
            if let Some(d) = w.toward(w.door) {
                input.key(d.key(), true).map_err(|e| Failure::failed(e.0))?;
                input.key(d.key(), false).map_err(|e| Failure::failed(e.0))?;
            }
            std::thread::sleep(STEP_PACE); // the walker's pace
        }
        let w = snapshot(&world);
        println!("grid: {} steps, {} doors reached, {} pictures drawn", w.steps, w.doors, drawn);
        return Ok(Ended {
            recording: None,
            reason: if stop.is_stopped() { "user_stop" } else { "script_done" }.into(),
            moves: w.steps,
            reaction_ms: None,
        });
    }
    // The drawing thread: a picture every slot while the call takes them.
    let done = Arc::new(AtomicBool::new(false));
    let drawer = {
        let (world, done) = (Arc::clone(&world), Arc::clone(&done));
        std::thread::spawn(move || {
            let mut pixels = Vec::new();
            while !done.load(Ordering::Acquire) {
                if frames.wanted() {
                    let w = world.lock().unwrap_or_else(PoisonError::into_inner).clone();
                    w.draw(&mut pixels);
                    push(&frames, &pixels, w.seen);
                }
                std::thread::sleep(DRAW_EVERY); // the drawing pace
            }
        })
    };
    let builder = Config::builder().surface(surface).input(GridInput::new(Arc::clone(&world)));
    let result = call(args, builder, grid::INSTRUCTIONS, stop, session);
    done.store(true, Ordering::Release);
    let _ = drawer.join();
    let w = snapshot(&world);
    println!("grid: {} steps, {} doors reached", w.steps, w.doors);
    result.map(|end| Ended { recording: None, reason: end.reason, moves: w.steps, reaction_ms: end.reaction_ms })
}

/// `run --race`: the model plays the click race; each hit's reaction is timed, and `--report`
/// writes them with the engine's stage times.
fn run_race(args: &RunArgs, stop: &Stop, session: Option<&mut Session>) -> Result<Ended, Failure> {
    let size = args.size.unwrap_or(race::SIZE);
    if args.no_agent {
        return Err(Failure::usage("--race has no scripted player: it measures the model"));
    }
    let mut race = Race::new(size, RACE_SEED);
    if let Some(seed) = args.hold_test {
        let arms: Vec<race::Hold> = args.hold_picture_ms.iter().map(|&ms| race::Hold::picture_ms(ms)).collect();
        race.hold_test(seed, if arms.is_empty() { &race::Hold::ARMS } else { &arms });
    }
    let shared: race::Shared = Arc::new(std::sync::Mutex::new(race));
    let (surface, frames) = skydive::surface(size);
    let picture = surface.picture_size();
    let done = Arc::new(AtomicBool::new(false));
    let drawer = {
        let (shared, done, frames) = (Arc::clone(&shared), Arc::clone(&done), frames.clone());
        std::thread::spawn(move || {
            let mut pixels = Vec::new();
            while !done.load(Ordering::Acquire) {
                if frames.wanted() {
                    race::present(&shared, &frames, &mut pixels);
                }
                std::thread::sleep(DRAW_EVERY); // the drawing pace; a hit draws at once
            }
        })
    };
    let mut builder = Config::builder().surface(surface).input(RaceInput::new(Arc::clone(&shared), frames.clone()));
    if args.hold_test.is_some() {
        let shared = Arc::clone(&shared);
        builder = builder.on_sent(move |_, _| {
            shared.lock().unwrap_or_else(PoisonError::into_inner).picture_sent(frames.sent_seen(), race::wall_ms());
        });
    }
    let result = call(args, builder, race::INSTRUCTIONS, stop, session);
    done.store(true, Ordering::Release);
    let _ = drawer.join();
    let r = shared.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let spread = r.spread();
    match spread {
        Some(s) => println!(
            "race: {} hits, {} misses · reaction p10 {:.0} ms, p50 {:.0} ms, p90 {:.0} ms, mean {:.0} ms",
            r.hits, r.misses, s.p10, s.p50, s.p90, s.mean
        ),
        None => println!("race: {} hits, {} misses", r.hits, r.misses),
    }
    let end = result?;
    if let Some(path) = &args.report {
        let report = race_report(args, &r, picture, &end);
        let text = serde_json::to_string_pretty(&report).unwrap_or_default();
        std::fs::write(path, text).map_err(|e| Failure::failed(format!("cannot write {}: {e}", path.display())))?;
        eprintln!("race: the measurements are in {}", path.display());
    }
    Ok(Ended { recording: None, reason: end.reason, moves: r.hits + r.misses, reaction_ms: end.reaction_ms })
}

/// The race's measurements: the settings, every reaction, the engine's breakdown and stage times.
fn race_report(args: &RunArgs, r: &Race, picture: skydive::Size, end: &CallEnd) -> serde_json::Value {
    let ms = |d: Duration| (d.as_secs_f64() * 10_000.0).round() / 10.0;
    let spread = r.spread().map(|s| serde_json::json!({"count": s.count, "p10": s.p10, "p50": s.p50, "p90": s.p90, "mean": s.mean}));
    let timing = end.last.as_ref().map(|s| {
        let t = s.timing;
        serde_json::json!({"reaction_ms": t.reaction_ms, "agent_ms": t.agent_ms, "action_ms": t.action_ms,
            "network_ms": t.network_ms, "model_ms": t.model_ms, "samples": t.samples, "frames_sent": s.frames_sent,
            "frames_dropped": s.frames_dropped, "actions": s.actions, "clicks": s.clicks})
    });
    let stages: serde_json::Map<String, serde_json::Value> = end
        .last
        .iter()
        .flat_map(|s| &s.stages)
        .map(|st| {
            (
                st.name.clone(),
                serde_json::json!({"count": st.count, "p50_us": st.p50_us, "p90_us": st.p90_us, "p99_us": st.p99_us, "max_us": st.max_us}),
            )
        })
        .collect();
    serde_json::json!({
        "version": 1,
        "effort": args.effort.map_or("xhigh (recorded)", skydive::Effort::as_str),
        "fps": args.fps.unwrap_or(30),
        "board": {"width": r.size().width, "height": r.size().height, "cells": race::BOARD},
        "picture": {"width": picture.width, "height": picture.height},
        "end_reason": end.reason,
        "hits": r.hits,
        "misses": r.misses,
        "reaction_ms": spread,
        "held": args.hold_test.map(|seed| serde_json::json!({"seed": seed, "hits": r.held_hits().iter().map(|h| {
            let (held, wait) = h.hold.named();
            serde_json::json!({"held": held, "hold_ms": ms(wait), "pointer_at": h.pointer_at, "hit_at": h.hit_at,
                "shown_at": h.shown_at, "sent_at": h.sent_at, "done_at": h.done_at})
        }).collect::<Vec<_>>()})),
        "reactions": r.reactions.iter().map(|x| serde_json::json!([ms(x.shown_at), ms(x.took)])).collect::<Vec<_>>(),
        "timing": timing,
        "stages": stages,
    })
}

/// `WIDTHxHEIGHT`.
fn parse_size(text: &str) -> Result<skydive::Size, String> {
    let (w, h) = text.split_once(['x', 'X']).ok_or("expected WIDTHxHEIGHT, such as 512x512")?;
    let side = |s: &str| s.trim().parse::<u32>().map_err(|_| format!("{s:?} is not a whole number of pixels"));
    Ok(skydive::Size::new(side(w)?, side(h)?))
}

fn parse_effort(text: &str) -> Result<skydive::Effort, String> {
    skydive::Effort::named(text).ok_or_else(|| format!("{text:?} is not one of minimal, low, medium, high, xhigh"))
}

/// `run --desktop --no-agent`: one capture of the screen, reported; no input is sent.
fn run_desktop() -> Result<Ended, Failure> {
    let (size, picture) = capture_once()?;
    println!(
        "desktop: captured the screen into a {}x{} surface; the model would be sent {}x{}; no input was sent",
        size.width, size.height, picture.width, picture.height
    );
    Ok(Ended { recording: None, reason: "script_done".into(), moves: 0, reaction_ms: None })
}

/// The desktop's surface size and the picture size the model would be sent, from one capture.
#[cfg(windows)]
fn capture_once() -> Result<(skydive::Size, skydive::Size), Failure> {
    let desktop = skydive_windows::desktop(skydive::Size::new(1920, 1080))
        .map_err(|e| Failure::screen_capture_unavailable(format!("the screen cannot be captured: {e}")))?;
    Ok((desktop.surface.size(), desktop.surface.picture_size()))
}

/// The desktop's surface size and the picture size the model would be sent, from one capture of
/// the X11 screen. No input is opened.
#[cfg(target_os = "linux")]
fn capture_once() -> Result<(skydive::Size, skydive::Size), Failure> {
    let x11 = skydive_linux::session::resolve().map_err(session_failure)?;
    let desktop = skydive_linux::desktop_on(&x11, skydive::Size::new(1920, 1080)).map_err(|e| desktop_failure(&e))?;
    Ok((desktop.surface.size(), desktop.surface.picture_size()))
}

/// `run --desktop` with the model (Linux, X11): the model drives the real mouse and keyboard
/// through the guarded input: only on the granted monitor, never into this program's windows,
/// yielding to the person's own keyboard and mouse, and revoked when the run stops.
#[cfg(target_os = "linux")]
fn run_desktop_live(args: &RunArgs, stop: &Stop, session: Option<&mut Session>) -> Result<Ended, Failure> {
    let text = args.display_grant.as_deref().unwrap_or_default();
    let grant = skydive_linux::DisplaySelection::parse(text).map_err(|e| Failure::usage(format!("--display-grant: {}", e.message)))?;
    if grant == skydive_linux::DisplaySelection::Off {
        return Err(Failure::display_grant_required("--display-grant off grants no monitor: name primary or monitor:<name>"));
    }
    let x11 = skydive_linux::session::resolve().map_err(session_failure)?;
    let desktop = skydive_linux::desktop_on(&x11, skydive::Size::new(1920, 1080)).map_err(|e| desktop_failure(&e))?;
    let input = desktop.guarded_input(grant, stop.clone()).map_err(|e| {
        if e.kind() == std::io::ErrorKind::PermissionDenied { Failure::display_grant_required(e.to_string()) } else { desktop_failure(&e) }
    })?;
    if let Some((name, (x, y, w, h))) = input.granted() {
        eprintln!(
            "desktop: the model may drive monitor {name} ({w}x{h} at {x},{y}) on {}; use your own keyboard or mouse to take over, Ctrl-C to stop",
            x11.display
        );
    }
    let revoke = input.revoke_handle();
    let builder = Config::builder().surface(desktop.surface).input(input);
    let result = call(args, builder, DESKTOP_INSTRUCTIONS, stop, session);
    // The run is over: nothing more is sent, and whatever is held is let go.
    revoke.revoke();
    drop(desktop.capture);
    result.map(|end| Ended { recording: None, reason: end.reason, moves: 0, reaction_ms: end.reaction_ms })
}

#[cfg(not(target_os = "linux"))]
fn run_desktop_live(_args: &RunArgs, _stop: &Stop, _session: Option<&mut Session>) -> Result<Ended, Failure> {
    Err(Failure::desktop_policy_missing())
}

#[cfg(not(any(windows, target_os = "linux")))]
fn capture_once() -> Result<(skydive::Size, skydive::Size), Failure> {
    Err(Failure::platform_unsupported(os_name()))
}

/// Refuses a desktop session the add-on cannot capture before anything is opened or written: on
/// Linux, pure Wayland, no display at all, or a service with no interactive login.
#[cfg_attr(not(target_os = "linux"), allow(clippy::unnecessary_wraps))] // only Linux can refuse here
fn desktop_session() -> Result<(), Failure> {
    #[cfg(target_os = "linux")]
    skydive_linux::session::resolve().map_err(session_failure)?;
    Ok(())
}

/// Why there is no X11 display to bind to, as the typed failure.
#[cfg(target_os = "linux")]
fn session_failure(e: skydive_linux::session::SessionError) -> Failure {
    use skydive_linux::session::SessionErrorKind;
    match e.kind {
        SessionErrorKind::Wayland => Failure::display_unsupported(e.message),
        SessionErrorKind::NoDisplay => Failure::screen_capture_unavailable(e.message),
        SessionErrorKind::NoInteractiveSession => Failure::no_interactive_session(e.message),
    }
}

/// A Linux capture failure: an unsupported session (pure Wayland, a pixel format) is
/// `PLATFORM_UNSUPPORTED`; anything else (no display, the server refused) is
/// `SCREEN_CAPTURE_UNAVAILABLE`.
#[cfg(target_os = "linux")]
fn desktop_failure(e: &std::io::Error) -> Failure {
    if e.kind() == std::io::ErrorKind::Unsupported {
        Failure::display_unsupported(e.to_string())
    } else {
        Failure::screen_capture_unavailable(format!("the screen cannot be captured: {e}"))
    }
}

/// How a call with the model ended.
struct CallEnd {
    reason: String,
    /// The last reaction time the call reported.
    reaction_ms: Option<u64>,
    /// The call's last status before it ended: its timing and stage times.
    last: Option<skydive::Status>,
}

/// One call with the model until it ends or `stop`.
fn io_failure(e: std::io::Error) -> Failure {
    Failure::failed(e.to_string())
}
/// The text of `--instructions`, read from its file if it names one.
fn own_instructions(args: &RunArgs) -> Result<Option<String>, Failure> {
    let Some(text) = args.instructions.as_deref() else { return Ok(None) };
    Ok(Some(match text.strip_prefix('@') {
        Some(path) => std::fs::read_to_string(path).map_err(|e| Failure::usage(format!("cannot read {path}: {e}")))?,
        None => text.to_owned(),
    }))
}

fn connect(
    args: &RunArgs,
    mut builder: skydive::ConfigBuilder,
    instructions: String,
    session: Option<&mut Session>,
) -> Result<skydive::Call, Failure> {
    builder = builder.instructions(instructions);
    if let Some(path) = &args.codex_auth {
        builder = builder.credentials(Credentials::CodexFile(path.clone()));
    }
    if let Some(url) = &args.test_server {
        builder = builder.credentials(Credentials::Fake).endpoint(test_server(url)?).loopback();
    }
    if let Some(store) = session.and_then(Session::take_store) {
        builder = builder.store(store);
    }
    if let Some(effort) = args.effort {
        builder = builder.effort(effort);
    }
    if let Some(fps) = args.fps {
        builder = builder.frame_rate(fps);
    }
    let config = builder.build()?;
    eprintln!("connecting to the model ...");
    Ok(skydive::start(config)?)
}

fn call(
    args: &RunArgs,
    builder: skydive::ConfigBuilder,
    default_instructions: &str,
    stop: &Stop,
    session: Option<&mut Session>,
) -> Result<CallEnd, Failure> {
    let instructions = own_instructions(args)?.unwrap_or_else(|| default_instructions.to_owned());
    let mut call = connect(args, builder, instructions, session)?;
    // An unreadable store was told at the start.
    let told = |notice: Option<skydive::StoreNotice>| notice.filter(|n| *n != skydive::StoreNotice::Unreadable);
    let mut notice = told(call.notice());
    if let Some(n) = notice {
        eprintln!("{}", sessions::notice_line(n));
    }
    eprintln!("the call is open (Ctrl-C to stop)");
    let mut reaction_ms = None;
    let mut last = None;
    let mut events = Vec::new();
    let mut last_row = Instant::now();
    while !stop.is_stopped() && !call.is_finished() {
        events.clear();
        call.poll_events(&mut events);
        // The server may refuse the saved conversation a few seconds in: the call was made again.
        let now = told(call.notice());
        if now != notice {
            notice = now;
            if let Some(n) = now {
                eprintln!("{}", sessions::notice_line(n));
            }
        }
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
            eprintln!(
                "actions {} · reaction {} (model ~{}, network {}, ours {})",
                s.actions,
                show(t.reaction_ms),
                show(t.model_ms),
                show(t.network_ms),
                show(t.action_ms)
            );
            last = Some(s);
        }
        std::thread::sleep(Duration::from_millis(50)); // the status loop's poll interval
    }
    let report = call.end();
    eprintln!(
        "call ended ({}): {} actions, {} pictures sent",
        report.reason.as_deref().unwrap_or("closed"),
        report.actions,
        report.frames_sent
    );
    Ok(CallEnd { reason: report.reason.unwrap_or_else(|| "closed".into()), reaction_ms, last })
}

fn show(ms: Option<u64>) -> String {
    ms.map_or_else(|| "-".into(), |ms| format!("{ms} ms"))
}

/// `wifedive check`: what this computer can run. It reads; it writes nothing.
fn check(store: Option<&Path>) {
    println!("wifedive {} on {}", env!("CARGO_PKG_VERSION"), os_name());
    println!("  ✓ grid game (run --grid): built in");
    match desktop_check() {
        Ok(add_on) if DESKTOP_GUARDED => {
            println!("  ✓ desktop control (run --desktop): {add_on}");
            println!("    the model drives only the monitor --display-grant names, and stops when you use your keyboard or mouse");
        }
        Ok(add_on) => {
            println!("  ✓ desktop control (run --desktop): {add_on}; screen capture only (--no-agent)");
            println!("    for now: the model is refused until permission and activity checks are in front of it");
        }
        Err(why) => println!("  ✗ desktop control (run --desktop): {why}"),
    }
    let root = sessions::store_root(store);
    if root.is_dir() {
        let n = skydive::store::list(&root).len();
        println!("  ✓ session store: {} ({n} sessions)", root.display());
    } else {
        println!("  · session store: {} (not made yet: nothing is written without --session)", root.display());
    }
    println!("  · not checked yet: the ChatGPT sign-in (present and not expired) and STUN reachability");
}

/// The desktop add-on built in and, on Linux, the display it would capture; or why there is none.
#[cfg_attr(not(target_os = "linux"), allow(clippy::unnecessary_wraps))] // fixed per OS but Linux
fn desktop_check() -> Result<String, String> {
    #[cfg(windows)]
    return Ok("the Windows add-on is built in".to_owned());
    #[cfg(target_os = "linux")]
    return linux_desktop_check();
    #[cfg(not(any(windows, target_os = "linux")))]
    Err(format!("not available on {} yet", os_name()))
}

/// The display the Linux add-on would bind to and its monitors, or why there is none.
#[cfg(target_os = "linux")]
fn linux_desktop_check() -> Result<String, String> {
    let x11 = skydive_linux::session::resolve().map_err(|e| format!("the Linux add-on is built in, but {e}"))?;
    let monitors =
        skydive_linux::monitors(&x11).map_err(|e| format!("the Linux add-on is built in, but X11 display {}: {e}", x11.display))?;
    let names: Vec<String> =
        monitors.iter().map(|(name, primary)| if *primary { format!("{name} (primary)") } else { name.clone() }).collect();
    Ok(format!("the Linux add-on is built in (X11, display {}; monitors: {})", x11.display, names.join(", ")))
}

/// `wifedive test`: this OS's live checks, one line each, then the totals. Fails (exit 1) when
/// any check failed; skipped checks say which flag runs them.
fn test_command(args: &TestArgs) -> Result<(), Failure> {
    let opts = skydive::selftest::Options {
        capture_for: Duration::from_secs(args.seconds),
        input: args.input,
        takeover: args.takeover,
        person_within: Duration::from_secs(args.wait),
    };
    println!("wifedive test on {}", os_name());
    let checks = desktop_self_test(&opts);
    for c in &checks {
        println!("{c}");
    }
    let count = |v: skydive::selftest::Verdict| checks.iter().filter(|c| c.verdict == v).count();
    let (passed, failed, skipped) =
        (count(skydive::selftest::Verdict::Pass), count(skydive::selftest::Verdict::Fail), count(skydive::selftest::Verdict::Skip));
    println!("{passed} passed, {failed} failed, {skipped} skipped");
    if failed > 0 {
        let names: Vec<&str> = checks.iter().filter(|c| c.verdict == skydive::selftest::Verdict::Fail).map(|c| c.name.as_str()).collect();
        return Err(Failure::self_test_failed(&names));
    }
    Ok(())
}

/// This OS's desktop add-on's live checks.
fn desktop_self_test(opts: &skydive::selftest::Options) -> Vec<skydive::selftest::Check> {
    #[cfg(windows)]
    return skydive_windows::selftest::run(opts);
    #[cfg(target_os = "linux")]
    return skydive_linux::selftest::run(opts);
    #[cfg(target_os = "macos")]
    return skydive_macos::selftest::run(opts);
    #[cfg(not(any(windows, target_os = "linux", target_os = "macos")))]
    {
        let _ = opts;
        vec![skydive::selftest::Check::fail("desktop", format!("no desktop add-on for {}", os_name()))]
    }
}

/// `wifedive sessions [show <name> | rm <name> [--yes]]`.
fn sessions_command(store: Option<&Path>, action: Option<&SessionsAction>) -> Result<(), Failure> {
    let root = sessions::store_root(store);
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
fn test_server(url: &str) -> Result<&str, Failure> {
    let refused = || Failure::usage(format!("--test-server takes a server on this computer, not {url}"));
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

/// Ctrl-C (or `SIGTERM`) sets `stop` the first time; a second one ends the process.
fn watch_ctrl_c(stop: &Stop) {
    let stop = stop.clone();
    std::thread::spawn(move || {
        let Ok(rt) = tokio::runtime::Builder::new_current_thread().enable_all().build() else {
            return;
        };
        rt.block_on(async {
            if interrupted().await {
                eprintln!("stopping (Ctrl-C again to quit now)");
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
    use super::test_server;

    #[test]
    fn the_test_server_must_be_on_this_computer() {
        for ok in ["http://127.0.0.1:8080/", "http://localhost:1/x", "http://[::1]:9/"] {
            assert!(test_server(ok).is_ok(), "{ok}");
        }
        for bad in ["http://localhost:1@example.com/", "http://example.com/", "http://128.0.0.1:1/", "127.0.0.1:1"] {
            assert!(test_server(bad).is_err(), "{bad}");
        }
    }
}
