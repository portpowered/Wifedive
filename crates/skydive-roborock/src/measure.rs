//! `skydive-roborock measure <check>`: scripted checks of how the robot behaves (spec 8.1).
//!
//! The robot reports no position, so the camera is the measuring tool: the difference between
//! consecutive pictures says when it starts and stops moving, and a picture against one taken before
//! says whether it came back. Each check drives the robot through the [`Robot`] interface (or the
//! move-line [`Controls`], for the checks about lines) and returns a JSON report with the camera
//! differences and the message times. Nothing is written here: the caller prints it or saves it where
//! the user said.
//!
//! The checks send real moves, so they are run on the real robot only by its owner. Tests run them on
//! the simulator.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant, UNIX_EPOCH};

use serde_json::{Value, json};
use skydive_sim::Pose;

use crate::controls::{Controls, MoveRecord};
use crate::exit::Failure;
use crate::robot::{Camera, MoveCmd, Robot, RobotError};
use crate::sessions::wall_now;

/// One check of spec 8.1.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Check {
    /// A 1 s move from standing: the time from send to the first changed picture.
    Start,
    /// A 3 s move stopped after 1 s: the time from Stop to the last changed picture.
    Stop,
    /// A 3 s forward, then a turn after 1 s.
    Takeover,
    /// The same 0.1 m forward as 500, 250 and 100 ms moves.
    ShortMoves,
    /// `L360`, and `L90` four times: the last picture against the first.
    Turn,
    /// A 0.6 m square: the last picture against the first.
    Square,
    /// `F0.6 F0.6 F0.6`: no still pictures between the moves.
    Chain,
    /// A move, a still pause, a move: the second runs without `start-session`.
    Idle,
    /// Go home from a metre off the dock: the vacuum reports docked.
    Home,
}

impl Check {
    /// Every check, with the name it is run by.
    pub const ALL: [(&'static str, Check); 9] = [
        ("start", Check::Start),
        ("stop", Check::Stop),
        ("takeover", Check::Takeover),
        ("short-moves", Check::ShortMoves),
        ("turn", Check::Turn),
        ("square", Check::Square),
        ("chain", Check::Chain),
        ("idle", Check::Idle),
        ("home", Check::Home),
    ];

    /// The check named `name`.
    ///
    /// # Errors
    /// The name is none of the checks; the message lists them.
    pub fn parse(name: &str) -> Result<Check, String> {
        Check::ALL.iter().find(|(n, _)| *n == name).map(|(_, c)| *c).ok_or_else(|| {
            let names: Vec<&str> = Check::ALL.iter().map(|(n, _)| *n).collect();
            format!("no check named {name:?}; the checks are {}", names.join(", "))
        })
    }

    /// The name the check is run by.
    #[must_use]
    pub fn name(self) -> &'static str {
        Check::ALL.iter().find(|(_, c)| *c == self).map_or("?", |(n, _)| *n)
    }
}

/// Where the robot's position can be read from (the simulator has it; the real robot does not).
pub type PoseFn = Arc<dyn Fn() -> Pose + Send + Sync>;

/// What a check drives and watches.
pub struct Rig {
    pub robot: Arc<dyn Robot>,
    pub camera: Arc<dyn Camera>,
    /// The robot's true pose, when known: added to the report next to what the pictures say.
    pub pose: Option<PoseFn>,
    /// What the report calls the robot.
    pub label: String,
}

/// How a check is run.
#[derive(Clone, Debug)]
pub struct Options {
    /// The still pause of the idle check (the robot drops remote control after about 30 s).
    pub idle: Duration,
    /// The share of changed pixels, in percent (see [`frame_diff`]), above which two pictures differ.
    pub threshold: f64,
    /// The longest Go home may take before the check gives up.
    pub home_deadline: Duration,
    /// The durations the short-moves check sends, in order, each about 10 cm at the speed that takes.
    pub short_ms: Vec<u32>,
    /// Set from another thread (Ctrl-C, `SIGTERM`) to end the check early: the robot is halted and
    /// the report so far is returned, marked stopped.
    pub stop: skydive::Stop,
}

/// The picture threshold when `--threshold` is not given: the simulator's picture is still to the
/// pixel, while the real camera's standing pictures differ by up to about 1 % (its moving ones by
/// 15 % and more).
#[must_use]
pub fn default_threshold(robot: crate::config::RobotKind) -> f64 {
    match robot {
        crate::config::RobotKind::Sim => 0.05,
        crate::config::RobotKind::Portos => 2.0,
    }
}

impl Default for Options {
    fn default() -> Self {
        Options {
            idle: Duration::from_secs(35),
            threshold: 0.05,
            home_deadline: Duration::from_secs(120),
            short_ms: vec![500, 250, 100],
            stop: skydive::Stop::new(),
        }
    }
}

/// How much a colour channel must differ for a pixel to count as changed; sensor noise stays below.
const PIXEL_STEP: u8 = 16;

/// How different two RGBA pictures are: the share of pixels, in percent, where some colour channel
/// differs by more than a small step (so camera noise does not count). 100 when their sizes differ.
#[must_use]
pub fn frame_diff(a: &[u8], b: &[u8]) -> f64 {
    if a.len() != b.len() || a.is_empty() {
        return 100.0;
    }
    let changed =
        a.as_chunks::<4>().0.iter().zip(b.as_chunks::<4>().0).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > PIXEL_STEP)).count();
    f64::from(u32::try_from(changed).unwrap_or(u32::MAX)) * 100.0 / f64::from(u32::try_from(a.len() / 4).unwrap_or(u32::MAX))
}

/// One camera picture's difference from the one before it.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Sample {
    /// When the picture was taken, in milliseconds since the check began.
    at_ms: f64,
    diff: f64,
}

#[derive(Default)]
struct Seen {
    samples: Vec<Sample>,
    last: Option<Arc<Vec<u8>>>,
}

/// Watches the camera on its own thread, so pictures are not missed while a call blocks.
struct Sampler {
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Sampler {
    fn start(camera: Arc<dyn Camera>, origin: Instant) -> Result<Sampler, String> {
        let seen = Arc::new(Mutex::new(Seen::default()));
        let stop = Arc::new(AtomicBool::new(false));
        let (s, st) = (Arc::clone(&seen), Arc::clone(&stop));
        let thread = std::thread::Builder::new()
            .name("skydive-measure".into())
            .spawn(move || {
                let mut at: Option<Instant> = None;
                while !st.load(Ordering::Relaxed) {
                    if let Some(f) = camera.latest()
                        && f.is_complete()
                        && at.is_none_or(|t| f.captured > t)
                    {
                        let mut seen = s.lock().unwrap_or_else(PoisonError::into_inner);
                        if let Some(prev) = &seen.last {
                            let diff = frame_diff(prev, &f.rgba);
                            let at_ms = f.captured.saturating_duration_since(origin).as_secs_f64() * 1000.0;
                            seen.samples.push(Sample { at_ms, diff });
                        }
                        seen.last = Some(Arc::clone(&f.rgba));
                        at = Some(f.captured);
                    }
                    std::thread::sleep(Duration::from_millis(2));
                }
            })
            .map_err(|e| format!("cannot watch the camera: {e}"))?;
        let sampler = Sampler { seen, stop, thread: Some(thread) };
        let deadline = Instant::now() + Duration::from_secs(10);
        while sampler.last().is_none() {
            if Instant::now() >= deadline {
                return Err("no camera picture within 10 s".into());
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(sampler)
    }

    fn samples(&self) -> Vec<Sample> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).samples.clone()
    }

    fn last(&self) -> Option<Arc<Vec<u8>>> {
        self.seen.lock().unwrap_or_else(PoisonError::into_inner).last.clone()
    }
}

impl Drop for Sampler {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            drop(t.join());
        }
    }
}

/// The first picture at or after `since_ms` that differs from the one before it.
fn first_change(samples: &[Sample], since_ms: f64, thr: f64) -> Option<f64> {
    samples.iter().find(|s| s.at_ms >= since_ms && s.diff > thr).map(|s| s.at_ms)
}

/// The last picture at or after `since_ms` that differs from the one before it.
fn last_change(samples: &[Sample], since_ms: f64, thr: f64) -> Option<f64> {
    samples.iter().rev().find(|s| s.at_ms >= since_ms && s.diff > thr).map(|s| s.at_ms)
}

/// The longest run of unchanged pictures between `from_ms` and `to_ms`, in milliseconds.
fn longest_still(samples: &[Sample], from_ms: f64, to_ms: f64, thr: f64) -> f64 {
    let mut longest: f64 = 0.0;
    let mut since = from_ms;
    for s in samples.iter().filter(|s| s.at_ms >= from_ms && s.at_ms <= to_ms) {
        if s.diff > thr {
            since = s.at_ms;
        } else {
            longest = longest.max(s.at_ms - since);
        }
    }
    longest
}

fn round(v: f64) -> f64 {
    (v * 10.0).round() / 10.0
}

fn robot_err(what: &str) -> impl FnOnce(RobotError) -> String + '_ {
    move |e| format!("{what}: {e}")
}

/// The message that ends a check early because the user asked to stop.
const STOPPED: &str = "stopped";

/// The robot errors a check cannot just report: the first sign-in failure, and whether a message
/// may have reached the robot without a reply. Every robot call of a check is noted here.
#[derive(Clone, Default)]
struct Trouble(Arc<Mutex<(Option<RobotError>, bool)>>);

impl Trouble {
    fn note(&self, e: &RobotError) {
        let mut t = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        match e {
            RobotError::NotSignedIn(_) | RobotError::LinkRevoked(_) => {
                t.0.get_or_insert_with(|| e.clone());
            }
            RobotError::OutcomeUnknown(_) => t.1 = true,
            _ => {}
        }
    }

    fn get(&self) -> (Option<RobotError>, bool) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

/// Leaves the robot standing when a check ends however it ends: on success, on an early `?` return
/// and on a panic (the drop). It halts the robot and ends remote control, unless the check says
/// the robot has already done both (Go home that reached the dock).
struct Guard {
    robot: Arc<dyn Robot>,
    trouble: Trouble,
    origin: Instant,
    /// Send `stop-session`.
    halt: bool,
    /// Send `end-session`.
    end: bool,
    done: bool,
}

impl Guard {
    /// Runs the cleanup once; the messages it sent, for the report.
    fn cleanup(&mut self) -> Vec<Value> {
        let mut events = Vec::new();
        if std::mem::replace(&mut self.done, true) {
            return events;
        }
        let mut send = |what: &str, f: &dyn Fn(&dyn Robot) -> Result<(), RobotError>| {
            let at = self.origin.elapsed().as_secs_f64() * 1000.0;
            let result = f(self.robot.as_ref());
            if let Err(e) = &result {
                self.trouble.note(e);
            }
            let took = self.origin.elapsed().as_secs_f64() * 1000.0 - at;
            events.push(json!({ "at_ms": round(at), "what": what, "took_ms": round(took), "error": result.err().map(|e| e.to_string()) }));
        };
        if self.halt {
            send("stop-session", &|r| r.stop());
        }
        if self.end {
            send("end-session", &|r| r.end_session());
        }
        events
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        drop(self.cleanup());
    }
}

/// The controls of a line check, shut down however the check ends.
struct Driver(Controls);

impl std::ops::Deref for Driver {
    type Target = Controls;

    fn deref(&self) -> &Controls {
        &self.0
    }
}

impl Drop for Driver {
    fn drop(&mut self) {
        self.0.shutdown();
    }
}

/// What a check came to. The report is always there (partial when the check failed or was stopped).
#[derive(Debug)]
pub struct Outcome {
    pub report: Value,
    /// Why the check failed, when it did.
    pub error: Option<String>,
    /// The user stopped the check (Ctrl-C): the report holds what was measured so far.
    pub stopped: bool,
    /// The first robot call that failed for want of a sign-in ([`RobotError::NotSignedIn`] or
    /// [`RobotError::LinkRevoked`]), whatever the check made of it.
    pub signed_out: Option<RobotError>,
    /// A robot call ended [`RobotError::OutcomeUnknown`]: a message may have arrived unanswered.
    pub outcome_unknown: bool,
}

impl Outcome {
    /// How `measure` exits after writing the report: a sign-in failure with its own code (11 or 12,
    /// also when it stopped the check), then an outcome unknown (6), then a stop (0), then a failed
    /// check (`MEASURE_FAILED`, 1).
    ///
    /// # Errors
    /// Any of those but the stop.
    pub fn verdict(&self, check: Check) -> Result<(), Failure> {
        if let Some(e) = &self.signed_out {
            return Err(e.clone().into());
        }
        if self.outcome_unknown {
            return Err(RobotError::OutcomeUnknown(format!("the {} check sent a message that got no reply", check.name())).into());
        }
        if self.stopped {
            return Ok(());
        }
        self.error.as_ref().map_or(Ok(()), |e| Err(Failure::other("MEASURE_FAILED", format!("the {} check failed: {e}", check.name()))))
    }
}

struct Run<'a> {
    rig: &'a Rig,
    opts: &'a Options,
    origin: Instant,
    sampler: Sampler,
    events: Vec<Value>,
    moves: Arc<Mutex<Vec<Value>>>,
    seq: u64,
    guard: Guard,
    trouble: Trouble,
}

impl Run<'_> {
    fn now_ms(&self) -> f64 {
        self.origin.elapsed().as_secs_f64() * 1000.0
    }

    fn next_seq(&mut self) -> u64 {
        self.seq += 1;
        self.seq
    }

    /// Makes one robot call and records when it was sent, how long it took and how it ended.
    fn call<T>(&mut self, what: &str, f: impl FnOnce() -> Result<T, RobotError>) -> Result<T, RobotError> {
        let at = self.now_ms();
        let result = f();
        if let Err(e) = &result {
            self.trouble.note(e);
        }
        let took = self.now_ms() - at;
        let outcome = result.as_ref().err().map(ToString::to_string);
        self.events.push(json!({ "at_ms": round(at), "what": what, "took_ms": round(took), "error": outcome }));
        result
    }

    /// Waits `ms` (measuring is waiting; there is no state to wait for).
    fn pause(&self, ms: f64) -> Result<(), String> {
        let until = self.now_ms() + ms;
        while self.now_ms() < until {
            self.check_stop()?;
            std::thread::sleep(Duration::from_millis(2));
        }
        Ok(())
    }

    /// `Err(STOPPED)` once the user has asked to stop.
    fn check_stop(&self) -> Result<(), String> {
        if self.opts.stop.is_stopped() { Err(STOPPED.into()) } else { Ok(()) }
    }

    /// Waits until at least `min_wait_ms` have passed since `since_ms` and no picture has changed for
    /// `quiet_ms`; gives up after `max_ms`. Whether it settled.
    fn wait_still(&self, since_ms: f64, min_wait_ms: f64, quiet_ms: f64, max_ms: f64) -> Result<bool, String> {
        loop {
            self.check_stop()?;
            let now = self.now_ms();
            let last = last_change(&self.sampler.samples(), since_ms, self.opts.threshold).unwrap_or(since_ms);
            if now >= since_ms + min_wait_ms && now - last >= quiet_ms {
                return Ok(true);
            }
            if now >= since_ms + max_ms {
                return Ok(false);
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }

    fn start_session(&mut self) -> Result<(), String> {
        let rig = self.rig;
        self.call("start-session", || rig.robot.start_session()).map_err(robot_err("start-session"))
    }

    fn send(&mut self, what: &str, v: f64, omega: f64, ms: u32) -> Result<(), RobotError> {
        let seq = self.next_seq();
        let rig = self.rig;
        self.call(what, || rig.robot.send_move(seq, MoveCmd { velocity: v, omega, duration_ms: ms }))
    }

    /// Sends a move from its own thread, runs `then` once `after_ms` have passed since the send,
    /// and only then takes the move's reply. Port OS may answer a move late (on the real robot,
    /// anywhere from a quarter of a second to nearly its whole length), so what follows is timed
    /// from the send. A failed move fails the check once `then` is done.
    fn send_then<T>(
        &mut self,
        what: &str,
        cmd: MoveCmd,
        after_ms: f64,
        then: impl FnOnce(&mut Self) -> Result<T, String>,
    ) -> Result<T, String> {
        let seq = self.next_seq();
        let robot = Arc::clone(&self.rig.robot);
        let at = self.now_ms();
        let index = self.events.len();
        let origin = self.origin;
        let sender = std::thread::Builder::new()
            .name("skydive-measure-move".into())
            .spawn(move || {
                let result = robot.send_move(seq, cmd);
                (result, origin.elapsed().as_secs_f64() * 1000.0)
            })
            .map_err(|e| format!("could not start the move's thread: {e}"))?;
        let outcome = self.pause(after_ms).and_then(|()| then(self));
        let (result, answered) = sender.join().unwrap_or_else(|_| (Err(RobotError::Unavailable("the move's thread panicked".into())), at));
        if let Err(e) = &result {
            self.trouble.note(e);
        }
        let error = result.as_ref().err().map(ToString::to_string);
        self.events.insert(index, json!({ "at_ms": round(at), "what": what, "took_ms": round(answered - at), "error": error }));
        result.map_err(robot_err("move"))?;
        outcome
    }

    /// Controls with every move they make written into the report's message times.
    fn controls(&self) -> Driver {
        let controls = Controls::start(Arc::clone(&self.rig.robot));
        let (moves, origin, trouble) = (Arc::clone(&self.moves), self.origin, self.trouble.clone());
        controls.on_move(move |r: MoveRecord| {
            if let Err(e) = &r.result {
                trouble.note(e);
            }
            let ms = |t: Instant| round(t.saturating_duration_since(origin).as_secs_f64() * 1000.0);
            let result = match &r.result {
                Ok(m) => json!({ "distance_m": m.distance_m, "turned_deg": m.turned_deg }),
                Err(e) => json!({ "error": e.to_string() }),
            };
            moves.lock().unwrap_or_else(PoisonError::into_inner).push(json!({
                "seq": r.seq, "what": r.what, "pressed_ms": ms(r.pressed), "sent_ms": ms(r.sent), "done_ms": ms(r.done), "result": result,
            }));
        });
        Driver(controls)
    }

    /// Plays the move line `text` on the controls and waits until it has all been driven and the
    /// picture is still. It goes as a macro does, through the same queue and with the same lead:
    /// a check is a script, so the model's 6 s line cap (which `L360` passes on a robot that turns
    /// at most 0.8 rad/s) and its 10 s idle drop do not apply.
    fn line(&mut self, controls: &Controls, text: &str) -> Result<(), String> {
        let at = self.now_ms();
        let items = crate::line::parse_line(text, &controls.limits()).map_err(|e| format!("line {text:?}: {e}"))?;
        controls.run_macro(items).map_err(|e| format!("line {text:?}: {e}"))?;
        self.events.push(json!({ "at_ms": round(at), "what": format!("line {text}") }));
        let deadline = Instant::now() + Duration::from_secs(60);
        loop {
            let s = controls.status();
            if s.queued_ms == 0 && s.running.is_none() {
                break;
            }
            self.check_stop()?;
            if Instant::now() >= deadline {
                return Err(format!("line {text:?} did not finish within 60 s"));
            }
            std::thread::sleep(Duration::from_millis(2));
        }
        if let Some(e) = controls.status().last_error {
            return Err(format!("line {text:?}: {e}"));
        }
        self.wait_still(self.now_ms(), 0.0, 400.0, 3000.0)?;
        Ok(())
    }

    fn pose(&self) -> Option<Pose> {
        self.rig.pose.as_ref().map(|p| p())
    }

    /// How far the pictures say the robot is from where `reference` was taken, and the pose error.
    fn against(&self, reference: Option<&Arc<Vec<u8>>>, pose: Option<Pose>) -> Value {
        let diff = match (reference, self.sampler.last()) {
            (Some(a), Some(b)) => Some((frame_diff(a, &b) * 1000.0).round() / 1000.0),
            _ => None,
        };
        let pose = match (pose, self.pose()) {
            (Some(a), Some(b)) => Some(json!({
                "offset_m": ((b.x - a.x).hypot(b.y - a.y) * 1000.0).round() / 1000.0,
                "heading_error_deg": ((b.heading - a.heading).to_degrees().rem_euclid(360.0) + 180.0).rem_euclid(360.0) - 180.0,
            })),
            _ => None,
        };
        json!({ "picture_diff": diff, "pose_error": pose })
    }
}

/// Runs one check and returns its report. Whatever happens (a failed call, Ctrl-C through
/// `opts.stop`, a panic) the robot is halted and remote control ended before this returns.
#[must_use]
pub fn run(check: Check, rig: &Rig, opts: &Options) -> Outcome {
    let origin = Instant::now();
    let trouble = Trouble::default();
    let guard = Guard { robot: Arc::clone(&rig.robot), trouble: trouble.clone(), origin, halt: true, end: true, done: false };
    let sampler = match Sampler::start(Arc::clone(&rig.camera), origin) {
        Ok(s) => s,
        Err(e) => {
            let report = json!({ "check": check.name(), "robot": rig.label, "error": e, "results": null, "messages": [], "frames": [] });
            return Outcome { report, error: Some(e), stopped: false, signed_out: None, outcome_unknown: false };
        }
    };
    let mut run = Run { rig, opts, origin, sampler, events: Vec::new(), moves: Arc::new(Mutex::new(Vec::new())), seq: 0, guard, trouble };
    let mut noise_floor = None;
    let result = (|| {
        run.start_session()?;
        // Standing still: how much the pictures differ with nothing moving.
        let from = run.now_ms();
        run.pause(1000.0)?;
        noise_floor = Some(run.sampler.samples().iter().filter(|s| s.at_ms >= from).map(|s| s.diff).fold(0.0, f64::max));
        match check {
            Check::Start => start(&mut run),
            Check::Stop => stop(&mut run),
            Check::Takeover => takeover(&mut run),
            Check::ShortMoves => short_moves(&mut run),
            Check::Turn => turn(&mut run),
            Check::Square => square(&mut run),
            Check::Chain => chain(&mut run),
            Check::Idle => idle(&mut run),
            Check::Home => home(&mut run),
        }
    })();
    // Leave the robot standing (a failed check may have left a move running).
    let cleanup = run.guard.cleanup();
    run.events.extend(cleanup);
    let (results, error, stopped) = match result {
        Ok(v) => (v, None, false),
        Err(e) if e == STOPPED => (Value::Null, None, true),
        Err(e) => (Value::Null, Some(e), false),
    };
    let mut events = std::mem::take(&mut run.events);
    events.extend(run.moves.lock().unwrap_or_else(PoisonError::into_inner).iter().cloned());
    events.sort_by(|a, b| {
        let at = |v: &Value| v.get("at_ms").or_else(|| v.get("sent_ms")).and_then(Value::as_f64).unwrap_or(0.0);
        at(a).total_cmp(&at(b))
    });
    let frames: Vec<Value> =
        run.sampler.samples().iter().map(|s| json!({ "at_ms": round(s.at_ms), "diff": round(s.diff * 1000.0) / 1000.0 })).collect();
    let report = json!({
        "check": check.name(),
        "robot": rig.label,
        "started_unix_s": wall_now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs()),
        "threshold": opts.threshold,
        "noise_floor": noise_floor,
        "stopped": stopped,
        "error": error,
        "results": results,
        "messages": events,
        "frames": frames,
    });
    let (signed_out, outcome_unknown) = run.trouble.get();
    Outcome { report, error, stopped, signed_out, outcome_unknown }
}

fn start(run: &mut Run) -> Result<Value, String> {
    let at = run.now_ms();
    run.send("send-move 0.2 m/s 1000 ms", 0.2, 0.0, 1000).map_err(robot_err("move"))?;
    let settled = run.wait_still(at, 1500.0, 300.0, 8000.0)?;
    let samples = run.sampler.samples();
    let first = first_change(&samples, at, run.opts.threshold);
    Ok(json!({
        "start_ms": first.map(|f| round(f - at)),
        "last_change_ms": last_change(&samples, at, run.opts.threshold).map(|l| round(l - at)),
        "moved": first.is_some(),
        "settled": settled,
    }))
}

fn stop(run: &mut Run) -> Result<Value, String> {
    let at = run.now_ms();
    let forward = MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 3000 };
    let stopped_at = run.send_then("send-move 0.2 m/s 3000 ms", forward, 1000.0, |run| {
        let stopped_at = run.now_ms();
        let rig = run.rig;
        run.call("stop-session", || rig.robot.stop()).map_err(robot_err("stop"))?;
        Ok(stopped_at)
    })?;
    let settled = run.wait_still(stopped_at, 0.0, 500.0, 5000.0)?;
    let samples = run.sampler.samples();
    let last = last_change(&samples, at, run.opts.threshold);
    let moved_before = first_change(&samples, at, run.opts.threshold).is_some_and(|f| f < stopped_at);
    Ok(json!({
        "stop_ms": last.map(|l| round((l - stopped_at).max(0.0))),
        "moved_before_stop": moved_before,
        "settled": settled,
    }))
}

fn takeover(run: &mut Run) -> Result<Value, String> {
    let at = run.now_ms();
    let before = run.pose();
    let forward = MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 3000 };
    let (heading, turned_at) = run.send_then("send-move 0.2 m/s 3000 ms", forward, 1000.0, |run| {
        let heading = run.pose().map(|p| p.heading);
        let turned_at = run.now_ms();
        run.send("send-move turn 0.8 rad/s 1500 ms", 0.0, 0.8, 1500).map_err(robot_err("turn"))?;
        Ok((heading, turned_at))
    })?;
    // The turn started when the heading first moved (the simulator); the pictures cannot tell a
    // turn from the forward move, so they give the longest still stretch instead.
    let mut turn_start = None;
    if let Some(h0) = heading {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            run.check_stop()?;
            if run.pose().is_some_and(|p| (p.heading - h0).abs() > 0.05) {
                turn_start = Some(run.now_ms() - turned_at);
                break;
            }
            std::thread::sleep(Duration::from_millis(2));
        }
    }
    let settled = run.wait_still(turned_at, 1500.0, 400.0, 8000.0)?;
    let samples = run.sampler.samples();
    let end = last_change(&samples, turned_at, run.opts.threshold).unwrap_or(turned_at);
    Ok(json!({
        "turn_started_ms": turn_start.map(round),
        "longest_still_ms": round(longest_still(&samples, turned_at, end, run.opts.threshold)),
        "turn_started_before_forward_ended": turn_start.map(|t| t < 2000.0),
        "moved_before_takeover": first_change(&samples, at, run.opts.threshold).is_some_and(|f| f < turned_at),
        "end_pose": run.pose().zip(before).map(|(b, a)| json!({ "dx": b.x - a.x, "dy": b.y - a.y })),
        "settled": settled,
    }))
}

fn short_moves(run: &mut Run) -> Result<Value, String> {
    let max_v = run.rig.robot.bounds().max_velocity;
    let mut out = Vec::new();
    for ms in run.opts.short_ms.clone() {
        let v = (0.1 / (f64::from(ms) / 1000.0)).min(max_v);
        let pose = run.pose();
        let at = run.now_ms();
        let sent = run.send(&format!("send-move {v:.2} m/s {ms} ms"), v, 0.0, ms);
        let mut entry = json!({ "duration_ms": ms, "velocity": v, "asked_m": v * f64::from(ms) / 1000.0 });
        match sent {
            Ok(()) => {
                run.wait_still(at, f64::from(ms) + 500.0, 300.0, 5000.0)?;
                let samples = run.sampler.samples();
                entry["accepted"] = json!(true);
                let thr = run.opts.threshold;
                let (first, last) = (first_change(&samples, at, thr), last_change(&samples, at, thr));
                entry["moved"] = json!(first.is_some());
                if let (Some(first), Some(last)) = (first, last) {
                    entry["motion_from_ms"] = json!(round(first - at));
                    entry["motion_for_ms"] = json!(round(last - first));
                }
                let peak = samples.iter().filter(|s| s.at_ms >= at).map(|s| s.diff).fold(0.0, f64::max);
                entry["peak_change_pct"] = json!(round(peak));
                if let (Some(a), Some(b)) = (pose, run.pose()) {
                    entry["distance_m"] = json!(((b.x - a.x).hypot(b.y - a.y) * 1000.0).round() / 1000.0);
                }
            }
            Err(e) => {
                entry["accepted"] = json!(false);
                entry["moved"] = json!(false);
                entry["error"] = json!(e.to_string());
            }
        }
        out.push(entry);
    }
    Ok(json!({ "moves": out }))
}

fn turn(run: &mut Run) -> Result<Value, String> {
    let controls = run.controls();
    turn_with(run, &controls)
}

fn turn_with(run: &mut Run, controls: &Controls) -> Result<Value, String> {
    let (reference, pose) = (run.sampler.last(), run.pose());
    run.line(controls, "L360")?;
    let full = run.against(reference.as_ref(), pose);
    let (reference, pose) = (run.sampler.last(), run.pose());
    for _ in 0..4 {
        run.line(controls, "L90")?;
    }
    let quarters = run.against(reference.as_ref(), pose);
    Ok(json!({ "l360": full, "l90_x4": quarters }))
}

fn square(run: &mut Run) -> Result<Value, String> {
    let controls = run.controls();
    let (reference, pose) = (run.sampler.last(), run.pose());
    for _ in 0..4 {
        run.line(&controls, "F0.6")?;
        run.line(&controls, "L90")?;
    }
    Ok(json!({ "square_0_6_m": run.against(reference.as_ref(), pose) }))
}

fn chain(run: &mut Run) -> Result<Value, String> {
    let controls = run.controls();
    let at = run.now_ms();
    run.line(&controls, "F0.6 F0.6 F0.6")?;
    let samples = run.sampler.samples();
    let thr = run.opts.threshold;
    let (first, last) = (first_change(&samples, at, thr), last_change(&samples, at, thr));
    let (Some(first), Some(last)) = (first, last) else {
        return Ok(json!({ "moved": false }));
    };
    let still = samples.iter().filter(|s| s.at_ms >= first && s.at_ms <= last && s.diff <= thr).count();
    Ok(json!({
        "moved": true,
        "driving_ms": round(last - first),
        "still_pictures": still,
        "longest_still_ms": round(longest_still(&samples, first, last, thr)),
    }))
}

fn idle(run: &mut Run) -> Result<Value, String> {
    let at = run.now_ms();
    run.send("send-move 0.2 m/s 500 ms", 0.2, 0.0, 500).map_err(robot_err("first move"))?;
    run.wait_still(at, 1000.0, 300.0, 5000.0)?;
    run.pause(run.opts.idle.as_secs_f64() * 1000.0)?;
    let again = run.now_ms();
    // No start-session first: remote control is re-entered by the robot itself.
    let second = run.send("send-move -0.2 m/s 500 ms", -0.2, 0.0, 500);
    run.wait_still(again, 1000.0, 300.0, 5000.0)?;
    let samples = run.sampler.samples();
    let first = first_change(&samples, again, run.opts.threshold);
    Ok(json!({
        "idle_s": run.opts.idle.as_secs_f64(),
        "second_move_accepted": second.is_ok(),
        "second_move_error": second.err().map(|e| e.to_string()),
        "second_start_ms": first.map(|f| round(f - again)),
        "second_moved": first.is_some(),
    }))
}

/// How often Go home asks whether the robot is docked (each is a message to the robot).
const DOCK_POLL: Duration = Duration::from_millis(500);

fn home(run: &mut Run) -> Result<Value, String> {
    let at = run.now_ms();
    run.send("send-move 0.3 m/s 3300 ms", 0.3, 0.0, 3300).map_err(robot_err("move"))?;
    run.wait_still(at, 3800.0, 400.0, 10_000.0)?;
    let rig = run.rig;
    let before = rig.robot.docked().map_err(robot_err("docked"))?;
    let at = run.now_ms();
    run.call("go-home", || rig.robot.go_home()).map_err(robot_err("go home"))?;
    // Go home itself halts and ends remote control.
    run.guard.end = false;
    let deadline = Instant::now() + run.opts.home_deadline;
    let mut docked = None;
    while Instant::now() < deadline {
        run.check_stop()?;
        docked = rig.robot.docked().map_err(robot_err("docked"))?;
        if docked != Some(false) {
            break;
        }
        std::thread::sleep(DOCK_POLL);
    }
    let took = run.now_ms() - at;
    run.events.push(json!({ "at_ms": round(run.now_ms()), "what": "docked poll ended", "docked": docked }));
    if docked == Some(true) {
        // Docked: nothing is left to halt.
        run.guard.halt = false;
    }
    Ok(json!({
        "docked_before": before,
        "docked": docked,
        "docked_ms": (docked == Some(true)).then(|| round(took)),
        "reports_docked": docked.is_some(),
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn px(v: u8, n: usize) -> Vec<u8> {
        std::iter::repeat_n([v, v, v, 255], n).flatten().collect()
    }

    #[test]
    fn the_difference_is_the_share_of_changed_pixels_and_ignores_noise() {
        let a = px(100, 100);
        assert!(frame_diff(&a, &a).abs() < f64::EPSILON);
        let mut noisy = a.clone();
        noisy[0] = 110; // within the step: sensor noise
        assert!(frame_diff(&a, &noisy).abs() < f64::EPSILON);
        let mut moved = a.clone();
        moved[0] = 200;
        moved[4] = 20;
        assert!((frame_diff(&a, &moved) - 2.0).abs() < 1e-9);
        assert!((frame_diff(&a, &px(100, 50)) - 100.0).abs() < f64::EPSILON);
    }

    #[test]
    fn changes_and_still_stretches_are_read_from_the_samples() {
        let s = |at_ms, diff| Sample { at_ms, diff };
        let samples = [s(0.0, 0.0), s(100.0, 1.0), s(200.0, 0.0), s(300.0, 0.0), s(400.0, 1.0), s(500.0, 0.0)];
        assert_eq!(first_change(&samples, 0.0, 0.5), Some(100.0));
        assert_eq!(first_change(&samples, 150.0, 0.5), Some(400.0));
        assert_eq!(last_change(&samples, 0.0, 0.5), Some(400.0));
        assert_eq!(last_change(&samples, 450.0, 0.5), None);
        assert!((longest_still(&samples, 100.0, 400.0, 0.5) - 200.0).abs() < f64::EPSILON);
    }
}
