//! The robot's controls: the drive buttons, the move line and macros, Stop and Go home (spec 3.6).
//!
//! **Buttons:** a click is one step, a hold sends steps back to back until it is released. A press
//! while a step runs records the hold and one pending step, sent as soon as the running step
//! replies; a second click during the same step is dropped and counted, so clicks never queue up.
//! A press takes over a queued line or macro.
//!
//! **A pan-tilt camera's hold** is one turn, not steps: a button held for [`TAP`] starts it
//! ([`Robot::start_turn`]) and its release stops it, so the camera moves without a pause in between. A
//! shorter press is a tap: the caller takes one step. Anything newer ends the turn first.
//!
//! **The queue:** a move line ([`Controls::run_line`]) or a macro ([`Controls::run_macro`]) is
//! queued and sent move by move, each 150 ms before the last ends ([`LEAD`]: a newer move takes
//! over, so the robot does not stop between them), or in `move-batch`es when the robot offers
//! them: as few as its batch limits allow, each sent 150 ms before the last one's planned end
//! without waiting for its reply (a batch answers after it has run). The queue holds at most 6 s
//! of driving ([`QUEUE_CAP_MS`]); a macro played on its own may queue up to 60 s
//! ([`MACRO_CAP_MS`]), or 120 s for one built from other macros, a word
//! ([`NESTED_MACRO_CAP_MS`], see [`Controls::run_macro_within`]). Waits count as driving time. A line or macro that would go
//! past its cap is refused whole and the queue stays as it was. If the model makes no action for
//! 10 s while the robot drives a line ([`IDLE_DROP`]), the current move finishes and the rest of
//! the line is dropped; a macro is never dropped.
//!
//! **Stop** clears the queue, then halts the robot at once, without waiting for a move's reply.
//! **Go home** clears the queue, then stops, leaves remote control and sends the robot to its dock;
//! the next drive enters remote control again. Both are sent from their own thread
//! (`skydive-halt`), so the caller (the panel's input) never waits on the network, and nothing new
//! is sent to the robot until the halt is answered. A move, step or batch whose send overlapped
//! either is followed by the same halt again, because it may have reached the robot after it,
//! unless something newer was sent since (that newer move is what the robot does now).
//!
//! An error ends the hold and the queue, so a failing robot is not sent move after move; the next
//! press or line works. An error from a batch that a later send already took over is ignored.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive_sim::Bounds;

use crate::line::{Item, Limits, LineError, MAX_EXPANDED, MAX_TOKENS, compile_token, parse_line, too_long_expanded};
use crate::moves::{Motion, Steps, step_with, steps_sent};
use droid_devices::Direction;
use droid_devices::pantilt::{self, STILL_TURNS};

use crate::robot::{BatchLimits, MoveCmd, Moved, Robot, RobotError, Speaker};

/// The most driving (move and wait time) a line may queue, in milliseconds.
pub const QUEUE_CAP_MS: u32 = 6000;
/// The most a macro played on its own may queue, in milliseconds.
pub const MACRO_CAP_MS: u32 = 60_000;
/// The most a macro built from other macros (a word) may queue when played on its own.
pub const NESTED_MACRO_CAP_MS: u32 = 120_000;
/// A line's rest is dropped after this long without an action of the model.
pub const IDLE_DROP: Duration = Duration::from_secs(10);
/// How early a chained move is sent before the one running ends.
pub const LEAD: Duration = Duration::from_millis(150);
/// A press let go within this is a tap (one step); held longer, it turns a pan-tilt camera until it is let go.
pub const TAP: Duration = Duration::from_millis(150);
/// What goes on by itself ends after this long without an action of the model.
pub const HELD_IDLE: Duration = Duration::from_mins(5);
/// Why, then.
pub const IDLE: &str = "no click or key for 5 minutes";
/// How late a hold's pass may begin and still count for its beat: one as long as the beat ends just after it.
const LATE: Duration = Duration::from_millis(200);
/// How often a robot going home is asked whether it is docked.
const DOCK_POLL: Duration = Duration::from_millis(500);
/// How deep macros may nest.
const MAX_DEPTH: usize = 4;
/// Why a line or macro is refused once the run is ending.
const ENDING: &str = "the run is ending: nothing new is driven";
/// Why a hold ended that a move of the model's took over.
const ANOTHER_MOVE: &str = "another move";

/// A monotonic clock, so tests can run the queue's timing without waiting.
pub trait Clock: Send + Sync {
    /// The time since some fixed start.
    fn now(&self) -> Duration;
    /// How long to block in real time to wait `d` of this clock's time. A test clock may move
    /// itself on by `d` and answer zero.
    fn block_for(&self, d: Duration) -> Duration;
}

/// The real clock.
#[derive(Debug)]
pub struct SystemClock {
    epoch: Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        SystemClock { epoch: Instant::now() }
    }
}

impl Clock for SystemClock {
    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }

    fn block_for(&self, d: Duration) -> Duration {
        d
    }
}

/// Saved macros and sounds by name: the queue looks up `@name` and `♪name` here.
pub trait Resolver: Send + Sync {
    /// The items of macro `name` played at `scale` (they may name other macros).
    ///
    /// # Errors
    /// No macro of that name, as a message for the model.
    fn moves(&self, name: &str, scale: f64) -> Result<Vec<Item>, String>;
    /// The samples (48 kHz mono) of sound `name`.
    ///
    /// # Errors
    /// No sound of that name, as a message for the model.
    fn sound(&self, name: &str) -> Result<Vec<i16>, String>;
}

/// Knows no macro and no sound.
struct NoMacros;

impl Resolver for NoMacros {
    fn moves(&self, name: &str, _scale: f64) -> Result<Vec<Item>, String> {
        Err(format!("no macro named {name}"))
    }

    fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
        Err(format!("no sound named {name}"))
    }
}

/// What the controls are doing.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ControlStatus {
    /// The `seq` of the move running now.
    pub running: Option<u64>,
    /// The `seq` of the last move whose reply came (carried out or refused by the robot), or that
    /// ran out or was taken over.
    pub last_done: Option<u64>,
    /// The last error (a refused line, a full queue, a robot error), cleared by the next move sent,
    /// and a refused line's also by the next line taken.
    pub last_error: Option<String>,
    /// The drive button held down.
    pub held: Option<Motion>,
    /// The way a held button turns a pan-tilt camera, from the press to the release.
    pub turning: Option<Direction>,
    /// Driving still ahead, in milliseconds: what is queued, the move being sent, and the rest of
    /// the move or wait running.
    pub queued_ms: u32,
    /// Go home was pressed and the robot has not said it is docked (or been driven since).
    pub going_home: bool,
    /// A stationary run (`--stationary`): the robot refuses every move and sound.
    pub stationary: bool,
    /// A pan-tilt camera: it turns and tilts, and nothing drives.
    pub pan_tilts: bool,
    /// The macro that is held.
    pub holding: Option<Holding>,
    /// Which hold ended last and why, until the next one.
    pub hold_ended: Option<String>,
}

impl ControlStatus {
    /// Whether the device moves now, or is about to: a move, or a held button or macro. The way home is not
    /// one: [`going_home`](ControlStatus::going_home) stays on with a robot that does not say it is docked.
    #[must_use]
    pub fn moves(&self) -> bool {
        self.running.is_some() || self.held.is_some() || self.turning.is_some() || self.queued_ms > 0 || self.holding.is_some()
    }
}

/// A macro repeated until it is released ([`Controls::hold`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Holding {
    /// What [`Controls::hold`] answered to whoever asked for it last.
    pub id: u64,
    pub name: String,
    /// How many times it has begun.
    pub passes: u32,
    /// It has been released, and only finishes the pass it is in.
    pub releasing: bool,
}

/// The first pass of a hold, or its end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum HoldNews {
    Started { name: String, every: Duration },
    Ended { name: String, passes: u32, why: String },
}

/// One move, for the latency timeline.
#[derive(Clone, Debug)]
pub struct MoveRecord {
    pub seq: u64,
    /// The drive button, for a button's step.
    pub motion: Option<Motion>,
    /// The button step sizes in force when the move was sent; for a button's step, what it covered
    /// (shorter than set when one robot move could not cover the step).
    pub steps: Steps,
    /// A pan-tilt camera's turn, from a button held to its release.
    pub held: bool,
    /// What asked for the move: the button's label, or the line's tokens (`macro` for a macro).
    pub what: String,
    /// The press (or line) that asked for this move; for a hold's later steps, when the previous
    /// step ended.
    pub pressed: Instant,
    /// When the move was sent to the robot.
    pub sent: Instant,
    /// When its reply came (for a chained move: when the robot accepted it; for a batch: when it
    /// had run).
    pub done: Instant,
    /// For a chained move or batch the robot reports nothing back: the distance and turn asked for.
    pub result: Result<Moved, RobotError>,
}

type Hook = Box<dyn Fn(MoveRecord) + Send>;
type HoldHook = Box<dyn Fn(HoldNews) + Send>;

/// One step of a line or macro, once its macros and sounds are looked up.
#[derive(Clone, Debug)]
enum Step {
    Move(MoveCmd),
    Wait(u32),
    Sound(Arc<Vec<i16>>),
    /// Degrees, positive up.
    Tilt(f64),
}

/// What a queue entry sends.
#[derive(Clone, Debug)]
enum Entry {
    /// One move, or (more than one) a batch.
    Moves(Vec<MoveCmd>),
    Wait(u32),
    Sound(Arc<Vec<i16>>),
    /// A pan-tilt camera's tilt, in degrees, positive up: sent and answered once it has tilted.
    Tilt(f64),
}

impl Entry {
    fn ms(&self) -> u32 {
        match self {
            Entry::Moves(moves) => moves.iter().map(|m| m.duration_ms).fold(0, u32::saturating_add),
            Entry::Wait(ms) => *ms,
            Entry::Sound(_) => 0,
            Entry::Tilt(degrees) => pantilt::turn_ms(*degrees),
        }
    }
}

#[derive(Clone, Debug)]
struct Queued {
    entry: Entry,
    /// The token (or tokens of a batch) it came from.
    label: String,
    /// From a line (dropped when the model is idle), not a macro.
    from_line: bool,
    /// When the line or macro was asked for.
    asked: Instant,
}

/// A macro that is repeated until something ends it.
struct Held {
    id: u64,
    name: String,
    pass: Vec<Queued>,
    every: Duration,
    /// When the next pass is due, on the controls' clock, from the first one on.
    beat: Option<Duration>,
    passes: u32,
    /// Why it ends once its pass is over.
    ending: Option<String>,
}

/// What a stop or go home asked for, repeated after a send that overlapped it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Halt {
    Stop,
    Home,
}

/// Where the controls are in their life.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
enum Phase {
    Running,
    /// The run is ending ([`Controls::stop_for_good`]): nothing new is taken.
    Ending,
    /// Shutting down ([`Controls::shutdown`]): the threads end.
    Stopped,
}

/// A button held down that has not turned the camera yet.
struct Wanted {
    way: Direction,
    pressed: Instant,
    /// When it is no tap any more, on the controls' clock.
    due: Duration,
}

/// A turn sent to a pan-tilt camera, until a stop for it has been answered.
struct Turn {
    seq: u64,
    way: Direction,
    pressed: Instant,
    sent: Instant,
    /// The camera said that it turns, or its answer is lost for good. A stop sent before may have come too early.
    answered: bool,
    /// Its stop has been asked for.
    ending: bool,
    /// The degrees the stops so far reported.
    turned: f64,
}

struct State {
    status: ControlStatus,
    /// The error of the last refused line or macro: `last_error` while nothing else has gone wrong.
    refused: Option<String>,
    /// One step owed by a press: (button, when pressed).
    pending: Option<(Motion, Instant)>,
    next_seq: u64,
    dropped_clicks: u64,
    phase: Phase,
    queue: VecDeque<Queued>,
    /// Bumped by every stop and go home: a send started under an older one overlapped a halt.
    generation: u64,
    halt: Halt,
    /// Bumped by every move, step or batch the worker starts (and the `start-session` before
    /// it): a reply that finds it changed was taken over by something newer.
    activity: u64,
    /// A stop or go home to send (by the halt thread); nothing new is sent before it is answered.
    halt_pending: Option<Halt>,
    /// The stop or go home the halt thread is sending.
    halting: Option<Halt>,
    /// The milliseconds of the entry being sent now.
    in_flight_ms: u32,
    /// When the robot's last chained move ends, on the controls' clock.
    driving_until: Duration,
    /// No chained move starts before this (a wait).
    hold_until: Duration,
    /// The model's last action, on the controls' clock.
    last_action: Duration,
    /// Remote control must be entered again (after go home) before the next move.
    needs_session: bool,
    /// Ask the robot going home whether it is docked (it can tell).
    poll_dock: bool,
    /// The last stop or go home sent failed: a robot whose go home failed may still be driving.
    failed_halt: Option<Halt>,
    next_dock_poll: Duration,
    /// The held button whose hold has gone past its first step: its release stops the robot.
    repeated: Option<Motion>,
    /// A held button that is to turn a pan-tilt camera.
    wanted: Option<Wanted>,
    /// The turn a pan-tilt camera makes.
    turn: Option<Turn>,
    /// When the last move, step, batch or keep-alive went to the robot, on the controls' clock.
    last_sent: Duration,
    /// A pan-tilt camera still makes the last step sent to it, and would ignore another.
    turning_until: Duration,
    /// Batches whose reply has not come: a hold's next pass waits for it.
    unanswered: u32,
    hold: Option<Held>,
    /// Takes over from `hold` once its pass is over.
    next_hold: Option<Held>,
    /// The id of the last hold.
    holds: u64,
    /// Called under the lock, so a hold's start and end come in order.
    on_hold: Option<HoldHook>,
}

struct Shared {
    state: Mutex<State>,
    wake: Condvar,
    hooks: Mutex<Vec<Hook>>,
    clock: Arc<dyn Clock>,
    robot: Arc<dyn Robot>,
    bounds: Bounds,
    batch: Option<BatchLimits>,
    /// What a button step is fitted to ([`Robot::step_bounds`]).
    step_bounds: Bounds,
    /// How long an idle robot goes before a keep-alive move ([`Robot::keep_alive`]).
    keep_alive: Option<Duration>,
    /// There is no halt thread: the worker sends a halt asked for by a reply.
    inline_halts: AtomicBool,
    resolver: Mutex<Arc<dyn Resolver>>,
    speaker: Mutex<Option<Arc<dyn Speaker>>>,
    /// How far one button step goes.
    steps: Mutex<Steps>,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The steps of `items`, each as long as the robot needs for it.
    fn look_up(&self, items: Vec<Item>, budget: &mut Budget) -> Result<Vec<Step>, String> {
        let resolver = Arc::clone(&self.resolver.lock().unwrap_or_else(PoisonError::into_inner));
        let mut steps = Vec::new();
        expand(items, resolver.as_ref(), 0, budget, &mut steps)?;
        if self.robot.pan_tilts() {
            for step in &mut steps {
                if let Step::Move(m) = step {
                    *m = pantilt::paced(*m);
                }
            }
        }
        Ok(steps)
    }

    /// Notes that a pan-tilt camera turns until `until` at least, and answers when its turn is over. For any
    /// other robot that is now.
    fn turns_until(&self, until: Duration) -> Duration {
        let mut state = self.lock();
        if self.robot.pan_tilts() {
            state.turning_until = state.turning_until.max(until);
        }
        state.turning_until
    }

    /// Sends a step that takes `ms` with `send`. Answers when the turn of a pan-tilt camera is over: a step
    /// that reached it late is not over at the time planned for it.
    fn step<T>(&self, ms: u32, send: impl FnOnce() -> T) -> (T, Duration) {
        self.turns_until(self.clock.now() + Duration::from_millis(u64::from(ms)));
        let result = send();
        (result, self.turns_until(self.clock.now() + STILL_TURNS))
    }

    fn record(&self, record: &MoveRecord) {
        for hook in self.hooks.lock().unwrap_or_else(PoisonError::into_inner).iter() {
            hook(record.clone());
        }
    }
}

impl State {
    /// A line or macro is refused with `error`.
    fn refuse(&mut self, error: String) {
        self.refused = Some(error.clone());
        self.status.last_error = Some(error);
    }

    /// Another line or macro is taken: the refused one's error goes, and any other stays.
    fn forget_refused(&mut self) {
        if self.refused.take().is_some_and(|e| self.status.last_error.as_ref() == Some(&e)) {
            self.status.last_error = None;
        }
    }

    /// Driving ahead at `now`: queued, being sent, and the rest of the running move or wait.
    fn ahead_ms(&self, now: Duration) -> u32 {
        let queued = self.queue.iter().map(|q| q.entry.ms()).fold(0, u32::saturating_add);
        let rest = self.driving_until.max(self.hold_until).saturating_sub(now);
        let rest = u32::try_from(rest.as_millis()).unwrap_or(u32::MAX);
        queued.saturating_add(self.in_flight_ms).saturating_add(rest)
    }

    /// Nothing moves, is about to, or has moved without an answer yet, and the robot was not sent home.
    fn is_free(&self, now: Duration) -> bool {
        let status = &self.status;
        let buttons = self.pending.is_some() || status.held.is_some() || self.wanted.is_some() || self.turn.is_some();
        let halts = self.halt_pending.is_some() || self.halting.is_some();
        let moves = status.running.is_some() || !self.queue.is_empty() || self.unanswered > 0;
        let turns = now < self.turning_until;
        let holds = self.hold.is_some() || self.next_hold.is_some();
        !(buttons || halts || moves || turns || holds || status.going_home || self.needs_session) && self.ahead_ms(now) == 0
    }

    /// Forgets the queue and whatever runs: the robot is halted (or about to be).
    fn clear(&mut self, now: Duration) {
        self.queue.clear();
        self.pending = None;
        self.status.held = None;
        self.repeated = None;
        self.wanted = None;
        self.status.turning = None;
        if let Some(turn) = &mut self.turn {
            turn.ending = true;
        }
        self.generation += 1;
        self.in_flight_ms = 0;
        self.driving_until = now;
        self.hold_until = now;
        // Not `turning_until`: Port OS sends the camera the rest of a larger turn's steps after a stop too.
        self.last_action = now;
        if let Some(seq) = self.status.running.take() {
            self.status.last_done = Some(seq);
        }
        self.status.queued_ms = 0;
    }

    /// A macro is held and has begun: what is queued is its pass.
    fn repeats(&self) -> bool {
        self.hold.as_ref().is_some_and(|held| held.passes > 0)
    }

    /// What counts toward the most a new line or macro may queue. It ends a hold, whose last pass is no
    /// driving of its own: it only goes first.
    fn ahead_of_new(&self, now: Duration) -> u32 {
        if self.repeats() { 0 } else { self.ahead_ms(now) }
    }

    /// Ends a hold whose step was cut short: from there its passes would not come back to where they began.
    fn check_range(&mut self, asked: f64, turned: f64) {
        if self.repeats() && pantilt::at_the_end(asked, turned) {
            self.queue.clear();
            self.end_hold("the camera is at the end of its range");
        }
    }

    /// Ends the hold, and one that waits for it, now: what is left of its pass stays queued.
    fn end_hold(&mut self, why: &str) {
        self.next_hold = None;
        let Some(Held { name, passes, .. }) = self.hold.take().filter(|held| held.passes > 0) else { return };
        tracing::info!(name, passes, why, "the hold ended");
        self.status.hold_ended = Some(format!("{name} ended after {passes} time{}: {why}", if passes == 1 { "" } else { "s" }));
        if let Some(hook) = &self.on_hold {
            hook(HoldNews::Ended { name, passes, why: why.to_owned() });
        }
    }

    /// Once nothing of a hold's last pass is left: queues the next one when it is due, or ends the
    /// hold. Answers how long to wait first, if there is something to wait for.
    fn next_pass(&mut self, now: Duration) -> Option<Duration> {
        let free = self.driving_until.max(self.hold_until).max(self.turning_until);
        if now < free {
            return Some(free.saturating_sub(now));
        }
        let idle = now.saturating_sub(self.last_action) >= HELD_IDLE;
        let held = self.hold.as_mut()?;
        if let Some(why) = held.ending.take().or_else(|| idle.then(|| IDLE.to_owned())) {
            let next = self.next_hold.take();
            self.end_hold(&why);
            if next.is_some() {
                self.status.hold_ended = None;
            }
            self.hold = next;
            return None;
        }
        let beat = held.beat.get_or_insert(now);
        while *beat + LATE < now {
            *beat += held.every;
        }
        if now < *beat {
            return Some(beat.saturating_sub(now));
        }
        *beat += held.every;
        held.passes += 1;
        self.queue.extend(held.pass.iter().cloned().map(|entry| Queued { asked: Instant::now(), ..entry }));
        if held.passes == 1
            && let Some(hook) = &self.on_hold
        {
            hook(HoldNews::Started { name: held.name.clone(), every: held.every });
        }
        None
    }

    /// Drops everything that has not been sent.
    fn forget_wants(&mut self) {
        self.pending = None;
        self.status.held = None;
        self.wanted = None;
        self.status.turning = None;
        self.queue.clear();
        self.status.queued_ms = 0;
    }

    /// The turn of a button that has been held for [`TAP`], once a turn before it is over.
    fn due_turn(&mut self, now: Duration) -> Option<Job> {
        if self.turn.is_some() || self.wanted.as_ref().is_none_or(|w| now < w.due) {
            return None;
        }
        self.activity += 1;
        self.last_sent = now;
        Some(Job::Turn(self.generation, self.activity))
    }

    /// Lets go of a button that turns a camera, and asks for the stop of a turn it has started. The
    /// caller wakes the threads.
    fn end_turn(&mut self, now: Duration) {
        self.wanted = None;
        self.status.turning = None;
        if self.turn.as_ref().is_some_and(|turn| !turn.ending) {
            self.clear(now);
            self.halt = Halt::Stop;
            self.halt_pending = Some(Halt::Stop);
        }
    }
}

/// The controls, with a worker thread (`skydive-controls`) that sends the moves.
pub struct Controls {
    shared: Arc<Shared>,
    worker: Mutex<Option<JoinHandle<()>>>,
    /// Sends stops and go homes; `None` if it could not start (they are then sent inline).
    halter: Mutex<Option<JoinHandle<()>>>,
}

impl Controls {
    /// Starts the controls for `robot` on the real clock. The caller opens and closes the robot's
    /// session.
    #[must_use]
    pub fn start(robot: Arc<dyn Robot>) -> Controls {
        Controls::start_with_clock(robot, Arc::new(SystemClock::default()))
    }

    /// [`start`](Self::start) on `clock`.
    #[must_use]
    pub fn start_with_clock(robot: Arc<dyn Robot>, clock: Arc<dyn Clock>) -> Controls {
        Controls::start_inner(robot, clock, true)
    }

    /// [`start_with_clock`](Self::start_with_clock); without the halt thread when `with_halter` is
    /// false (as when it cannot start: tests).
    fn start_inner(robot: Arc<dyn Robot>, clock: Arc<dyn Clock>, with_halter: bool) -> Controls {
        let now = clock.now();
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                status: ControlStatus { stationary: robot.stationary(), pan_tilts: robot.pan_tilts(), ..ControlStatus::default() },
                pending: None,
                next_seq: 1,
                dropped_clicks: 0,
                refused: None,
                phase: Phase::Running,
                queue: VecDeque::new(),
                generation: 0,
                halt: Halt::Stop,
                activity: 0,
                halt_pending: None,
                halting: None,
                in_flight_ms: 0,
                driving_until: now,
                hold_until: now,
                last_action: now,
                needs_session: false,
                poll_dock: false,
                failed_halt: None,
                next_dock_poll: now,
                repeated: None,
                wanted: None,
                turn: None,
                last_sent: now,
                turning_until: now,
                unanswered: 0,
                hold: None,
                next_hold: None,
                holds: 0,
                on_hold: None,
            }),
            wake: Condvar::new(),
            hooks: Mutex::new(Vec::new()),
            clock,
            bounds: robot.bounds(),
            batch: robot.batch_limits(),
            keep_alive: robot.keep_alive(),
            step_bounds: robot.step_bounds(),
            inline_halts: AtomicBool::new(false),
            robot,
            resolver: Mutex::new(Arc::new(NoMacros)),
            speaker: Mutex::new(None),
            steps: Mutex::new(Steps::default()),
        });
        let for_worker = Arc::clone(&shared);
        let worker = std::thread::Builder::new().name("skydive-controls".into()).spawn(move || run(&for_worker));
        let worker = match worker {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "could not start the controls thread");
                let mut state = shared.lock();
                state.phase = Phase::Stopped;
                state.status.last_error = Some(format!("controls unavailable: {e}"));
                None
            }
        };
        let for_halter = Arc::clone(&shared);
        let spawned = if with_halter {
            std::thread::Builder::new().name("skydive-halt".into()).spawn(move || halter(&for_halter))
        } else {
            Err(std::io::Error::other("no halt thread asked for"))
        };
        let halter = match spawned {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "could not start the halt thread: stops are sent inline");
                shared.inline_halts.store(true, Ordering::Release);
                None
            }
        };
        Controls { shared, worker: Mutex::new(worker), halter: Mutex::new(halter) }
    }

    /// Asks for `halt` to be sent: by the halt thread, or here if there is none.
    fn send_halt(&self, halt: Halt) {
        if self.shared.inline_halts.load(Ordering::Acquire) {
            self.shared.lock().halting = Some(halt);
            do_halt(&self.shared, halt);
        } else {
            self.shared.lock().halt_pending = Some(halt);
            self.shared.wake.notify_all();
        }
    }

    /// Where `@name` and `♪name` are looked up (by default nowhere: they are refused).
    pub fn set_resolver(&self, r: Arc<dyn Resolver>) {
        *self.shared.resolver.lock().unwrap_or_else(PoisonError::into_inner) = r;
    }

    /// How far one button step goes from now on (0.3 m and 30 degrees until set).
    pub fn set_steps(&self, steps: Steps) {
        *self.shared.steps.lock().unwrap_or_else(PoisonError::into_inner) = steps;
    }

    /// How far one button step goes now (see [`Controls::set_steps`]).
    #[must_use]
    pub fn steps(&self) -> Steps {
        *self.shared.steps.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The speaker a line's or macro's sounds play on (by default none: they fail when reached).
    pub fn set_speaker(&self, s: Arc<dyn Speaker>) {
        *self.shared.speaker.lock().unwrap_or_else(PoisonError::into_inner) = Some(s);
    }

    /// The robot's bounds, as it reported them when the panel started.
    #[must_use]
    pub fn bounds(&self) -> Bounds {
        self.shared.bounds
    }

    /// What a drive button's step is fitted to (see [`Robot::step_bounds`]).
    #[must_use]
    pub fn step_bounds(&self) -> Bounds {
        self.shared.step_bounds
    }

    /// The limits a line's moves are fitted to: the robot's bounds.
    #[must_use]
    pub fn limits(&self) -> Limits {
        Limits::from(&self.shared.bounds)
    }

    /// Notes an action of the model (any input): a line keeps driving while the model acts.
    pub fn action(&self) {
        let now = self.shared.clock.now();
        self.shared.lock().last_action = now;
    }

    /// How long ago that was.
    #[must_use]
    pub fn idle(&self) -> Duration {
        self.shared.clock.now().saturating_sub(self.shared.lock().last_action)
    }

    /// Presses drive button `m`: one step now (or right after the running step), then more while
    /// it stays held. Pressing the button already held does nothing (key repeat). A press takes
    /// over a queued line or macro, and abandons a trip home.
    pub fn press(&self, m: Motion) {
        self.press_as(m, true);
    }

    /// A press that holds `m` (`hold`), or a click: a press and its release under one lock, so the
    /// worker never sees a click's button held and cannot repeat it, however late the caller's
    /// thread runs again.
    fn press_as(&self, m: Motion, hold: bool) {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        state.last_action = now;
        if state.phase != Phase::Running || state.status.held == Some(m) {
            if !hold && state.status.held == Some(m) {
                state.status.held = None;
            }
            return;
        }
        state.end_hold(ANOTHER_MOVE);
        state.end_turn(now);
        state.queue.clear();
        state.status.going_home = false;
        state.status.queued_ms = state.ahead_ms(now);
        state.status.held = hold.then_some(m);
        state.repeated = None;
        if state.pending.is_some() {
            state.dropped_clicks += 1;
            tracing::debug!(motion = ?m, "a step is already pending: press dropped");
        } else {
            state.pending = Some((m, Instant::now()));
        }
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Releases drive button `m`: no step after the one running (or pending from the press). A
    /// hold that has gone past its first step also stops the robot where it is (`stop-session`),
    /// so it does not drive on for the rest of a step after the button came up (up to a second on
    /// a robot whose shortest move is 1 s, plus about half a second to stop). A press shorter than
    /// a step still drives the whole step, as a click does; a line queued meanwhile is left alone.
    pub fn release(&self, m: Motion) {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        if state.status.held != Some(m) {
            return;
        }
        state.status.held = None;
        let stop_now = state.repeated == Some(m) && state.pending.is_none() && state.queue.is_empty() && state.status.running.is_some();
        state.repeated = None;
        if !stop_now {
            return;
        }
        tracing::debug!(motion = ?m, "a hold released mid-step: the robot stops where it is");
        state.clear(now);
        state.halt = Halt::Stop;
        drop(state);
        self.send_halt(Halt::Stop);
    }

    /// One step of `m`: a press and its release, taken at once (a click never holds the button).
    pub fn click(&self, m: Motion) {
        self.press_as(m, false);
    }

    /// Presses a button that turns a pan-tilt camera `way` ([`Robot::turns_on`]): held for [`TAP`], it
    /// turns the camera until [`Controls::release_turn`]. Like [`Controls::press`] it takes over a queued
    /// line or macro, and pressing it again does nothing.
    pub fn press_turn(&self, way: Direction) {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        state.last_action = now;
        if state.phase != Phase::Running || state.status.turning == Some(way) {
            return;
        }
        state.end_hold(ANOTHER_MOVE);
        state.end_turn(now);
        state.queue.clear();
        state.status.held = None;
        state.repeated = None;
        state.status.going_home = false;
        state.status.queued_ms = state.ahead_ms(now);
        state.status.turning = Some(way);
        state.wanted = Some(Wanted { way, pressed: Instant::now(), due: now + TAP });
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Releases the button of [`Controls::press_turn`]: the camera stops where it is. True when it had
    /// not begun to turn: a tap, for which the caller takes one step.
    #[must_use]
    pub fn release_turn(&self, way: Direction) -> bool {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        if state.status.turning != Some(way) {
            return false;
        }
        let tap = state.wanted.is_some();
        state.end_turn(now);
        drop(state);
        self.shared.wake.notify_all();
        tap
    }

    /// Releases whatever is held and drops a pending click: no new step is sent (the running one
    /// still finishes; a queued line is left alone), and a camera turned by a held button stops.
    pub fn release_all(&self) {
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        state.end_turn(now);
        self.shared.wake.notify_all();
        state.status.held = None;
        state.pending = None;
    }

    /// Queues a move line (spec 3.3): its moves, waits, macros and sounds, after what is queued.
    ///
    /// # Errors
    /// The first bad token, an unknown macro or sound, or the token that would take the queue past
    /// 6 s, or a minute on a pan-tilt camera, which drives nowhere ("queue full"). A refused line
    /// queues nothing; the error also shows as `last_error`.
    pub fn run_line(&self, text: &str) -> Result<(), LineError> {
        let result = self.queue_line(text);
        if let Err(e) = &result {
            self.shared.lock().refuse(e.to_string());
        }
        result
    }

    fn queue_line(&self, text: &str) -> Result<(), LineError> {
        let ending = || LineError { index: 0, token: text.split_whitespace().next().unwrap_or_default().to_owned(), reason: ENDING.into() };
        if self.shared.lock().phase != Phase::Running {
            return Err(ending());
        }
        let limits = self.limits();
        parse_line(text, &limits)?;
        let pan_tilts = self.shared.robot.pan_tilts();
        let cap_ms = if pan_tilts { MACRO_CAP_MS } else { QUEUE_CAP_MS };
        let mut budget = Budget::default();
        let mut tokens = Vec::new();
        for (index, tok) in text.split_whitespace().enumerate().take(MAX_TOKENS) {
            let refuse = |reason: String| LineError { index, token: tok.to_owned(), reason };
            let items = compile_token(tok, &limits).map_err(refuse)?;
            let steps = self.shared.look_up(items, &mut budget).map_err(refuse)?;
            tokens.push((index, tok, steps));
        }
        let asked = Instant::now();
        let mut state = self.shared.lock();
        // Read under the lock: the line's idle time counts from when it is queued, not from before a wait for it.
        let now = self.shared.clock.now();
        // The run may have ended while the line was being looked up.
        if state.phase != Phase::Running {
            return Err(ending());
        }
        let mut total = state.ahead_of_new(now);
        for (index, tok, steps) in &tokens {
            total = total.saturating_add(steps_ms(steps));
            if total > cap_ms {
                return Err(LineError {
                    index: *index,
                    token: (*tok).to_owned(),
                    reason: format!("queue full: {} s of moves and waits, at most {} s", secs(total), secs(cap_ms)),
                });
            }
        }
        let labelled = tokens.into_iter().flat_map(|(_, tok, steps)| steps.into_iter().map(move |s| (tok.to_owned(), s)));
        // Nothing drives off when a model goes quiet over a camera's line, so it is never dropped.
        let entries = entries(labelled, self.shared.batch, !pan_tilts, asked);
        enqueue(&mut state, entries, now);
        drop(state);
        self.shared.wake.notify_all();
        Ok(())
    }

    /// Forgets the error of a refused line or macro: another line has been taken since. An error of
    /// the robot's stays.
    pub fn forget_refused(&self) {
        self.shared.lock().forget_refused();
    }

    /// Queues a macro's items (already looked up, at its scale) after what is queued. A macro may
    /// queue up to 60 s and is never dropped for want of an action.
    ///
    /// # Errors
    /// An unknown macro or sound inside it, or more than 60 s queued ("queue full"). The error
    /// also shows as `last_error`.
    pub fn run_macro(&self, items: Vec<Item>) -> Result<(), String> {
        self.run_macro_within(items, MACRO_CAP_MS)
    }

    /// Queues a macro's items as [`Controls::run_macro`] does, up to `cap_ms` of moves and waits queued:
    /// the macro's own cap ([`MACRO_CAP_MS`], or [`NESTED_MACRO_CAP_MS`] for a word).
    ///
    /// # Errors
    /// An unknown macro or sound inside it, or more than `cap_ms` queued ("queue full"). The error
    /// also shows as `last_error`.
    pub fn run_macro_within(&self, items: Vec<Item>, cap_ms: u32) -> Result<(), String> {
        self.queue_macro(items, cap_ms, false).map(drop)
    }

    /// Queues a macro's items as [`Controls::run_macro_within`] does, but only if the robot is free: it takes
    /// over no move, no hold, no button held and no trip home, nor does it leave the dock. `false` when it is
    /// not free. For what goes on by itself: this is no action of the model's.
    ///
    /// # Errors
    /// As [`Controls::run_macro_within`].
    pub fn run_if_free(&self, items: Vec<Item>, cap_ms: u32) -> Result<bool, String> {
        self.queue_macro(items, cap_ms, true)
    }

    /// Whether the items were queued: always, unless they are to be only `if_free`.
    fn queue_macro(&self, items: Vec<Item>, cap_ms: u32, if_free: bool) -> Result<bool, String> {
        if self.shared.lock().phase != Phase::Running {
            self.shared.lock().status.last_error = Some(ENDING.into());
            return Err(ENDING.into());
        }
        let result = self.shared.look_up(items, &mut Budget::default()).and_then(|steps| {
            let now = self.shared.clock.now();
            let mut state = self.shared.lock();
            // The run may have ended while the macro was being looked up.
            if state.phase != Phase::Running {
                return Err(ENDING.to_owned());
            }
            if if_free && !state.is_free(now) {
                return Ok(false);
            }
            let total = state.ahead_of_new(now).saturating_add(steps_ms(&steps));
            if total > cap_ms {
                return Err(format!("queue full: {} s of moves and waits, at most {} s", secs(total), secs(cap_ms)));
            }
            let entries = entries(steps.into_iter().map(|s| ("macro".to_owned(), s)), self.shared.batch, false, Instant::now());
            if if_free {
                state.queue.extend(entries);
            } else {
                enqueue(&mut state, entries, now);
            }
            Ok(true)
        });
        match &result {
            Ok(_) => self.shared.wake.notify_all(),
            Err(e) => self.shared.lock().refuse(e.clone()),
        }
        result
    }

    /// Holds macro `name`: repeats `items` (already looked up, at their scale), a pass every `every`, until
    /// something ends it: [`Controls::release_hold`], a stop, any other move, an error of the robot's, the end
    /// of a camera's range, the end of the run, or five minutes without an [`action`](Self::action). The next
    /// pass begins only when the last one is over; one that takes longer than `every` leaves beats out.
    /// Another hold takes over once the pass running is over. Answers with the hold's id ([`Holding::id`]).
    ///
    /// # Errors
    /// The run is ending or stationary, an unknown macro or sound, more than 60 s, or a move this robot
    /// cannot make. The error also shows as `last_error`.
    pub fn hold(&self, name: &str, items: Vec<Item>, every: Duration) -> Result<u64, String> {
        self.hold_after(None, name, items, every)
    }

    /// [`Controls::hold`], the first pass after `wait`, or some passes later while the robot is not free. The
    /// macro that is held already goes on and only takes the new beat, and an id that is new too.
    ///
    /// # Errors
    /// As [`Controls::hold`].
    pub fn hold_after(&self, wait: Option<Duration>, name: &str, items: Vec<Item>, every: Duration) -> Result<u64, String> {
        let steps = self.shared.look_up(items, &mut Budget::default()).and_then(|steps| self.can_hold(steps));
        let now = self.shared.clock.now();
        let mut state = self.shared.lock();
        let steps = match steps {
            Ok(steps) if state.phase == Phase::Running => steps,
            refused => {
                let why = refused.err().unwrap_or_else(|| ENDING.to_owned());
                state.refuse(why.clone());
                return Err(why);
            }
        };
        let pass = entries(steps.into_iter().map(|s| (name.to_owned(), s)), self.shared.batch, false, Instant::now());
        let beat = wait.map(|wait| now + wait);
        state.holds += 1;
        let id = state.holds;
        if state.next_hold.is_none()
            && let Some(held) = &mut state.hold
            && held.name == name
            && held.ending.is_none()
        {
            (held.id, held.every, held.beat) = (id, every, beat.or(held.beat));
            drop(state);
            self.shared.wake.notify_all();
            return Ok(id);
        }
        let new = Held { id, name: name.to_owned(), pass, every, beat, passes: 0, ending: None };
        take_over(&mut state, now);
        state.status.hold_ended = None;
        match &mut state.hold {
            Some(held) if held.passes > 0 => {
                held.ending = Some("another hold was started".into());
                state.next_hold = Some(new);
            }
            _ => state.hold = Some(new),
        }
        drop(state);
        self.shared.wake.notify_all();
        Ok(id)
    }

    /// Whether this robot can make every one of `steps`, before the first pass begins.
    fn can_hold(&self, steps: Vec<Step>) -> Result<Vec<Step>, String> {
        let ms = steps_ms(&steps);
        if self.shared.robot.stationary() {
            return Err("this run is stationary: nothing moves".into());
        }
        if ms > MACRO_CAP_MS {
            return Err(format!("too long to hold: {} s, at most {} s", secs(ms), secs(MACRO_CAP_MS)));
        }
        for step in &steps {
            match step {
                Step::Move(m) if self.shared.robot.pan_tilts() => pantilt::pan_of(*m).map(|_| ()).map_err(|e| e.to_string())?,
                Step::Tilt(_) if !self.shared.robot.pan_tilts() => return Err("this robot does not tilt".into()),
                _ => {}
            }
        }
        Ok(steps)
    }

    /// Lets go of the hold: the pass it is in finishes, and no other begins. `why` is told when it ends.
    pub fn release_hold(&self, why: &str) {
        let mut state = self.shared.lock();
        state.next_hold = None;
        match &mut state.hold {
            Some(held) if held.passes > 0 => held.ending = Some(why.to_owned()),
            _ => state.hold = None,
        }
        drop(state);
        self.shared.wake.notify_all();
    }

    /// Calls `f` when a hold's first pass begins and when the hold ends. It is called under the controls'
    /// lock: it must not call them.
    pub fn on_hold(&self, f: impl Fn(HoldNews) + Send + 'static) {
        self.shared.lock().on_hold = Some(Box::new(f));
    }

    /// STOP: clears the queue, then halts the robot at once (`stop-session`, from the halt
    /// thread), without waiting for a running move's reply; it returns without waiting for the
    /// network. The robot stays in remote control.
    pub fn stop(&self) {
        self.stop_because("STOP");
    }

    /// [`Controls::stop`], with why a hold that it ends has ended.
    pub fn stop_because(&self, why: &str) {
        let now = self.shared.clock.now();
        {
            let mut state = self.shared.lock();
            state.end_hold(why);
            state.clear(now);
            state.halt = Halt::Stop;
            state.status.going_home = false;
        }
        self.send_halt(Halt::Stop);
    }

    /// The end of a run: clears the queue, takes nothing new from then on (presses, lines, macros
    /// and go home are refused) and halts the robot (`stop-session`), sent here and waited for so
    /// the caller can note how it went; true when it was sent. A robot sent home (out of remote
    /// control, on its way to the dock) gets no stop: it would only get in the way; unless its go
    /// home failed, when it may still be driving. The robot stays
    /// in remote control; [`Controls::shutdown`] comes next.
    ///
    /// # Errors
    /// The robot did not take the stop (it also shows as `last_error`).
    pub fn stop_for_good(&self) -> Result<bool, RobotError> {
        let now = self.shared.clock.now();
        {
            let mut state = self.shared.lock();
            state.end_hold("the run is ending");
            state.clear(now);
            state.phase = state.phase.max(Phase::Ending);
            if state.needs_session && state.failed_halt != Some(Halt::Home) {
                return Ok(false);
            }
            state.halt = Halt::Stop;
            state.status.going_home = false;
            state.halting = Some(Halt::Stop);
        }
        let result = halt_robot(&self.shared);
        {
            let mut state = self.shared.lock();
            state.halting = None;
            if let Err(e) = &result {
                state.status.last_error = Some(format!("stop: {e}"));
            }
        }
        self.shared.wake.notify_all();
        result.map(|()| true)
    }

    /// GO HOME: clears the queue, then stops, leaves remote control and sends the robot to its
    /// dock. `going_home` shows until the robot says it is docked (or the next drive); the next
    /// drive enters remote control again.
    pub fn go_home(&self) {
        let now = self.shared.clock.now();
        {
            let mut state = self.shared.lock();
            if state.phase != Phase::Running {
                return;
            }
            state.end_hold(ANOTHER_MOVE);
            state.clear(now);
            state.halt = Halt::Home;
            state.status.going_home = true;
            state.needs_session = true;
            state.poll_dock = true;
            state.next_dock_poll = now + DOCK_POLL;
        }
        self.send_halt(Halt::Home);
    }

    /// What the controls are doing now.
    #[must_use]
    pub fn status(&self) -> ControlStatus {
        let now = self.shared.clock.now();
        let state = self.shared.lock();
        let mut status = state.status.clone();
        status.queued_ms = state.ahead_ms(now);
        status.holding = state.next_hold.as_ref().or(state.hold.as_ref()).map(|held| Holding {
            id: held.id,
            name: held.name.clone(),
            passes: held.passes,
            releasing: held.ending.is_some(),
        });
        status
    }

    /// The `seq` of the last move whose reply came: pictures taken after it show its result.
    #[must_use]
    pub fn acknowledged(&self) -> Option<u64> {
        self.shared.lock().status.last_done
    }

    /// How many presses were dropped because a step was already pending.
    #[must_use]
    pub fn dropped_clicks(&self) -> u64 {
        self.shared.lock().dropped_clicks
    }

    /// Calls `f` with every move once its reply comes (on the controls thread: keep it short).
    pub fn on_move(&self, f: impl Fn(MoveRecord) + Send + 'static) {
        self.shared.hooks.lock().unwrap_or_else(PoisonError::into_inner).push(Box::new(f));
    }

    /// Sends no new move, waits for the one being sent to reply (and for a stop or go home asked
    /// for to be sent, also one that reply asks for) and stops the threads. This alone does not halt the robot (a running move
    /// or batch would finish): at the end of a run, [`Controls::stop_for_good`] first. A batch's
    /// reply is not waited for.
    pub fn shutdown(&self) {
        {
            let mut state = self.shared.lock();
            state.phase = Phase::Stopped;
            state.end_hold("the run is ending");
            state.pending = None;
            state.status.held = None;
            state.queue.clear();
            // Unlike a move, a turn would not end by itself.
            state.end_turn(self.shared.clock.now());
        }
        self.shared.wake.notify_all();
        let worker = self.worker.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(handle) = worker
            && handle.join().is_err()
        {
            tracing::error!("the controls thread panicked");
        }
        let halter = self.halter.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(handle) = halter
            && handle.join().is_err()
        {
            tracing::error!("the halt thread panicked");
        }
        // The worker's last reply may have asked for a halt after the halt thread ended.
        let owed = {
            let mut state = self.shared.lock();
            let owed = state.halt_pending.take();
            state.halting = owed;
            owed
        };
        if let Some(halt) = owed {
            do_halt(&self.shared, halt);
        }
    }
}

impl Drop for Controls {
    fn drop(&mut self) {
        self.shutdown();
    }
}

/// Adds a line's or macro's entries, after what is left of a hold's pass.
fn enqueue(state: &mut State, entries: Vec<Queued>, now: Duration) {
    state.end_hold(ANOTHER_MOVE);
    take_over(state, now);
    state.queue.extend(entries);
    state.status.queued_ms = state.ahead_ms(now);
}

/// A line, macro or hold takes over a held button and abandons a trip home.
fn take_over(state: &mut State, now: Duration) {
    state.forget_refused();
    state.end_turn(now);
    state.last_action = now;
    state.pending = None;
    state.status.held = None;
    state.status.going_home = false;
}

/// What one line or macro may still expand to: items left, and the sounds already looked up (a
/// sound played many times is made once).
struct Budget {
    left: usize,
    sounds: HashMap<String, Arc<Vec<i16>>>,
}

impl Default for Budget {
    fn default() -> Self {
        Budget { left: MAX_EXPANDED, sounds: HashMap::new() }
    }
}

/// `items` with every macro and sound looked up, nested at most [`MAX_DEPTH`] deep. Each item
/// looked at takes one from `budget`: past [`MAX_EXPANDED`] in all it is refused as too long.
fn expand(items: Vec<Item>, resolver: &dyn Resolver, depth: usize, budget: &mut Budget, out: &mut Vec<Step>) -> Result<(), String> {
    for item in items {
        budget.left = budget.left.checked_sub(1).ok_or_else(too_long_expanded)?;
        match item {
            Item::Move(m) => out.push(Step::Move(m)),
            Item::Wait(ms) => out.push(Step::Wait(ms)),
            Item::Tilt(degrees) => out.push(Step::Tilt(degrees)),
            Item::Sound(name) => {
                let pcm = if let Some(pcm) = budget.sounds.get(&name) {
                    Arc::clone(pcm)
                } else {
                    let pcm = Arc::new(resolver.sound(&name)?);
                    budget.sounds.insert(name, Arc::clone(&pcm));
                    pcm
                };
                out.push(Step::Sound(pcm));
            }
            Item::Macro { name, scale } => {
                if depth >= MAX_DEPTH {
                    return Err(format!("macros nest more than {MAX_DEPTH} deep at @{name}"));
                }
                expand(resolver.moves(&name, scale)?, resolver, depth + 1, budget, out)?;
            }
        }
    }
    Ok(())
}

fn steps_ms(steps: &[Step]) -> u32 {
    steps
        .iter()
        .map(|s| match s {
            Step::Move(m) => m.duration_ms,
            Step::Wait(ms) => *ms,
            Step::Sound(_) => 0,
            Step::Tilt(degrees) => pantilt::turn_ms(*degrees),
        })
        .fold(0, u32::saturating_add)
}

/// Milliseconds as seconds with one decimal, for messages.
fn secs(ms: u32) -> String {
    format!("{:.1}", f64::from(ms) / 1000.0)
}

/// Queue entries for labelled steps: consecutive moves become batches, each within the robot's
/// batch limits, when it offers them.
fn entries(steps: impl Iterator<Item = (String, Step)>, batch: Option<BatchLimits>, from_line: bool, asked: Instant) -> Vec<Queued> {
    let mut out: Vec<Queued> = Vec::new();
    for (label, step) in steps {
        let entry = match step {
            Step::Move(m) => {
                if let Some(limits) = batch
                    && let Some(Queued { entry: Entry::Moves(moves), label: last, .. }) = out.last_mut()
                    && moves.len() < limits.max_moves as usize
                    && Entry::Moves(moves.clone()).ms().saturating_add(m.duration_ms) <= limits.max_ms
                {
                    moves.push(m);
                    if !last.ends_with(label.as_str()) {
                        last.push(' ');
                        last.push_str(&label);
                    }
                    continue;
                }
                Entry::Moves(vec![m])
            }
            Step::Wait(ms) => Entry::Wait(ms),
            Step::Sound(pcm) => Entry::Sound(pcm),
            Step::Tilt(degrees) => Entry::Tilt(degrees),
        };
        out.push(Queued { entry, label, from_line, asked });
    }
    out
}

/// What the worker does next.
enum Job {
    /// A button's step (button, when pressed), under the halt generation and activity given.
    Step(Motion, Instant, u64, u64),
    /// The turn of the button held ([`State::wanted`]), under the halt generation and activity given.
    Turn(u64, u64),
    /// A queued entry, sent under the halt generation and activity given.
    Send(Queued, u64, u64),
    /// Ask a robot going home whether it is docked.
    PollDocked,
    /// A zero move that keeps an idle robot in remote control.
    KeepAlive,
}

/// A keep-alive's length: 1 s where the robot allows it (Port OS sends a whole second as one
/// robot command, answered on accept; a shorter move ends with a robot stop, which does not keep
/// remote control alive), else the nearest it allows.
fn keep_alive_ms(l: &Limits) -> u32 {
    let step = l.step_ms.max(1);
    (KEEP_ALIVE_MS.div_ceil(step) * step).clamp(l.min_ms, l.max_ms)
}

/// The keep-alive length asked for: see [`keep_alive_ms`].
const KEEP_ALIVE_MS: u32 = 1000;

/// The worker: waits for something to do, does it, records the reply.
fn run(shared: &Arc<Shared>) {
    while let Some(job) = next_job(shared) {
        match job {
            Job::Step(motion, pressed, generation, activity) => send_step(shared, motion, pressed, generation, activity),
            Job::Turn(generation, activity) => send_turn(shared, generation, activity),
            Job::Send(queued, generation, activity) => send_entry(shared, queued, generation, activity),
            Job::KeepAlive => {
                let zero = MoveCmd { velocity: 0.0, omega: 0.0, duration_ms: keep_alive_ms(&Limits::from(&shared.bounds)) };
                if let Err(e) = shared.robot.send_move(0, zero) {
                    tracing::debug!(error = %e, "the keep-alive move failed");
                }
            }
            Job::PollDocked => {
                let docked = shared.robot.docked();
                let mut state = shared.lock();
                match docked {
                    Ok(Some(true)) => {
                        state.status.going_home = false;
                        state.poll_dock = false;
                    }
                    Ok(Some(false)) | Err(_) => {}
                    Ok(None) => state.poll_dock = false,
                }
            }
        }
        shared.wake.notify_all();
    }
}

/// Waits until there is a job, or `None` once shutting down.
#[allow(clippy::too_many_lines)] // one decision, read top to bottom
fn next_job(shared: &Shared) -> Option<Job> {
    let mut state = shared.lock();
    loop {
        if state.phase == Phase::Stopped {
            return None;
        }
        let now = shared.clock.now();
        // A chained move that ran out is done.
        if state.turn.is_none()
            && now >= state.driving_until
            && let Some(seq) = state.status.running.take()
        {
            state.status.last_done = Some(seq);
        }
        if shared.inline_halts.load(Ordering::Acquire)
            && let Some(halt) = state.halt_pending.take()
        {
            // No halt thread: a halt a reply asked for is sent here, before anything new.
            state.halting = Some(halt);
            drop(state);
            do_halt(shared, halt);
            state = shared.lock();
            continue;
        }
        if state.halt_pending.is_some() || state.halting.is_some() {
            // Nothing new goes to the robot before a stop or go home is answered.
            state = shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
            continue;
        }
        let wants = state.pending.is_some() || state.status.held.is_some() || state.wanted.is_some() || !state.queue.is_empty();
        if state.phase != Phase::Running && wants {
            // The run is ending: no step and no queued entry goes out any more.
            state.forget_wants();
            continue;
        }
        if (state.pending.is_some() || state.status.held.is_some() || state.wanted.is_some()) && now < state.turning_until {
            let left = state.turning_until.saturating_sub(now);
            state = wait(shared, state, Some(left));
            continue;
        }
        let first = state.pending.take();
        if first.is_none()
            && let Some(m) = state.status.held
        {
            state.repeated = Some(m);
        }
        if let Some((motion, pressed)) = first.or_else(|| state.status.held.map(|m| (m, Instant::now()))) {
            state.activity += 1;
            state.last_sent = now;
            return Some(Job::Step(motion, pressed, state.generation, state.activity));
        }
        if let Some(job) = state.due_turn(now) {
            return Some(job);
        }
        if state.turn.is_some() || state.wanted.is_some() {
            // The camera turns until something ends it, or a held button may still be a tap.
            let left = state.wanted.as_ref().map(|w| w.due.saturating_sub(now));
            state = wait(shared, state, left);
            continue;
        }
        if state.queue.iter().any(|q| q.from_line) && now.saturating_sub(state.last_action) >= IDLE_DROP {
            state.queue.retain(|q| !q.from_line);
            state.status.last_error = Some("dropped the rest of the line: no action for 10 s".into());
            tracing::info!("the model made no action for 10 s: the rest of the line is dropped");
            continue;
        }
        let left = if let Some(front) = state.queue.front() {
            if let Entry::Wait(ms) = front.entry {
                state.hold_until = now.max(state.driving_until) + Duration::from_millis(u64::from(ms));
                state.queue.pop_front();
                continue;
            }
            let due = state.driving_until.saturating_sub(LEAD).max(state.hold_until).max(state.turning_until);
            if now >= due {
                if let Some(queued) = state.queue.pop_front() {
                    state.in_flight_ms = queued.entry.ms();
                    if matches!(queued.entry, Entry::Moves(_)) {
                        state.activity += 1;
                        state.last_sent = now;
                    }
                    return Some(Job::Send(queued, state.generation, state.activity));
                }
                continue;
            }
            Some(due.saturating_sub(now))
        } else if state.hold.is_some() && state.unanswered > 0 {
            None
        } else if state.hold.is_some() {
            let left = state.next_pass(now);
            if left.is_none() {
                continue;
            }
            left
        } else if state.status.going_home && state.poll_dock {
            if now >= state.next_dock_poll {
                state.next_dock_poll = now + DOCK_POLL;
                return Some(Job::PollDocked);
            }
            Some(state.next_dock_poll.saturating_sub(now))
        } else if state.status.running.is_some() {
            Some(state.driving_until.saturating_sub(now))
        } else if let Some(every) =
            shared.keep_alive.filter(|_| state.phase == Phase::Running && !state.needs_session && !state.status.going_home)
        {
            // Idle and in remote control: nothing a zero move could take over.
            let due = state.last_sent + every;
            if now >= due {
                state.last_sent = now;
                return Some(Job::KeepAlive);
            }
            Some(due.saturating_sub(now))
        } else {
            None
        };
        state = wait(shared, state, left);
    }
}

/// Waits until woken, or for `left` of the controls' clock.
fn wait<'a>(shared: &'a Shared, state: MutexGuard<'a, State>, left: Option<Duration>) -> MutexGuard<'a, State> {
    match left {
        Some(d) => {
            let real = shared.clock.block_for(d);
            shared.wake.wait_timeout(state, real).unwrap_or_else(PoisonError::into_inner).0
        }
        None => shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner),
    }
}

/// Enters remote control again after go home, if needed. A failure shows and ends the queue.
fn enter_again(shared: &Shared) -> bool {
    if !shared.lock().needs_session {
        return true;
    }
    match shared.robot.start_session() {
        Ok(()) => {
            let mut state = shared.lock();
            state.needs_session = false;
            state.poll_dock = false;
            true
        }
        Err(e) => {
            tracing::warn!(error = %e, "remote control did not start again");
            let mut state = shared.lock();
            state.status.last_error = Some(format!("remote control: {e}"));
            state.end_hold(&format!("remote control: {e}"));
            state.status.held = None;
            state.wanted = None;
            state.status.turning = None;
            state.queue.clear();
            state.in_flight_ms = 0;
            false
        }
    }
}

/// The halt thread: sends each stop or go home asked for, until shutdown (a halt asked for
/// before it is still sent).
fn halter(shared: &Shared) {
    loop {
        let halt = {
            let mut state = shared.lock();
            loop {
                if let Some(halt) = state.halt_pending.take() {
                    state.halting = Some(halt);
                    break halt;
                }
                if state.phase == Phase::Stopped {
                    return;
                }
                state = shared.wake.wait(state).unwrap_or_else(PoisonError::into_inner);
            }
        };
        do_halt(shared, halt);
    }
}

/// Sends `halt` (the caller set `halting`), then lets the worker go on.
fn do_halt(shared: &Shared, halt: Halt) {
    let (result, what) = match halt {
        Halt::Stop => (halt_robot(shared), "stop"),
        Halt::Home => {
            // Going home ends whatever a robot does; a camera refuses it and would go on turning.
            if shared.lock().turn.is_some()
                && let Err(e) = halt_robot(shared)
            {
                tracing::warn!(error = %e, "the camera's turn was not stopped");
            }
            (shared.robot.go_home(), "go home")
        }
    };
    let mut state = shared.lock();
    state.halting = None;
    state.failed_halt = result.is_err().then_some(halt);
    if let Err(e) = result {
        tracing::warn!(error = %e, what, "halt failed");
        state.status.last_error = Some(format!("{what}: {e}"));
    }
    drop(state);
    shared.wake.notify_all();
}

/// Stops the robot, and with it the turn a camera makes, which is then over and recorded. One that
/// has not been answered yet is not: this stop may have come before it, and its answer asks for another.
fn halt_robot(shared: &Shared) -> Result<(), RobotError> {
    let turn = shared.lock().turn.as_ref().map(|t| (t.seq, t.way, t.answered));
    let Some((seq, way, answered)) = turn else { return shared.robot.stop() };
    // A second stop does no harm, and without one the camera goes on to the end of its range.
    let stopped = shared.robot.stop_turn(seq, way).or_else(|e| {
        tracing::warn!(seq, error = %e, "the camera's stop failed: sent again");
        shared.robot.stop_turn(seq, way)
    });
    let over = {
        let mut state = shared.lock();
        if let (Some(turn), Ok(moved)) = (&mut state.turn, &stopped) {
            turn.turned += if way.pans() { moved.turned_deg } else { moved.tilted_deg };
        }
        state.turn.take_if(|turn| answered && turn.seq == seq)
    };
    if let Some(turn) = over {
        let (turned_deg, tilted_deg) = if way.pans() { (turn.turned, 0.0) } else { (0.0, turn.turned) };
        record_turn(shared, &turn, stopped.clone().map(|moved| Moved { turned_deg, tilted_deg, ..moved }));
    }
    stopped.map(|_| ())
}

/// Notes a turn that is over. A pan counts as a button step as long as it went, so that REC keeps it.
fn record_turn(shared: &Shared, turn: &Turn, result: Result<Moved, RobotError>) {
    let mut steps = *shared.steps.lock().unwrap_or_else(PoisonError::into_inner);
    let motion = match (turn.way, &result) {
        (Direction::Left, Ok(moved)) if moved.turned_deg >= 1.0 => Some(Motion::TurnLeft),
        (Direction::Right, Ok(moved)) if moved.turned_deg <= -1.0 => Some(Motion::TurnRight),
        _ => None,
    };
    if let (Some(_), Ok(moved)) = (motion, &result) {
        steps.turn_deg = moved.turned_deg.abs().round();
    }
    let what = format!("{} (held)", turn_label(turn.way));
    shared.record(&MoveRecord {
        seq: turn.seq,
        motion,
        steps,
        held: true,
        what,
        pressed: turn.pressed,
        sent: turn.sent,
        done: Instant::now(),
        result,
    });
}

/// The label of the button that turns a camera `way`.
fn turn_label(way: Direction) -> &'static str {
    match way {
        Direction::Up => "Tilt up",
        Direction::Down => "Tilt down",
        Direction::Left => Motion::TurnLeft.label(),
        Direction::Right => Motion::TurnRight.label(),
    }
}

/// Starts the turn of a held button. A release that came while it was on its way stops it again.
fn send_turn(shared: &Shared, generation: u64, activity: u64) {
    if !enter_again(shared) {
        put_back(&mut shared.lock(), activity);
        return;
    }
    let (seq, way) = {
        let now = shared.clock.now();
        let mut state = shared.lock();
        // Let go, stopped or pressed anew before this went out: it is not sent.
        let wanted = if state.generation == generation { state.wanted.take_if(|w| now >= w.due) } else { None };
        let Some(Wanted { way, pressed, .. }) = wanted else {
            put_back(&mut state, activity);
            return;
        };
        let seq = state.next_seq;
        state.next_seq += 1;
        state.status.running = Some(seq);
        state.turn = Some(Turn { seq, way, pressed, sent: Instant::now(), answered: false, ending: false, turned: 0.0 });
        (seq, way)
    };
    let started = shared.robot.start_turn(seq, way);
    let failed = {
        let mut state = shared.lock();
        let halted = halted_since(&mut state, generation, activity);
        match started {
            Ok(()) => {
                if let Some(turn) = &mut state.turn {
                    turn.answered = true;
                }
                if !halted {
                    state.status.last_error = None;
                }
                None
            }
            Err(e) => {
                tracing::warn!(seq, ?way, error = %e, "the camera did not say that it turns");
                state.status.last_error = Some(e.to_string());
                if answered(&e) {
                    state.status.last_done = Some(seq);
                }
                if !halted {
                    state.status.running = None;
                    state.status.turning = None;
                }
                if matches!(e, RobotError::OutcomeUnknown(_)) {
                    // It may turn all the same, and nothing else would stop it: a camera refuses to go
                    // home. The turn is over, and recorded, once that stop is answered.
                    state.halt = Halt::Stop;
                    state.halt_pending = Some(Halt::Stop);
                    if let Some(turn) = &mut state.turn {
                        (turn.answered, turn.ending) = (true, true);
                    }
                    None
                } else {
                    state.turn.take().map(|turn| (turn, e))
                }
            }
        }
    };
    shared.wake.notify_all();
    if let Some((turn, e)) = failed {
        record_turn(shared, &turn, Err(e));
    }
}

/// After the reply of a send started under `generation` and `activity`: if a stop or go home
/// came while it was out and nothing newer was sent since, asks for the same halt again (the send
/// may have reached the robot after it). Says whether a halt came.
fn halted_since(state: &mut State, generation: u64, activity: u64) -> bool {
    if state.generation == generation {
        return false;
    }
    if state.activity == activity {
        state.halt_pending = Some(state.halt);
    }
    true
}

/// A job started under `activity` sent nothing after all: a late reply of what went before it
/// may still repeat a halt.
fn put_back(state: &mut State, activity: u64) {
    if state.activity == activity {
        state.activity = activity.saturating_sub(1);
    }
}

/// One button step: sent and waited for.
fn send_step(shared: &Shared, motion: Motion, pressed: Instant, generation: u64, activity: u64) {
    if !enter_again(shared) {
        put_back(&mut shared.lock(), activity);
        return;
    }
    let seq = {
        let mut state = shared.lock();
        if state.generation != generation {
            // A stop or go home came before this went out (while remote control started again):
            // it is not sent.
            put_back(&mut state, activity);
            return;
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        state.status.running = Some(seq);
        seq
    };
    let sent = Instant::now();
    let configured = *shared.steps.lock().unwrap_or_else(PoisonError::into_inner);
    let cmd = step_with(motion, &shared.step_bounds, configured);
    let steps = steps_sent(motion, &cmd, configured);
    let cmd = if shared.robot.pan_tilts() { pantilt::paced(cmd) } else { cmd };
    let (result, until) = shared.step(cmd.duration_ms, || shared.robot.move_and_wait(seq, cmd));
    let done = Instant::now();
    {
        let now = shared.clock.now();
        let mut state = shared.lock();
        if halted_since(&mut state, generation, activity) {
            drop(state);
            shared.wake.notify_all();
            shared.record(&MoveRecord {
                seq,
                motion: Some(motion),
                steps,
                held: false,
                what: motion.label().to_owned(),
                pressed,
                sent,
                done,
                result,
            });
            return;
        }
        state.status.running = None;
        state.driving_until = state.driving_until.min(now);
        match &result {
            Ok(_) => {
                if now < until {
                    state.status.running = Some(seq);
                    state.driving_until = until;
                } else {
                    state.status.last_done = Some(seq);
                }
                state.status.last_error = None;
            }
            Err(e) => {
                if answered(e) {
                    state.status.last_done = Some(seq);
                }
                tracing::warn!(seq, motion = ?motion, error = %e, "move failed");
                state.status.last_error = Some(e.to_string());
                state.status.held = None;
            }
        }
    }
    shared.record(&MoveRecord {
        seq,
        motion: Some(motion),
        steps,
        held: false,
        what: motion.label().to_owned(),
        pressed,
        sent,
        done,
        result,
    });
}

/// Whether the robot itself refused, rather than something on the way to it.
fn answered(e: &RobotError) -> bool {
    !matches!(e, RobotError::Unavailable(_) | RobotError::NotSignedIn(_) | RobotError::LinkRevoked(_) | RobotError::OutcomeUnknown(_))
}

/// One queued entry: a move sent and answered on accept, a batch sent from its own thread (it
/// answers after it has run), or a sound started.
fn send_entry(shared: &Arc<Shared>, queued: Queued, generation: u64, activity: u64) {
    let Queued { entry, label, asked, .. } = queued;
    let moves = match entry {
        Entry::Moves(moves) => moves,
        Entry::Sound(pcm) => {
            let speaker = shared.speaker.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let played = speaker.map_or_else(|| Err(RobotError::Unavailable("no speaker".into())), |s| s.play(&pcm));
            let mut state = shared.lock();
            state.in_flight_ms = 0;
            if let Err(e) = played {
                state.status.last_error = Some(format!("{label}: {e}"));
                // One that comes too soon after another is left out, on its own or in a hold.
                if state.repeats() && !matches!(e, RobotError::SoundBusy) {
                    state.end_hold(&e.to_string());
                }
            }
            return;
        }
        Entry::Wait(_) => {
            // Waits are taken when they reach the front of the queue.
            shared.lock().in_flight_ms = 0;
            return;
        }
        Entry::Tilt(degrees) => {
            send_tilt(shared, &label, degrees, asked, generation);
            return;
        }
    };
    if !enter_again(shared) {
        put_back(&mut shared.lock(), activity);
        return;
    }
    let ms = moves.iter().map(|m| m.duration_ms).fold(0, u32::saturating_add);
    let seq = {
        let mut state = shared.lock();
        if state.generation != generation {
            // A stop or go home came before this went out: it is not sent.
            state.in_flight_ms = 0;
            put_back(&mut state, activity);
            return;
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        if moves.len() > 1 {
            // The batch's reply comes after it has run: the next is timed by its plan.
            let now = shared.clock.now();
            state.in_flight_ms = 0;
            state.unanswered += 1;
            if let Some(prev) = state.status.running.replace(seq) {
                state.status.last_done = Some(prev);
            }
            state.driving_until = now + Duration::from_millis(u64::from(ms));
            state.status.queued_ms = state.ahead_ms(now);
        }
        seq
    };
    let send = Outgoing { seq, generation, activity, label, asked, sent: Instant::now(), sent_at: shared.clock.now(), moves };
    if let [one] = send.moves.as_slice() {
        let one = *one;
        // A camera's answer says how far it turned.
        let result = if shared.robot.pan_tilts() {
            shared.step(one.duration_ms, || shared.robot.move_and_wait(seq, one)).0.map(Some)
        } else {
            shared.robot.send_move(seq, one).map(|()| None)
        };
        finish(shared, send, result);
        return;
    }
    let for_sender = Arc::clone(shared);
    // Not joined: a batch answers only after it has run, and nothing waits for it.
    let spawned = std::thread::Builder::new().name("skydive-batch".into()).spawn(move || {
        let result = for_sender.robot.send_batch(send.seq, &send.moves);
        finish(&for_sender, send, result.map(|()| None));
    });
    if let Err(e) = spawned {
        tracing::error!(error = %e, "could not start a batch thread");
        let mut state = shared.lock();
        state.unanswered -= 1;
        state.end_hold(&format!("controls unavailable: {e}"));
        state.status.last_error = Some(format!("controls unavailable: {e}"));
        state.status.running = None;
        state.queue.clear();
        let now = shared.clock.now();
        state.driving_until = state.driving_until.min(now);
    }
}

/// A tilt, sent unless a stop or go home came first, and recorded as a move. It runs for as long as
/// the camera turns, which goes on after its answer.
fn send_tilt(shared: &Shared, label: &str, degrees: f64, asked: Instant, generation: u64) {
    let seq = {
        let mut state = shared.lock();
        if state.generation != generation {
            state.in_flight_ms = 0;
            return;
        }
        let seq = state.next_seq;
        state.next_seq += 1;
        seq
    };
    let sent = Instant::now();
    let (result, until) = shared.step(pantilt::turn_ms(degrees), || shared.robot.tilt(seq, degrees));
    if let Err(e) = &result {
        tracing::warn!(seq, what = %label, error = %e, "tilt failed");
    }
    {
        let mut state = shared.lock();
        state.in_flight_ms = 0;
        let stopped = state.generation != generation;
        match &result {
            Ok(moved) if !stopped => {
                state.status.running = Some(seq);
                state.driving_until = until;
                state.status.last_error = None;
                state.check_range(degrees, moved.tilted_deg);
            }
            Ok(_) => state.status.last_done = Some(seq),
            Err(e) => {
                if !stopped {
                    state.status.last_error = Some(format!("{label}: {e}"));
                    state.queue.clear();
                    state.end_hold(&e.to_string());
                }
                if answered(e) {
                    state.status.last_done = Some(seq);
                }
            }
        }
    }
    let steps = *shared.steps.lock().unwrap_or_else(PoisonError::into_inner);
    shared.record(&MoveRecord {
        seq,
        motion: None,
        steps,
        held: false,
        what: label.to_owned(),
        pressed: asked,
        sent,
        done: Instant::now(),
        result,
    });
}

/// A move or batch on its way to the robot.
struct Outgoing {
    seq: u64,
    generation: u64,
    activity: u64,
    label: String,
    asked: Instant,
    sent: Instant,
    /// When it was sent, on the controls' clock: a move's end is planned from here.
    sent_at: Duration,
    moves: Vec<MoveCmd>,
}

/// Takes a move's or batch's reply: times the chain from an accepted move, ends the queue on an
/// error (unless a later send took over), and halts again when a stop or go home came while it
/// was out and nothing newer was sent.
///
/// An accepted move's end is planned from when it was sent, not from its reply: Port OS answers
/// a move anywhere from a quarter of a second to nearly its whole length after it went out, while
/// the robot starts it after about the same delay each time, so the next move, sent [`LEAD`]
/// before the planned end (or at once if the reply came later), reaches the robot just before
/// this one ends.
///
/// `result` holds how far the robot went, where it says so.
fn finish(shared: &Shared, send: Outgoing, result: Result<Option<Moved>, RobotError>) {
    let Outgoing { seq, generation, activity, label, asked, sent, sent_at, moves } = send;
    let batch = moves.len() > 1;
    let done = Instant::now();
    let now = shared.clock.now();
    let ms = moves.iter().map(|m| m.duration_ms).fold(0, u32::saturating_add);
    let asked_for = |m: &MoveCmd| {
        let secs = f64::from(m.duration_ms) / 1000.0;
        (m.velocity.abs() * secs, (m.omega * secs).to_degrees())
    };
    let (distance_m, turned_deg) = moves.iter().map(asked_for).fold((0.0, 0.0), |a, b| (a.0 + b.0, a.1 + b.1));
    let mut state = shared.lock();
    if batch {
        state.unanswered -= 1;
    } else {
        state.in_flight_ms = 0;
    }
    let superseded = state.activity != activity;
    match &result {
        _ if halted_since(&mut state, generation, activity) => {}
        // A later send took over: only its reply counts. But no hold repeats a move that failed.
        _ if superseded => {
            tracing::debug!(seq, what = %label, ok = result.is_ok(), "the reply of a move already taken over");
            // One that has not begun waits for this very answer.
            if let Err(e) = &result
                && state.repeats()
            {
                state.end_hold(&e.to_string());
            }
        }
        Ok(_) if batch => state.status.last_error = None,
        Ok(moved) => {
            if let Some(prev) = state.status.running.replace(seq) {
                state.status.last_done = Some(prev);
            }
            state.driving_until = (sent_at + Duration::from_millis(u64::from(ms))).max(state.turning_until);
            state.status.last_error = None;
            if let Some(moved) = moved {
                state.check_range(turned_deg, moved.turned_deg);
            }
        }
        Err(e) => {
            tracing::warn!(seq, what = %label, error = %e, "move failed");
            state.status.last_error = Some(format!("{label}: {e}"));
            state.queue.clear();
            state.end_hold(&e.to_string());
            state.driving_until = state.driving_until.min(now);
            if state.status.running == Some(seq) {
                state.status.running = None;
                state.status.last_done = Some(seq);
            }
        }
    }
    state.status.queued_ms = state.ahead_ms(now);
    drop(state);
    shared.wake.notify_all();
    let result = result.map(|moved| moved.unwrap_or(Moved { seq, distance_m, turned_deg, tilted_deg: 0.0, pose: None }));
    let steps = *shared.steps.lock().unwrap_or_else(PoisonError::into_inner);
    shared.record(&MoveRecord { seq, motion: None, steps, held: false, what: label, pressed: asked, sent, done, result });
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::{Receiver, Sender, channel};
    use std::time::Duration;

    use super::*;
    use crate::line::Item;
    use crate::moves::step;
    use crate::robot::MoveCmd;

    const DEADLINE: Duration = Duration::from_secs(10);

    /// A robot whose moves end when the test says: each move is reported on `calls`, and waits for
    /// a reply on `replies`.
    struct Scripted {
        calls: Mutex<Sender<(u64, MoveCmd)>>,
        replies: Mutex<Receiver<Result<Moved, RobotError>>>,
        stops: Arc<std::sync::atomic::AtomicUsize>,
    }

    impl Robot for Scripted {
        fn bounds(&self) -> Bounds {
            Bounds::default()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
            let _ = self.calls.lock().unwrap_or_else(PoisonError::into_inner).send((seq, m));
            match self.replies.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(DEADLINE) {
                Ok(reply) => reply,
                Err(_) => Err(RobotError::OutcomeUnknown("the test sent no reply".into())),
            }
        }
        fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
            self.move_and_wait(seq, m).map(|_| ())
        }
        fn stop(&self) -> Result<(), RobotError> {
            self.stops.fetch_add(1, Ordering::AcqRel);
            Ok(())
        }
        fn go_home(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
    }

    struct Rig {
        controls: Controls,
        calls: Receiver<(u64, MoveCmd)>,
        replies: Sender<Result<Moved, RobotError>>,
        stops: Arc<std::sync::atomic::AtomicUsize>,
    }

    fn rig() -> Rig {
        let (calls_tx, calls) = channel();
        let (replies, replies_rx) = channel();
        let stops = Arc::default();
        let robot = Scripted { calls: Mutex::new(calls_tx), replies: Mutex::new(replies_rx), stops: Arc::clone(&stops) };
        Rig { controls: Controls::start(Arc::new(robot)), calls, replies, stops }
    }

    #[allow(clippy::unnecessary_wraps)] // a reply, as the robot gives it
    fn ok(seq: u64) -> Result<Moved, RobotError> {
        Ok(Moved { seq, distance_m: 0.3, turned_deg: 0.0, tilted_deg: 0.0, pose: None })
    }

    impl Rig {
        fn next_call(&self) -> (u64, MoveCmd) {
            match self.calls.recv_timeout(DEADLINE) {
                Ok(call) => call,
                Err(e) => unreachable!("no move was sent: {e}"),
            }
        }

        fn reply(&self, r: Result<Moved, RobotError>) {
            assert!(self.replies.send(r).is_ok());
        }

        fn wait_for(&self, what: &str, f: impl Fn(&ControlStatus) -> bool) {
            let deadline = Instant::now() + DEADLINE;
            loop {
                let status = self.controls.status();
                if f(&status) {
                    return;
                }
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {status:?}");
                std::thread::yield_now();
            }
        }

        /// Stops the controls (answering any move still sent) and returns every move sent after this
        /// call started.
        fn stop_and_drain(self) -> Vec<u64> {
            let Rig { controls, calls, replies, .. } = self;
            let stopper = std::thread::spawn(move || controls.shutdown());
            let deadline = Instant::now() + DEADLINE;
            let mut late = Vec::new();
            while !stopper.is_finished() {
                assert!(Instant::now() < deadline, "stop did not return");
                if let Ok((seq, _)) = calls.recv_timeout(Duration::from_millis(5)) {
                    late.push(seq);
                    assert!(replies.send(ok(seq)).is_ok());
                }
            }
            assert!(stopper.join().is_ok());
            late.extend(calls.try_iter().map(|(seq, _)| seq));
            late
        }
    }

    #[test]
    fn a_click_is_exactly_one_step() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        let (seq, cmd) = rig.next_call();
        assert_eq!(seq, 1);
        assert_eq!(cmd, step(Motion::Forward, &Bounds::default()));
        rig.wait_for("move 1 running", |s| s.running == Some(1));
        rig.reply(ok(1));
        rig.wait_for("move 1 done", |s| s.last_done == Some(1) && s.running.is_none());
        assert_eq!(rig.controls.acknowledged(), Some(1));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    /// A robot that answers every move at once and notes whether the controls held a button
    /// while the move went out.
    #[derive(Default)]
    struct AtOnce {
        controls: Mutex<std::sync::Weak<Shared>>,
        moves: Mutex<Vec<(u64, Option<Motion>)>>,
    }

    impl Robot for AtOnce {
        fn bounds(&self) -> Bounds {
            Bounds::default()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, _m: MoveCmd) -> Result<Moved, RobotError> {
            let shared = self.controls.lock().unwrap_or_else(PoisonError::into_inner).upgrade();
            let held = shared.and_then(|s| s.lock().status.held);
            self.moves.lock().unwrap_or_else(PoisonError::into_inner).push((seq, held));
            ok(seq)
        }
        fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
            self.move_and_wait(seq, m).map(|_| ())
        }
        fn stop(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn go_home(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
    }

    #[test]
    fn a_click_never_holds_its_button_so_a_robot_that_answers_at_once_gets_one_step() {
        // A click used to be a press and then a release: a worker that finished the step before
        // the release found the button held and sent it again (the Port OS test's flake).
        let robot = Arc::new(AtOnce::default());
        let controls = Controls::start(Arc::clone(&robot) as Arc<dyn Robot>);
        *robot.controls.lock().unwrap_or_else(PoisonError::into_inner) = Arc::downgrade(&controls.shared);
        let motions = [Motion::Forward, Motion::TurnLeft, Motion::Back, Motion::TurnRight];
        for (i, m) in (1..=400).zip(motions.iter().cycle()) {
            controls.click(*m);
            let deadline = Instant::now() + DEADLINE;
            loop {
                let status = controls.status();
                if status.last_done == Some(i) {
                    break;
                }
                assert!(status.last_done.is_none_or(|d| d < i), "click {i} was sent more than once: {status:?}");
                assert!(Instant::now() < deadline, "timed out waiting for click {i}: {status:?}");
                std::thread::yield_now();
            }
        }
        controls.shutdown();
        let moves = robot.moves.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!(moves.len(), 400, "one step per click");
        assert!(moves.iter().all(|(_, held)| held.is_none()), "no click held its button: {moves:?}");
    }

    #[test]
    fn a_hold_sends_steps_back_to_back_and_stops_after_the_release() {
        let rig = rig();
        rig.controls.press(Motion::TurnLeft);
        rig.controls.press(Motion::TurnLeft); // key repeat: nothing more
        for want in 1..=2 {
            let (seq, cmd) = rig.next_call();
            assert_eq!((seq, cmd.duration_ms), (want, 700));
            rig.reply(ok(seq));
        }
        assert_eq!(rig.next_call().0, 3);
        assert_eq!(rig.controls.status().held, Some(Motion::TurnLeft));
        rig.controls.release(Motion::TurnLeft);
        rig.wait_for("the release's stop", |_| rig.stops.load(Ordering::Acquire) == 1);
        rig.reply(ok(3));
        rig.wait_for("move 3 done", |s| s.last_done == Some(3) && s.running.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new(), "released during move 3: no move 4");
    }

    #[test]
    fn a_press_released_during_its_first_step_drives_the_whole_step() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.controls.release(Motion::Forward);
        rig.reply(ok(1));
        rig.wait_for("move 1 done", |s| s.last_done == Some(1) && s.running.is_none());
        assert_eq!(rig.stops.load(Ordering::Acquire), 0, "a short press is a click: no stop");
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn a_long_hold_released_while_a_line_waits_leaves_the_line_alone() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(ok(1));
        assert_eq!(rig.next_call().0, 2);
        rig.controls.run_line("L30").unwrap();
        rig.controls.release(Motion::Forward);
        rig.reply(ok(2));
        assert_eq!(rig.stops.load(Ordering::Acquire), 0, "the line goes on after the hold");
        assert_eq!(rig.next_call().0, 3, "the line's move");
        rig.reply(ok(3));
        rig.wait_for("the line done", |s| s.last_done == Some(3) && s.running.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn a_release_racing_the_reply_allows_at_most_one_more_step() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        for want in 1..=3 {
            assert_eq!(rig.next_call().0, want);
            rig.reply(ok(want));
        }
        rig.controls.release(Motion::Forward);
        let late = rig.stop_and_drain();
        assert!(late.len() <= 1 && late.iter().all(|s| *s == 4), "after the release: {late:?}");
    }

    #[test]
    fn one_click_waits_for_the_running_move_and_a_second_is_dropped() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.controls.click(Motion::Back);
        rig.controls.click(Motion::TurnRight);
        assert_eq!(rig.controls.dropped_clicks(), 1);
        rig.reply(ok(1));
        let (seq, cmd) = rig.next_call();
        assert_eq!(seq, 2);
        assert_eq!(cmd, step(Motion::Back, &Bounds::default()));
        rig.reply(ok(2));
        rig.wait_for("move 2 done", |s| s.last_done == Some(2));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn move_in_progress_is_reported_and_does_not_wedge() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(Err(RobotError::MoveInProgress));
        rig.wait_for("the error", |s| s.last_error.as_deref() == Some("another move is in progress") && s.running.is_none());
        assert_eq!(rig.controls.status().held, None, "an error ends the hold");
        rig.controls.release(Motion::Forward);
        rig.controls.click(Motion::Back);
        assert_eq!(rig.next_call().0, 2);
        rig.reply(ok(2));
        rig.wait_for("move 2 done", |s| s.last_done == Some(2) && s.last_error.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn release_all_sends_no_new_move() {
        let rig = rig();
        rig.controls.press(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.controls.click(Motion::Back); // pending
        rig.controls.release_all();
        rig.reply(ok(1));
        rig.wait_for("move 1 done", |s| s.last_done == Some(1) && s.running.is_none());
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn a_lost_reply_is_not_counted_as_done() {
        let rig = rig();
        rig.controls.click(Motion::Forward);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(Err(RobotError::OutcomeUnknown("link dropped".into())));
        rig.wait_for("the error", |s| s.last_error.is_some() && s.running.is_none());
        assert_eq!(rig.controls.acknowledged(), None);
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    #[test]
    fn stop_during_a_move_sends_nothing_more() {
        let Rig { controls, calls, replies, .. } = rig();
        let controls = Arc::new(controls);
        controls.press(Motion::Forward);
        let first = calls.recv_timeout(DEADLINE).map(|c| c.0);
        assert_eq!(first, Ok(1));
        let stopper = {
            let controls = Arc::clone(&controls);
            std::thread::spawn(move || controls.shutdown())
        };
        let deadline = Instant::now() + DEADLINE;
        while controls.status().held.is_some() {
            assert!(Instant::now() < deadline, "stop did not take the hold");
            std::thread::yield_now();
        }
        controls.press(Motion::Back); // ignored once stopping
        assert!(replies.send(ok(1)).is_ok());
        while !stopper.is_finished() {
            assert!(Instant::now() < deadline, "stop did not return");
            std::thread::yield_now();
        }
        assert!(stopper.join().is_ok());
        assert_eq!(calls.try_iter().count(), 0, "no move after stop");
        assert_eq!(controls.status().last_done, Some(1));
    }

    #[test]
    fn on_move_records_every_move_in_order() {
        let rig = rig();
        let (tx, records) = channel();
        rig.controls.on_move(move |r| {
            let _ = tx.send(r);
        });
        rig.controls.click(Motion::TurnAround);
        assert_eq!(rig.next_call().0, 1);
        rig.reply(ok(1));
        let r = match records.recv_timeout(DEADLINE) {
            Ok(r) => r,
            Err(e) => unreachable!("no record: {e}"),
        };
        assert_eq!((r.seq, r.motion, r.what.as_str()), (1, Some(Motion::TurnAround), "Turn around"));
        assert!(r.pressed <= r.sent && r.sent <= r.done);
        assert_eq!(r.result, ok(1));
        assert_eq!(rig.stop_and_drain(), Vec::<u64>::new());
    }

    // ---- A pan-tilt camera's held turns.

    /// A camera that turns until it is stopped, and logs what it is told. A turn is answered when the
    /// test says, if it asked for that.
    #[derive(Default)]
    struct Turning {
        log: Mutex<Vec<String>>,
        answers: Mutex<Option<Receiver<Result<(), RobotError>>>>,
        /// The next stop's reply is lost.
        stop_fails: AtomicBool,
    }

    impl Turning {
        fn note(&self, what: String) {
            self.log.lock().unwrap_or_else(PoisonError::into_inner).push(what);
        }
        fn log(&self) -> Vec<String> {
            self.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
    }

    impl Robot for Turning {
        fn bounds(&self) -> Bounds {
            Bounds::default()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, _m: MoveCmd) -> Result<Moved, RobotError> {
            self.note("step".into());
            ok(seq)
        }
        fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
            self.move_and_wait(seq, m).map(|_| ())
        }
        fn stop(&self) -> Result<(), RobotError> {
            self.note("stop".into());
            Ok(())
        }
        fn turns_on(&self, _way: Direction) -> bool {
            true
        }
        fn start_turn(&self, _seq: u64, way: Direction) -> Result<(), RobotError> {
            self.note(format!("turn {way:?}"));
            match self.answers.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
                Some(answers) => answers.recv_timeout(DEADLINE).unwrap_or(Ok(())),
                None => Ok(()),
            }
        }
        fn stop_turn(&self, seq: u64, way: Direction) -> Result<Moved, RobotError> {
            self.note(format!("stop {way:?}"));
            if self.stop_fails.swap(false, Ordering::AcqRel) {
                return Err(RobotError::OutcomeUnknown("no reply".into()));
            }
            let turned_deg = if way == Direction::Left { 47.2 } else { -12.0 };
            Ok(Moved { seq, distance_m: 0.0, turned_deg, tilted_deg: 0.0, pose: None })
        }
        fn go_home(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
    }

    /// Controls of a [`Turning`] camera, and the moves they record.
    fn turning(answers: Option<Receiver<Result<(), RobotError>>>) -> (Controls, Arc<Turning>, Receiver<MoveRecord>) {
        let camera = Arc::new(Turning { answers: Mutex::new(answers), ..Turning::default() });
        let controls = Controls::start(Arc::clone(&camera) as Arc<dyn Robot>);
        let (tx, records) = channel();
        controls.on_move(move |r| {
            let _ = tx.send(r);
        });
        (controls, camera, records)
    }

    fn eventually(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::yield_now();
        }
    }

    #[test]
    fn a_hold_is_one_turn_from_the_press_to_the_release() {
        let (controls, camera, records) = turning(None);
        controls.press_turn(Direction::Left);
        controls.press_turn(Direction::Left); // key repeat: nothing more
        assert_eq!(controls.status().turning, Some(Direction::Left));
        eventually("the turn", || camera.log() == ["turn Left"]);
        eventually("its answer", || controls.shared.lock().turn.as_ref().is_some_and(|t| t.answered));
        assert_eq!((controls.status().running, controls.acknowledged()), (Some(1), None), "it goes on");
        assert!(!controls.release_turn(Direction::Left), "no tap");
        let r = records.recv_timeout(DEADLINE).unwrap();
        assert_eq!((r.seq, r.motion, r.what.as_str(), r.steps.turn_deg), (1, Some(Motion::TurnLeft), "Turn left (held)", 47.0));
        assert_eq!(r.result.unwrap().turned_deg, 47.2);
        assert_eq!((controls.status().running, controls.acknowledged()), (None, Some(1)));
        controls.shutdown();
        assert_eq!(camera.log(), ["turn Left", "stop Left"]);
    }

    #[test]
    fn a_tap_is_left_to_the_caller_and_turns_nothing() {
        let robot = Arc::new(Turning::default());
        let clock = Arc::new(VirtualClock::default());
        clock.manual.store(true, Ordering::Relaxed);
        let controls = Controls::start_with_clock(Arc::clone(&robot) as Arc<dyn Robot>, Arc::clone(&clock) as Arc<dyn Clock>);
        controls.press_turn(Direction::Up);
        clock.advance(TAP.saturating_sub(Duration::from_millis(1)));
        assert!(controls.release_turn(Direction::Up), "a tap");
        assert!(!controls.release_turn(Direction::Up), "once");
        assert_eq!(controls.status().turning, None);
        clock.advance(TAP);
        controls.shutdown();
        assert_eq!(robot.log(), Vec::<String>::new());
    }

    #[test]
    fn a_release_that_overtakes_the_start_stops_the_camera_again() {
        let (answer, answers) = channel();
        let (controls, camera, records) = turning(Some(answers));
        controls.press_turn(Direction::Left);
        eventually("the turn", || camera.log() == ["turn Left"]);
        assert!(!controls.release_turn(Direction::Left));
        eventually("the first stop", || camera.log().len() == 2);
        assert!(records.try_recv().is_err(), "the turn has not been answered: it is not over");
        answer.send(Ok(())).unwrap();
        records.recv_timeout(DEADLINE).unwrap();
        controls.shutdown();
        assert_eq!(camera.log(), ["turn Left", "stop Left", "stop Left"]);
    }

    #[test]
    fn a_turn_whose_answer_is_lost_is_stopped() {
        let (answer, answers) = channel();
        let (controls, camera, records) = turning(Some(answers));
        controls.press_turn(Direction::Left);
        camera.stop_fails.store(true, Ordering::Release);
        answer.send(Err(RobotError::OutcomeUnknown("no reply".into()))).unwrap();
        records.recv_timeout(DEADLINE).unwrap();
        assert_eq!(camera.log(), ["turn Left", "stop Left", "stop Left"], "the first stop failed");
        let status = controls.status();
        assert_eq!((status.turning, status.running), (None, None), "the hold is over");
        assert!(status.last_error.is_some_and(|e| e.contains("no reply")));
        assert!(!controls.release_turn(Direction::Left));
    }

    #[test]
    fn a_turn_whose_answer_is_lost_is_stopped_also_after_go_home() {
        let (answer, answers) = channel();
        let (controls, camera, _records) = turning(Some(answers));
        controls.press_turn(Direction::Left);
        eventually("the turn", || camera.log() == ["turn Left"]);
        controls.go_home();
        eventually("the first stop", || camera.log().len() == 2);
        answer.send(Err(RobotError::OutcomeUnknown("no reply".into()))).unwrap();
        eventually("another stop", || camera.log() == ["turn Left", "stop Left", "stop Left"]);
    }

    #[test]
    fn a_stop_that_fails_is_sent_again() {
        let (controls, camera, records) = turning(None);
        camera.stop_fails.store(true, Ordering::Release);
        controls.press_turn(Direction::Left);
        eventually("its answer", || controls.shared.lock().turn.as_ref().is_some_and(|t| t.answered));
        assert!(!controls.release_turn(Direction::Left));
        assert!(records.recv_timeout(DEADLINE).unwrap().result.is_ok());
        assert_eq!(camera.log(), ["turn Left", "stop Left", "stop Left"]);
    }

    #[test]
    fn a_button_pressed_anew_before_its_turn_went_out_starts_over() {
        let (controls, camera, _records) = turning(None);
        // The worker decided on a turn, and meanwhile the button was let go and pressed again.
        let (generation, activity) = {
            let mut state = controls.shared.lock();
            state.activity += 1;
            state.wanted = Some(Wanted { way: Direction::Left, pressed: Instant::now(), due: Duration::MAX });
            (state.generation, state.activity)
        };
        send_turn(&controls.shared, generation, activity);
        assert_eq!(camera.log(), Vec::<String>::new());
        assert!(controls.shared.lock().wanted.is_some(), "the new press waits for its own time");
    }

    #[test]
    fn whatever_comes_next_stops_the_turn_first() {
        let (controls, camera, _records) = turning(None);
        let turn = |way: Direction| {
            let before = camera.log().len();
            controls.press_turn(way);
            eventually("the turn", || camera.log().last() == Some(&format!("turn {way:?}")) && camera.log().len() > before);
            // The camera logs the request before the worker has its answer.
            // A stop that overtakes that answer correctly sends a second stop,
            // covered by a_release_that_overtakes_the_start_stops_the_camera_again.
            eventually("its answer", || controls.shared.lock().turn.as_ref().is_some_and(|t| t.way == way && t.answered));
        };
        let logged = |want: &[&str]| {
            eventually("what comes next", || camera.log().ends_with(&want.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>()));
        };
        turn(Direction::Left);
        turn(Direction::Right);
        logged(&["turn Left", "stop Left", "turn Right"]);
        controls.click(Motion::TurnLeft);
        logged(&["turn Right", "stop Right", "step"]);
        turn(Direction::Left);
        controls.run_line("L30").unwrap();
        logged(&["turn Left", "stop Left", "step"]);
        turn(Direction::Left);
        controls.stop();
        logged(&["turn Left", "stop Left"]);
        turn(Direction::Left);
        controls.release_all();
        logged(&["turn Left", "stop Left"]);
        turn(Direction::Left);
        controls.go_home();
        logged(&["turn Left", "stop Left"]);
        turn(Direction::Left);
        assert_eq!(controls.stop_for_good(), Ok(true));
        logged(&["turn Left", "stop Left"]);
    }

    #[test]
    fn controls_that_shut_down_do_not_leave_the_camera_turning() {
        let (controls, camera, _records) = turning(None);
        controls.press_turn(Direction::Right);
        eventually("the turn", || camera.log() == ["turn Right"]);
        controls.shutdown();
        assert_eq!(camera.log().last().map(String::as_str), Some("stop Right"));
    }

    // ---- The queue: lines, macros, Stop and Go home, against a recording robot on a virtual clock.

    #[derive(Clone, Debug, PartialEq)]
    enum Call {
        Start,
        Move(u64, MoveCmd),
        Batch(u64, Vec<MoveCmd>),
        Stop,
        Home,
    }

    /// A clock that only moves when the controls wait (it jumps to the end of the wait) or a fake
    /// robot takes time to answer.
    #[derive(Default)]
    struct VirtualClock {
        now: Mutex<Duration>,
        /// The clock moves only when the test advances it.
        manual: std::sync::atomic::AtomicBool,
    }

    impl VirtualClock {
        fn advance(&self, d: Duration) {
            *self.now.lock().unwrap_or_else(PoisonError::into_inner) += d;
        }
    }

    impl Clock for VirtualClock {
        fn now(&self) -> Duration {
            *self.now.lock().unwrap_or_else(PoisonError::into_inner)
        }
        fn block_for(&self, d: Duration) -> Duration {
            if self.manual.load(std::sync::atomic::Ordering::Relaxed) {
                // Only the test moves the clock: look again soon.
                return d.min(Duration::from_millis(1));
            }
            self.advance(d);
            Duration::ZERO
        }
    }

    /// The route the tests drive on: 0.3 m/s, 0.8 rad/s, 0.5 to 5 s in steps of 0.5 s.
    fn route() -> Bounds {
        Bounds {
            min_velocity: -0.3,
            max_velocity: 0.3,
            min_omega: -0.8,
            max_omega: 0.8,
            min_duration_ms: 500,
            max_duration_ms: 5000,
            duration_increment_ms: 500,
        }
    }

    /// Records every call with the virtual time it came at. The first move (or batch) can be held
    /// until the test releases it; each accept can take virtual time.
    struct Recording {
        clock: Arc<VirtualClock>,
        calls: Mutex<Vec<(Duration, Call)>>,
        batch: Option<BatchLimits>,
        keep_alive: Option<Duration>,
        /// Holds the n-th send (1-based) until the test releases it.
        hold: Mutex<Option<(usize, Receiver<()>)>>,
        sends: Mutex<usize>,
        accept: Duration,
        docked: Mutex<Option<bool>>,
        /// The n-th send (1-based) fails.
        fail_at: Mutex<Option<usize>>,
        /// Holds the next `start-session` until the test releases it.
        start_hold: Mutex<Option<Receiver<()>>>,
        /// `go_home` fails.
        home_fails: std::sync::atomic::AtomicBool,
    }

    impl Recording {
        fn log(&self, c: Call) {
            let at = self.clock.now();
            self.calls.lock().unwrap_or_else(PoisonError::into_inner).push((at, c));
        }
        fn calls(&self) -> Vec<Call> {
            self.calls.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, c)| c.clone()).collect()
        }
        fn timed(&self) -> Vec<(Duration, Call)> {
            self.calls.lock().unwrap_or_else(PoisonError::into_inner).clone()
        }
        fn moves(&self) -> Vec<MoveCmd> {
            self.calls().into_iter().filter_map(|c| if let Call::Move(_, m) = c { Some(m) } else { None }).collect()
        }
        /// Counts a send, holds it if the test asked, and fails it if the test asked.
        fn accepted(&self) -> Result<(), RobotError> {
            let n = {
                let mut sends = self.sends.lock().unwrap_or_else(PoisonError::into_inner);
                *sends += 1;
                *sends
            };
            let mut hold = self.hold.lock().unwrap_or_else(PoisonError::into_inner);
            if hold.as_ref().is_some_and(|(at, _)| *at == n)
                && let Some((_, release)) = hold.take()
            {
                drop(hold);
                let _ = release.recv_timeout(DEADLINE);
            }
            self.clock.advance(self.accept);
            if *self.fail_at.lock().unwrap_or_else(PoisonError::into_inner) == Some(n) {
                return Err(RobotError::NotCarriedOut("taken over".into()));
            }
            Ok(())
        }
    }

    impl Robot for Recording {
        fn bounds(&self) -> Bounds {
            route()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            self.log(Call::Start);
            let held = self.start_hold.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(release) = held {
                let _ = release.recv_timeout(DEADLINE);
            }
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
            self.log(Call::Move(seq, m));
            self.accepted()?;
            Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: 0.0, pose: None })
        }
        fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
            self.log(Call::Move(seq, m));
            self.accepted()
        }
        fn stop(&self) -> Result<(), RobotError> {
            self.log(Call::Stop);
            Ok(())
        }
        fn go_home(&self) -> Result<(), RobotError> {
            self.log(Call::Home);
            if self.home_fails.load(std::sync::atomic::Ordering::Relaxed) {
                return Err(RobotError::Unavailable("stop-session timed out".into()));
            }
            Ok(())
        }
        fn docked(&self) -> Result<Option<bool>, RobotError> {
            Ok(*self.docked.lock().unwrap_or_else(PoisonError::into_inner))
        }
        fn batch_limits(&self) -> Option<BatchLimits> {
            self.batch
        }
        fn send_batch(&self, seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
            self.log(Call::Batch(seq, moves.to_vec()));
            self.accepted()
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn keep_alive(&self) -> Option<Duration> {
            self.keep_alive
        }
    }

    /// `release` comes first so it drops first: a held send is let go before the controls join
    /// their thread.
    struct Queue {
        release: Option<Sender<()>>,
        controls: Controls,
        robot: Arc<Recording>,
        clock: Arc<VirtualClock>,
    }

    const BATCH: Option<BatchLimits> = Some(BatchLimits { max_moves: 50, max_ms: 15_000 });

    fn queue(batch: Option<BatchLimits>, hold_at: Option<usize>, accept_ms: u64) -> Queue {
        queue_with(batch, hold_at, accept_ms, None)
    }

    /// [`queue`] for a robot that wants a keep-alive move every `keep_alive`; its clock moves only
    /// when the test says, from the start.
    fn queue_with(batch: Option<BatchLimits>, hold_at: Option<usize>, accept_ms: u64, keep_alive: Option<Duration>) -> Queue {
        let clock = Arc::new(VirtualClock::default());
        if keep_alive.is_some() {
            clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        }
        let (release, held) = channel();
        let robot = Arc::new(Recording {
            clock: Arc::clone(&clock),
            calls: Mutex::new(Vec::new()),
            batch,
            keep_alive,
            hold: Mutex::new(hold_at.map(|n| (n, held))),
            sends: Mutex::new(0),
            accept: Duration::from_millis(accept_ms),
            docked: Mutex::new(Some(false)),
            fail_at: Mutex::new(None),
            start_hold: Mutex::new(None),
            home_fails: std::sync::atomic::AtomicBool::new(false),
        });
        let controls = Controls::start_with_clock(Arc::clone(&robot) as Arc<dyn Robot>, Arc::clone(&clock) as Arc<dyn Clock>);
        Queue { release: hold_at.map(|_| release), controls, robot, clock }
    }

    /// [`queue`] whose controls have no halt thread (as if it could not start).
    fn queue_without_halter(hold_at: Option<usize>) -> Queue {
        let mut q = queue(None, hold_at, 0);
        q.controls.shutdown();
        q.controls = Controls::start_inner(Arc::clone(&q.robot) as Arc<dyn Robot>, Arc::clone(&q.clock) as Arc<dyn Clock>, false);
        q
    }

    impl Queue {
        fn until(&self, what: &str, f: impl Fn(&Queue) -> bool) {
            let deadline = Instant::now() + DEADLINE;
            while !f(self) {
                assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?} {:?}", self.robot.calls(), self.controls.status());
                std::thread::yield_now();
            }
        }
        fn release(&mut self) {
            if let Some(r) = self.release.take() {
                assert!(r.send(()).is_ok());
            }
        }
        /// No stop or go home is waiting to be sent or being sent.
        fn halts_done(&self) -> bool {
            let state = self.controls.shared.lock();
            state.halt_pending.is_none() && state.halting.is_none()
        }
        fn count(&self, c: &Call) -> usize {
            self.robot.calls().iter().filter(|x| *x == c).count()
        }
        /// Every record of a move's reply, sent on a channel.
        fn records(&self) -> Receiver<MoveRecord> {
            let (tx, rx) = channel();
            self.controls.on_move(move |r| {
                let _ = tx.send(r);
            });
            rx
        }
    }

    /// Waits for the record of `seq`'s reply.
    fn reply_of(records: &Receiver<MoveRecord>, seq: u64) -> MoveRecord {
        let deadline = Instant::now() + DEADLINE;
        loop {
            let left = deadline.saturating_duration_since(Instant::now());
            match records.recv_timeout(left) {
                Ok(r) if r.seq == seq => return r,
                Ok(_) => {}
                Err(e) => unreachable!("no reply of {seq}: {e}"),
            }
        }
    }

    fn is_move(c: &Call) -> bool {
        matches!(c, Call::Move(..) | Call::Batch(..))
    }

    #[test]
    fn a_line_is_sent_in_order_with_the_lead() {
        let q = queue(None, None, 0);
        assert_eq!(q.controls.run_line("F0.6 L45 B0.3"), Ok(()));
        q.until("three moves", |q| q.robot.moves().len() == 3);
        let timed: Vec<(Duration, MoveCmd)> =
            q.robot.timed().into_iter().filter_map(|(t, c)| if let Call::Move(_, m) = c { Some((t, m)) } else { None }).collect();
        let durations: Vec<u32> = timed.iter().map(|(_, m)| m.duration_ms).collect();
        assert_eq!(durations, [2000, 1000, 1000]);
        assert!(timed[1].1.omega > 0.0 && timed[2].1.velocity < 0.0, "{timed:?}");
        for pair in timed.windows(2) {
            let ends = pair[0].0 + Duration::from_millis(u64::from(pair[0].1.duration_ms));
            let lead = ends.saturating_sub(pair[1].0);
            assert!(lead.abs_diff(LEAD) <= Duration::from_millis(10), "sent {lead:?} before the previous move ends: {timed:?}");
        }
        let seqs: Vec<u64> = q.robot.calls().iter().filter_map(|c| if let Call::Move(s, _) = c { Some(*s) } else { None }).collect();
        assert_eq!(seqs, [1, 2, 3]);
        q.until("the line to finish", |q| q.controls.status().queued_ms == 0 && q.controls.status().last_done == Some(3));
    }

    #[test]
    fn a_late_reply_does_not_delay_the_next_move() {
        // Port OS answers a move anywhere up to nearly its whole length after it went out: the
        // next move is planned from the send, 150 ms before the first one's end.
        let q = queue(None, None, 800);
        assert_eq!(q.controls.run_line("F0.6 L45"), Ok(()));
        q.until("two moves", |q| q.robot.moves().len() == 2);
        let sent: Vec<Duration> = q.robot.timed().into_iter().filter_map(|(t, c)| matches!(c, Call::Move(..)).then_some(t)).collect();
        let gap = sent[1].saturating_sub(sent[0]);
        assert!(gap.abs_diff(Duration::from_millis(2000).saturating_sub(LEAD)) <= Duration::from_millis(10), "{sent:?}");

        // A reply that comes after the move's planned end lets the next go at once.
        let q = queue(None, None, 1500);
        assert_eq!(q.controls.run_line("F0.3 F0.3"), Ok(()));
        q.until("two moves", |q| q.robot.moves().len() == 2);
        let sent: Vec<Duration> = q.robot.timed().into_iter().filter_map(|(t, c)| matches!(c, Call::Move(..)).then_some(t)).collect();
        let gap = sent[1].saturating_sub(sent[0]);
        assert!(gap.abs_diff(Duration::from_millis(1500)) <= Duration::from_millis(10), "{sent:?}");
    }

    #[test]
    fn an_idle_robot_gets_a_zero_move_every_keep_alive_and_a_move_puts_it_off() {
        let secs = Duration::from_secs;
        let q = queue_with(None, None, 0, Some(secs(15)));
        let moves_at = |q: &Queue| -> Vec<(Duration, MoveCmd)> {
            q.robot.timed().into_iter().filter_map(|(t, c)| if let Call::Move(_, m) = c { Some((t, m)) } else { None }).collect()
        };
        q.clock.advance(Duration::from_millis(14_900));
        q.clock.advance(Duration::from_millis(100));
        q.until("the first keep-alive", |q| moves_at(q).len() == 1);
        let (at, zero) = moves_at(&q)[0];
        assert!(at >= secs(15), "not before 15 s idle: {at:?}");
        assert_eq!(zero, MoveCmd { velocity: 0.0, omega: 0.0, duration_ms: 1000 }, "no speed, a whole second");

        // A line at 20 s: the next keep-alive is 15 s after it, not after the last keep-alive.
        q.clock.advance(secs(5));
        assert_eq!(q.controls.run_line("F0.3"), Ok(()));
        q.until("the line's move", |q| moves_at(q).len() == 2);
        q.clock.advance(Duration::from_millis(14_900));
        q.clock.advance(Duration::from_millis(100));
        q.until("the second keep-alive", |q| moves_at(q).len() == 3);
        let (at, zero) = moves_at(&q)[2];
        assert!(at >= secs(35), "15 s after the line's move: {at:?}");
        assert_eq!(zero.velocity, 0.0);
    }

    #[test]
    fn a_keep_alive_is_a_second_where_the_route_allows() {
        let l = |min_ms, step_ms, max_ms| Limits { min_ms, max_ms, step_ms, ..Limits::from(&route()) };
        assert_eq!(keep_alive_ms(&l(100, 50, 5000)), 1000);
        assert_eq!(keep_alive_ms(&l(1000, 1000, 5000)), 1000);
        assert_eq!(keep_alive_ms(&l(1500, 1500, 6000)), 1500, "the shortest the robot takes");
        assert_eq!(keep_alive_ms(&l(100, 300, 5000)), 1200, "the next step up");
        assert_eq!(keep_alive_ms(&l(100, 100, 500)), 500, "at most the longest");
    }

    #[test]
    fn a_robot_sent_home_gets_no_keep_alive() {
        let q = queue_with(None, None, 0, Some(Duration::from_secs(15)));
        q.controls.go_home();
        q.until("go home", |q| q.count(&Call::Home) == 1);
        *q.robot.docked.lock().unwrap_or_else(PoisonError::into_inner) = Some(true);
        q.clock.advance(Duration::from_secs(60));
        q.until("docked", |q| !q.controls.status().going_home);
        // Out of remote control: a click enters it again, and nothing went before.
        q.controls.click(Motion::Forward);
        q.until("the click's move", |q| q.robot.moves().len() == 1);
        assert!(q.robot.moves()[0].velocity > 0.0, "the first move after go home is the click: {:?}", q.robot.calls());
    }

    #[test]
    fn a_line_goes_as_one_batch_when_offered() {
        let q = queue(BATCH, None, 0);
        assert_eq!(q.controls.run_line("F0.6 L45 B0.3"), Ok(()));
        q.until("the batch", |q| q.robot.calls().iter().any(is_move));
        q.until("the line to finish", |q| q.controls.status().queued_ms == 0);
        let calls = q.robot.calls();
        assert_eq!(calls.len(), 1, "{calls:?}");
        let Call::Batch(1, moves) = &calls[0] else { unreachable!("{calls:?}") };
        assert_eq!(moves.iter().map(|m| m.duration_ms).collect::<Vec<_>>(), [2000, 1000, 1000]);
    }

    #[test]
    fn a_line_longer_than_a_batch_goes_as_several_with_the_lead_and_none_waits_for_a_reply() {
        // The first batch is never answered while the test runs: it answers only after it has run.
        // The clock moves only when the test says, so the second batch's send time is exact.
        let q = queue(Some(BatchLimits { max_moves: 2, max_ms: 15_000 }), Some(1), 0);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(q.controls.run_line("F0.6 L45 B0.3 R45"), Ok(()));
        q.until("the first batch", |q| q.robot.calls().iter().any(is_move));
        q.clock.advance(Duration::from_millis(2849));
        assert_eq!(q.controls.status().queued_ms, 2000 + 151, "the second batch and the rest of the first");
        q.clock.advance(Duration::from_millis(1));
        q.until("the second batch", |q| q.robot.calls().iter().filter(|c| is_move(c)).count() == 2);
        let timed = q.robot.timed();
        let batches: Vec<(Duration, Vec<u32>)> = timed
            .iter()
            .filter_map(|(t, c)| if let Call::Batch(_, m) = c { Some((*t, m.iter().map(|m| m.duration_ms).collect())) } else { None })
            .collect();
        let durations: Vec<&Vec<u32>> = batches.iter().map(|(_, d)| d).collect();
        assert!(durations.contains(&&vec![2000, 1000]) && durations.contains(&&vec![1000, 1000]), "{timed:?}");
        let second = batches.iter().find(|(_, d)| *d == [1000, 1000]).map(|(t, _)| *t);
        assert_eq!(second, Some(Duration::from_millis(3000).saturating_sub(LEAD)), "planned 3 s, sent 150 ms early: {timed:?}");

        // By duration: 2.5 s at most each.
        let q = queue(Some(BatchLimits { max_moves: 50, max_ms: 2500 }), None, 0);
        assert_eq!(q.controls.run_line("L45 F0.3 F0.6"), Ok(()));
        q.until("the line to be sent", |q| q.robot.calls().iter().filter(|c| is_move(c)).count() == 2);
        q.until("the line to finish", |q| q.controls.status().queued_ms == 0);
        let calls = q.robot.calls();
        // A batch is logged from its own thread: order by seq.
        let mut sent: Vec<(u64, Vec<u32>)> = calls
            .iter()
            .filter_map(|c| match c {
                Call::Batch(seq, m) => Some((*seq, m.iter().map(|m| m.duration_ms).collect())),
                Call::Move(seq, m) => Some((*seq, vec![m.duration_ms])),
                _ => None,
            })
            .collect();
        sent.sort_by_key(|(seq, _)| *seq);
        let sent: Vec<Vec<u32>> = sent.into_iter().map(|(_, d)| d).collect();
        assert_eq!(sent, [vec![1000, 1000], vec![2000]], "{calls:?}");
    }

    #[test]
    fn a_refused_lines_error_goes_with_the_next_line_or_macro_and_the_robots_stays() {
        let q = queue(None, None, 0);
        let error = |q: &Queue| q.controls.status().last_error;
        for taken in ["a line", "a macro"] {
            assert!(q.controls.run_line("W3 W3 W3").is_err() && error(&q).is_some());
            // Waits only: no move is sent that would clear it.
            let ok =
                if taken == "a line" { q.controls.run_line("W0.5").is_ok() } else { q.controls.run_macro(vec![Item::Wait(500)]).is_ok() };
            assert!(ok, "{taken}");
            assert_eq!(error(&q), None, "{taken}");
        }
        *q.robot.fail_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(1);
        assert!(q.controls.run_line("W3 W3 W3").is_err());
        assert_eq!(q.controls.run_line("F0.6"), Ok(()));
        q.until("the robot's error", |q| error(q).is_some());
        q.controls.forget_refused();
        assert_eq!(q.controls.run_line("W0.5"), Ok(()));
        assert!(error(&q).is_some_and(|e| e.contains("taken over")), "{:?}", error(&q));
    }

    #[test]
    fn the_queue_refuses_past_six_seconds_and_keeps_what_it_had() {
        let mut q = queue(None, Some(1), 0);
        let two_s = Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 2000 });
        assert_eq!(q.controls.run_macro(vec![two_s.clone()]), Ok(()));
        q.until("the macro's move to be out", |q| q.robot.moves().len() == 1);
        assert_eq!(q.controls.status().queued_ms, 2000, "the move being sent counts");
        assert_eq!(q.controls.run_line("F0.6"), Ok(()));
        assert_eq!(q.controls.status().queued_ms, 4000);
        let refused = q.controls.run_line("F0.3 W0.5 L45");
        let Err(e) = refused else { unreachable!("{refused:?}") };
        assert_eq!((e.index, e.token.as_str()), (2, "L45"), "{e}");
        assert!(e.reason.contains("queue full"), "{e}");
        assert_eq!(q.controls.status().queued_ms, 4000, "a refused line leaves the queue as it was");
        assert!(q.controls.status().last_error.is_some_and(|m| m.contains("queue full")));
        assert_eq!(q.controls.run_line("F0.6"), Ok(()), "exactly 6 s is allowed");
        assert_eq!(q.controls.status().last_error, None, "a line that is taken clears the refused one's error");
        assert_eq!(q.controls.status().queued_ms, 6000);
        assert!(q.controls.run_line("W0.5").is_err_and(|e| e.index == 0));
        q.release();
        q.until("everything queued to be sent", |q| q.robot.moves().len() == 3);
        q.until("the queue to drain", |q| q.controls.status().queued_ms == 0);
        let moves = q.robot.moves();
        assert!(moves.iter().all(|m| m.omega == 0.0 && m.duration_ms == 2000), "no move of the refused line: {moves:?}");

        // A macro's moves still waiting in the queue count too, and a refused line leaves them.
        let mut q = queue(None, Some(1), 0);
        assert_eq!(q.controls.run_macro(vec![two_s.clone(), two_s.clone(), two_s]), Ok(()));
        q.until("the macro's first move to be out", |q| q.robot.moves().len() == 1);
        assert_eq!(q.controls.status().queued_ms, 6000, "one out, two waiting");
        let refused = q.controls.run_line("F0.3");
        assert!(refused.as_ref().is_err_and(|e| e.reason.contains("queue full")), "{refused:?}");
        assert_eq!(q.controls.status().queued_ms, 6000);
        q.release();
        q.until("the macro to be sent", |q| q.robot.moves().len() == 3);
        q.until("the queue to drain", |q| q.controls.status().queued_ms == 0);
        assert!(q.robot.moves().iter().all(|m| m.duration_ms == 2000), "{:?}", q.robot.moves());
    }

    #[test]
    fn a_late_batch_reply_after_stop_does_not_halt_the_next_line() {
        let mut q = queue(BATCH, Some(1), 0);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        let records = q.records();
        assert_eq!(q.controls.run_line("F0.6 L45"), Ok(()));
        q.until("the batch", |q| q.robot.calls().iter().any(is_move));
        q.controls.stop();
        q.until("the stop", |q| q.count(&Call::Stop) == 1 && q.halts_done());
        assert_eq!(q.controls.run_line("B0.3"), Ok(()));
        q.until("the new line", |q| q.robot.moves().len() == 1);
        // The old batch answers now, long after: the new line must not be halted.
        q.release();
        let late = reply_of(&records, 1);
        assert_eq!(late.result.map(|m| m.seq), Ok(1));
        q.until("halts to settle", Queue::halts_done);
        assert_eq!(q.count(&Call::Stop), 1, "{:?}", q.robot.calls());
    }

    #[test]
    fn a_late_batch_reply_after_go_home_does_not_send_a_driving_robot_home() {
        let mut q = queue(BATCH, Some(1), 0);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        let records = q.records();
        assert_eq!(q.controls.run_line("F0.6 L45"), Ok(()));
        q.until("the batch", |q| q.robot.calls().iter().any(is_move));
        q.controls.go_home();
        q.until("go home", |q| q.count(&Call::Home) == 1);
        q.controls.click(Motion::Forward);
        q.until("the step", |q| !q.robot.moves().is_empty());
        assert_eq!(q.count(&Call::Start), 1, "remote control entered again: {:?}", q.robot.calls());
        q.release();
        let _ = reply_of(&records, 1);
        q.until("halts to settle", Queue::halts_done);
        assert_eq!(q.count(&Call::Home), 1, "the trip home was abandoned: {:?}", q.robot.calls());
        assert_eq!(q.count(&Call::Stop), 0);
        assert!(!q.controls.shared.lock().needs_session, "still in remote control");
    }

    #[test]
    fn a_stop_while_remote_control_starts_again_sends_no_step() {
        let q = queue(None, None, 0);
        q.controls.go_home();
        q.until("go home", |q| q.count(&Call::Home) == 1 && q.halts_done());
        let (release, held) = channel();
        *q.robot.start_hold.lock().unwrap_or_else(PoisonError::into_inner) = Some(held);
        q.controls.click(Motion::Forward);
        q.until("start-session to be out", |q| q.count(&Call::Start) == 1);
        q.controls.stop();
        q.until("the stop", |q| q.count(&Call::Stop) == 1);
        assert!(release.send(()).is_ok());
        q.until("the step to be dropped", |q| q.controls.shared.lock().activity == 0 && q.halts_done());
        assert!(q.robot.moves().is_empty(), "no step after the stop: {:?}", q.robot.calls());
        // Remote control is on again: the next click drives without another start-session.
        q.controls.click(Motion::Forward);
        q.until("the next step", |q| !q.robot.moves().is_empty());
        assert_eq!(q.count(&Call::Start), 1);
    }

    #[test]
    fn without_a_halt_thread_halts_are_sent_inline_and_nothing_wedges() {
        let mut q = queue_without_halter(Some(1));
        q.controls.click(Motion::Forward);
        q.until("the step to be out", |q| q.robot.moves().len() == 1);
        q.controls.stop();
        assert_eq!(q.count(&Call::Stop), 1, "sent inline");
        q.release();
        q.until("the repeated stop, sent by the worker", |q| q.count(&Call::Stop) == 2);
        q.controls.click(Motion::Back);
        q.until("the next step", |q| q.robot.moves().len() >= 2);
    }

    #[test]
    fn a_step_that_overlapped_a_stop_is_stopped_again() {
        let mut q = queue(None, Some(1), 0);
        q.controls.click(Motion::Forward);
        q.until("the step to be out", |q| q.robot.moves().len() == 1);
        q.controls.stop();
        q.until("the stop", |q| q.count(&Call::Stop) == 1);
        q.release();
        q.until("the stop to be repeated after the step's reply", |q| q.count(&Call::Stop) == 2);
        // A later step is not stopped again. (A click's release may race its reply, which allows
        // one more step.)
        q.controls.click(Motion::Back);
        q.until("the next step", |q| q.robot.moves().len() >= 2 && q.controls.status().running.is_none());
        q.until("halts to settle", Queue::halts_done);
        assert_eq!(q.count(&Call::Stop), 2);
    }

    #[test]
    fn an_error_from_a_batch_already_taken_over_is_ignored() {
        // Batch 1 fails only after batch 2 took over: the macro goes on.
        let mut q = queue(Some(BatchLimits { max_moves: 2, max_ms: 15_000 }), Some(1), 0);
        *q.robot.fail_at.lock().unwrap_or_else(PoisonError::into_inner) = Some(1);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        let records = q.records();
        let one_s = Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 });
        assert_eq!(q.controls.run_macro(vec![one_s; 6]), Ok(()));
        q.until("the first batch", |q| q.robot.calls().iter().any(is_move));
        q.clock.advance(Duration::from_millis(1850));
        q.until("the second batch", |q| q.robot.calls().iter().filter(|c| is_move(c)).count() == 2);
        q.release();
        assert!(reply_of(&records, 1).result.is_err(), "batch 1 failed");
        q.clock.advance(Duration::from_millis(2000));
        q.until("the third batch", |q| q.robot.calls().iter().filter(|c| is_move(c)).count() == 3);
        assert_eq!(q.controls.status().last_error, None);
    }

    #[test]
    fn a_macro_may_queue_sixty_seconds() {
        let q = queue(None, Some(1), 0);
        let long = vec![Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 5000 }); 12];
        assert_eq!(q.controls.run_macro(long), Ok(()));
        q.until("the first move to be out", |q| q.robot.moves().len() == 1);
        let over = q.controls.run_macro(vec![Item::Wait(1000)]);
        assert!(over.is_err_and(|e| e.contains("queue full")), "61 s is too much");
        assert!(q.controls.run_line("F0.3").is_err_and(|e| e.reason.contains("queue full")), "a line is held to 6 s");
    }

    #[test]
    fn a_word_may_queue_its_own_cap() {
        let q = queue(None, Some(1), 0);
        let five_s = Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 5000 });
        assert_eq!(q.controls.run_macro_within(vec![five_s.clone(); 20], NESTED_MACRO_CAP_MS), Ok(()), "100 s");
        q.until("the first move to be out", |q| q.robot.moves().len() == 1);
        let over = q.controls.run_macro_within(vec![five_s; 7], NESTED_MACRO_CAP_MS);
        assert!(over.is_err_and(|e| e.contains("at most 120.0 s")), "135 s is too much");
        assert!(q.controls.run_macro(vec![Item::Wait(1000)]).is_err_and(|e| e.contains("at most 60.0 s")));
    }

    #[test]
    fn stop_empties_the_queue_and_sends_nothing_more() {
        let mut q = queue(None, Some(1), 0);
        assert_eq!(q.controls.run_line("F0.6 L45 B0.3"), Ok(()));
        q.until("the first move to be out", |q| q.robot.moves().len() == 1);
        // The first move's reply is still outstanding: stop goes out at once.
        q.controls.stop();
        q.until("the stop", |q| q.robot.calls().last() == Some(&Call::Stop));
        let status = q.controls.status();
        assert_eq!(status.queued_ms, 0, "{status:?}");
        q.release();
        // The move that was out may have reached the robot after the stop: it is stopped again.
        q.until("a second stop after the outstanding reply", |q| q.robot.calls().iter().filter(|c| **c == Call::Stop).count() == 2);
        let calls = q.robot.calls();
        let first_stop = calls.iter().position(|c| *c == Call::Stop).unwrap_or(0);
        assert!(!calls[first_stop..].iter().any(is_move), "no move of the line after the stop: {calls:?}");
        // The next line drives again.
        assert_eq!(q.controls.run_line("L45"), Ok(()));
        q.until("the new line", |q| q.robot.moves().len() == 2);
    }

    #[test]
    fn stop_during_an_outstanding_batch_empties_the_queue() {
        // The batch answers only after it has run: here, never before the stop.
        let mut q = queue(BATCH, Some(1), 0);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        assert_eq!(q.controls.run_line("F0.6 L45 W0.5 B0.3"), Ok(()), "a wait splits the line into two sends");
        q.until("the first batch to be out", |q| q.robot.calls().iter().any(is_move));
        q.controls.stop();
        q.until("the stop, which does not wait for the batch", |q| q.robot.calls().last() == Some(&Call::Stop));
        assert_eq!(q.controls.status().queued_ms, 0);
        q.clock.advance(Duration::from_secs(10));
        q.release();
        q.until("the stop to be repeated", |q| q.robot.calls().iter().filter(|c| **c == Call::Stop).count() == 2);
        assert_eq!(q.robot.calls().iter().filter(|c| is_move(c)).count(), 1, "{:?}", q.robot.calls());
        assert_eq!(q.controls.status().queued_ms, 0);
    }

    #[test]
    fn idle_drop_after_ten_seconds_without_an_action() {
        // Each accept takes 2 s of the virtual clock, so the line stretches past 10 s.
        let six = "F0.3 F0.3 F0.3 F0.3 F0.3 F0.3";
        let q = queue(None, None, 2000);
        assert_eq!(q.controls.run_line(six), Ok(()));
        q.until("the line to be dropped", |q| q.controls.status().last_error.is_some());
        q.until("the last move to run out", |q| q.controls.status().queued_ms == 0);
        let sent = q.robot.moves().len();
        assert_eq!(sent, 5, "sent at 0, 2, 4, 6 and 8 s, each on the last one's reply; dropped at 10 s: {:?}", q.robot.timed());
        let status = q.controls.status();
        assert!(status.last_error.as_deref().is_some_and(|e| e.contains("no action for 10 s")), "{status:?}");
        assert!(!q.robot.calls().contains(&Call::Stop), "the current move finishes");

        // A macro is not dropped.
        let q = queue(None, None, 2000);
        let one_s = Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 });
        assert_eq!(q.controls.run_macro(vec![one_s.clone(); 6]), Ok(()));
        q.until("the macro to finish", |q| q.robot.moves().len() == 6);

        // A macro at the front of the queue does not keep a line behind it from being dropped.
        // The batch's reply is held: it clears the error, maybe before this thread has seen it.
        let mut q = queue(BATCH, Some(2), 0);
        q.clock.manual.store(true, std::sync::atomic::Ordering::Relaxed);
        let macro_moves = vec![one_s.clone(), Item::Wait(500), one_s.clone(), one_s.clone()];
        assert_eq!(q.controls.run_macro(macro_moves), Ok(()));
        assert_eq!(q.controls.run_line("B0.3"), Ok(()));
        q.until("the macro's first move", |q| q.robot.moves().len() == 1);
        q.clock.advance(IDLE_DROP);
        q.until("the line behind the macro to be dropped", |q| {
            q.controls.status().last_error.is_some_and(|e| e.contains("no action for 10 s"))
        });
        q.clock.advance(Duration::from_secs(5));
        q.until("the macro's batch", |q| q.robot.calls().iter().any(|c| matches!(c, Call::Batch(..))));
        q.release();
        q.clock.advance(Duration::from_secs(5));
        q.until("the macro to finish", |q| q.controls.status().queued_ms == 0);
        assert!(q.robot.moves().iter().all(|m| m.velocity > 0.0), "no move of the line: {:?}", q.robot.calls());

        // An action (at 4 s, while the third move is sent) keeps the line going.
        let mut q = queue(None, Some(3), 2000);
        assert_eq!(q.controls.run_line(six), Ok(()));
        q.until("the third move", |q| q.robot.moves().len() == 3);
        q.controls.action();
        q.release();
        q.until("all six", |q| q.robot.moves().len() == 6);
        assert_eq!(q.controls.status().last_error, None);
    }

    #[test]
    fn go_home_clears_and_sends_go_home() {
        let mut q = queue(None, Some(1), 0);
        assert_eq!(q.controls.run_line("F0.6 L45"), Ok(()));
        q.until("the first move to be out", |q| q.robot.moves().len() == 1);
        q.controls.go_home();
        q.until("go home", |q| q.robot.calls().last() == Some(&Call::Home));
        let status = q.controls.status();
        assert!(status.going_home && status.queued_ms == 0, "{status:?}");
        q.release();
        q.until("go home repeated after the outstanding reply", |q| q.robot.calls().iter().filter(|c| **c == Call::Home).count() == 2);
        let calls = q.robot.calls();
        let home = calls.iter().position(|c| *c == Call::Home).unwrap_or(0);
        assert!(!calls[home..].iter().any(is_move), "{calls:?}");
        assert!(!calls.contains(&Call::Stop), "going home is not undone by a stop: {calls:?}");
        *q.robot.docked.lock().unwrap_or_else(PoisonError::into_inner) = Some(true);
        q.clock.advance(Duration::from_secs(1));
        q.until("the robot to report it is docked", |q| !q.controls.status().going_home);
    }

    #[test]
    fn a_click_while_going_home_drives_again() {
        let q = queue(None, None, 0);
        q.controls.go_home();
        assert!(q.controls.status().going_home);
        q.controls.click(Motion::Forward);
        q.until("the step", |q| q.robot.moves().len() == 1);
        assert_eq!(q.robot.calls()[..2], [Call::Home, Call::Start], "remote control is entered again first");
        assert!(!q.controls.status().going_home);
        // A line after that needs no second start-session.
        assert_eq!(q.controls.run_line("L45"), Ok(()));
        q.until("the line", |q| q.robot.moves().len() == 2);
        assert_eq!(q.robot.calls().iter().filter(|c| **c == Call::Start).count(), 1);
        // A line while going home re-enters too.
        q.controls.go_home();
        assert_eq!(q.controls.run_line("L45"), Ok(()));
        q.until("the second line", |q| q.robot.moves().len() == 3);
        assert_eq!(q.robot.calls().iter().filter(|c| **c == Call::Start).count(), 2);
    }

    #[test]
    fn macros_and_sounds_go_through_the_resolver() {
        struct Shapes;
        impl Resolver for Shapes {
            fn moves(&self, name: &str, scale: f64) -> Result<Vec<Item>, String> {
                match name {
                    "nod" => Ok(vec![Item::Move(MoveCmd { velocity: 0.3 * scale, omega: 0.0, duration_ms: 1000 })]),
                    "twice" => Ok(vec![Item::Macro { name: "nod".into(), scale }, Item::Macro { name: "nod".into(), scale }]),
                    "loop" => Ok(vec![Item::Macro { name: "loop".into(), scale }]),
                    _ => Err(format!("no macro named {name}")),
                }
            }
            fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
                if name == "beep" { Ok(vec![0; 480]) } else { Err(format!("no sound named {name}")) }
            }
        }
        let q = queue(None, None, 0);
        let refused = q.controls.run_line("F0.6 @nod");
        assert!(refused.as_ref().is_err_and(|e| e.index == 1 && e.reason.contains("no macro named nod")), "{refused:?}");
        q.controls.set_resolver(Arc::new(Shapes));
        assert_eq!(q.controls.run_line("@twice*0.5"), Ok(()));
        q.until("two nods", |q| q.robot.moves().len() == 2);
        assert!(q.robot.moves().iter().all(|m| (m.velocity - 0.15).abs() < 1e-9));
        let deep = q.controls.run_line("@loop");
        assert!(deep.is_err_and(|e| e.reason.contains("deep")), "a cycle is refused");
        let no_speaker = q.controls.run_line("♪nothing");
        assert!(no_speaker.is_err_and(|e| e.reason.contains("no sound named nothing")));
    }

    #[test]
    fn a_wide_nest_of_zero_length_macros_queues_nothing() {
        let mut book = crate::macros::Book::new(vec![crate::macros::Macro::sound("happy", "C5 E5 G5 /fast")]);
        crate::macros::tests::wide_nest(&mut book);
        let q = queue(None, None, 0);
        q.controls.set_resolver(Arc::new(Mutex::new(book)));
        let line = q.controls.run_line("@l1");
        assert!(line.as_ref().is_err_and(|e| e.reason.contains("too long")), "{line:?}");
        let played = q.controls.run_macro(vec![Item::Macro { name: "l1".into(), scale: 1.0 }]);
        assert!(played.as_ref().is_err_and(|e| e.contains("too long")), "{played:?}");
        assert_eq!(q.controls.status().queued_ms, 0);
        assert_eq!(q.robot.moves(), []);
    }

    #[test]
    fn the_end_of_a_run_halts_a_driving_robot_but_not_one_going_home() {
        let q = queue(None, None, 0);
        assert_eq!(q.controls.run_line("F0.6"), Ok(()));
        q.until("the move", |q| q.robot.moves().len() == 1);
        assert_eq!(q.controls.stop_for_good(), Ok(true));
        assert_eq!(q.robot.calls().last(), Some(&Call::Stop));
        assert!(q.controls.run_line("F0.3").is_err_and(|e| e.reason.contains("ending")));

        let q = queue(None, None, 0);
        q.controls.go_home();
        q.until("go home", |q| q.halts_done() && q.robot.calls().last() == Some(&Call::Home));
        assert_eq!(q.controls.stop_for_good(), Ok(false), "nothing to stop");
        assert!(!q.robot.calls().contains(&Call::Stop), "going home is not undone by a stop: {:?}", q.robot.calls());
        assert!(q.controls.status().going_home);
    }

    /// Calls after the first stop.
    fn after_stop(calls: &[Call]) -> &[Call] {
        let at = calls.iter().position(|c| *c == Call::Stop).unwrap_or(calls.len());
        &calls[at..]
    }

    #[test]
    fn a_line_or_macro_looked_up_while_the_run_ends_is_not_driven() {
        /// `@slow` is one move, looked up only once the test lets it.
        struct Slow {
            entered: Mutex<Sender<()>>,
            go: Mutex<Receiver<()>>,
        }
        impl Resolver for Slow {
            fn moves(&self, _name: &str, _scale: f64) -> Result<Vec<Item>, String> {
                let _ = self.entered.lock().unwrap_or_else(PoisonError::into_inner).send(());
                let _ = self.go.lock().unwrap_or_else(PoisonError::into_inner).recv_timeout(DEADLINE);
                Ok(vec![Item::Move(MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 })])
            }
            fn sound(&self, name: &str) -> Result<Vec<i16>, String> {
                Err(format!("no sound named {name}"))
            }
        }
        let q = queue(None, None, 0);
        let (entered_tx, entered) = channel();
        let (go, go_rx) = channel();
        q.controls.set_resolver(Arc::new(Slow { entered: Mutex::new(entered_tx), go: Mutex::new(go_rx) }));
        std::thread::scope(|s| {
            let line = s.spawn(|| q.controls.run_line("@slow"));
            let played = s.spawn(|| q.controls.run_macro(vec![Item::Macro { name: "slow".into(), scale: 1.0 }]));
            for _ in 0..2 {
                assert!(entered.recv_timeout(DEADLINE).is_ok(), "both are being looked up");
            }
            assert_eq!(q.controls.stop_for_good(), Ok(true));
            for _ in 0..2 {
                assert!(go.send(()).is_ok());
            }
            let line = line.join().unwrap_or(Ok(()));
            assert!(line.is_err_and(|e| e.reason == ENDING), "the line is refused");
            assert_eq!(played.join().unwrap_or(Ok(())), Err(ENDING.to_owned()), "the macro is refused");
        });
        q.controls.shutdown();
        assert_eq!(after_stop(&q.robot.calls()), [Call::Stop]);
    }

    #[test]
    fn nothing_queued_goes_out_once_the_run_is_ending() {
        let q = queue(None, None, 0);
        assert_eq!(q.controls.stop_for_good(), Ok(true));
        {
            // As if a line had slipped in after the stop.
            let mut state = q.controls.shared.lock();
            let m = MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 };
            state.queue.push_back(Queued { entry: Entry::Moves(vec![m]), label: "F0.3".into(), from_line: true, asked: Instant::now() });
            state.pending = Some((Motion::Forward, Instant::now()));
        }
        q.controls.shared.wake.notify_all();
        q.until("the worker to drop them", |q| {
            let state = q.controls.shared.lock();
            state.queue.is_empty() && state.pending.is_none()
        });
        q.controls.shutdown();
        assert_eq!(after_stop(&q.robot.calls()), [Call::Stop]);
    }

    #[test]
    fn shutdown_sends_the_halt_a_last_reply_asks_for() {
        let mut q = queue(None, Some(1), 0);
        assert_eq!(q.controls.run_line("F0.6"), Ok(()));
        q.until("the move to be out", |q| q.robot.moves().len() == 1);
        assert_eq!(q.controls.stop_for_good(), Ok(true));
        let release = q.release.take();
        std::thread::scope(|s| {
            s.spawn(|| q.controls.shutdown());
            q.until("the halt thread to end before the reply", |q| {
                q.controls.halter.lock().unwrap_or_else(PoisonError::into_inner).as_ref().is_some_and(JoinHandle::is_finished)
            });
            assert!(release.as_ref().is_some_and(|r| r.send(()).is_ok()));
        });
        let calls = q.robot.calls();
        assert_eq!(q.count(&Call::Stop), 2, "the move may have reached the robot after the first stop: {calls:?}");
        assert_eq!(calls.last(), Some(&Call::Stop));
    }

    #[test]
    fn a_robot_whose_go_home_failed_is_stopped_at_the_end_of_the_run() {
        let q = queue(None, None, 0);
        q.robot.home_fails.store(true, std::sync::atomic::Ordering::Relaxed);
        q.controls.go_home();
        q.until("go home", |q| q.halts_done() && q.robot.calls().last() == Some(&Call::Home));
        assert_eq!(q.controls.stop_for_good(), Ok(true));
        assert_eq!(q.robot.calls().last(), Some(&Call::Stop));
    }
}
