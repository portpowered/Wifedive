//! The input edge (wire Task 10): the core's `Execute` effects run on the input crate's executor, and
//! its reports go back to the core as `InputKind::ExecReport`. The only place that names both the
//! core's command types and the input crate's (the boundaries rule).
//!
//! Policy (display grant, own-window refusal, what real input means) is not here: the edge converts
//! and reports. Real input interrupts a command and is reported as `Interrupted`; it never ends the
//! session. Everything the executor holds is released when the lane is dropped (I9).

use std::io;
use std::sync::atomic::{AtomicU8, AtomicU64, Ordering};
use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::sync::{Arc, Weak};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::bounded::{ArenaRead, ArenaRef};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::{ExecReport as CoreReport, InputKind};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::{self as core, HeldKey, HeldKeys, ResultCode, ResultStatus};
use portos_skydive_transport::timing::{ObservationInbox, ObservationSender, observations};

use portos_skydive_input::command::{self as input, Button, KeyRef};
use portos_skydive_input::edge::{CoordEpoch, ExecReport, Failure, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, ExecutorHandle, MapSource, SubmitError, spawn};
use portos_skydive_input::keymap::{Modifier, Modifiers};
use portos_skydive_input::sink::InputSink;

use super::{EffectSink, LoopClock, Refused};
use crate::rings::InRing;

/// Reports waiting for the pump; the executor retries when it is full.
const REPORTS_CAP: usize = 16;

/// A command the executor has no form for (not an input command, or a field it cannot read). The
/// lane answers it `failed` / `invalid_command`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unsupported(pub &'static str);

fn text<'a>(arena: ArenaRead<'a>, r: ArenaRef, what: &'static str) -> Result<&'a str, Unsupported> {
    std::str::from_utf8(arena.get(r)).map_err(|_| Unsupported(what))
}

fn button(arena: ArenaRead<'_>, b: Option<ArenaRef>) -> Result<Button, Unsupported> {
    b.map_or(Ok(Button::Left), |r| Button::from_name(text(arena, r, "button")?).ok_or(Unsupported("button")))
}

fn key(arena: ArenaRead<'_>, k: core::Key) -> Result<KeyRef, Unsupported> {
    match k {
        core::Key::Named(r) => Ok(KeyRef::Name(text(arena, r, "key")?.to_owned())),
        core::Key::Character(r) => {
            let mut it = text(arena, r, "character")?.chars();
            match (it.next(), it.next()) {
                (Some(c), None) => Ok(KeyRef::Char(c)),
                _ => Err(Unsupported("character")),
            }
        }
    }
}

const fn coord(c: core::Coord) -> input::Coord {
    match c {
        core::Coord::Absolute(v) => input::Coord::Absolute(v),
        core::Coord::Relative(v) => input::Coord::Relative(v),
    }
}

/// The input crate's command for a core command, read from the outbox arena. The Mac key names the
/// model uses (`cmd`, `option`, `delete`) are the executor's keymap to translate, not this edge's.
///
/// # Errors
/// [`Unsupported`] for a command that is not an input command, or whose text is not valid.
pub fn to_input_command(cmd: &core::Command, arena: ArenaRead<'_>) -> Result<input::Command, Unsupported> {
    use core::Command as C;
    Ok(match *cmd {
        C::Move { x, y } => input::Command::Move { x: coord(x), y: coord(y) },
        C::Click { button: b } => input::Command::Click { button: button(arena, b)?, count: 1 },
        C::Drag { button: b } => input::Command::Drag { button: button(arena, b)? },
        C::Press { key: k } => input::Command::Press(key(arena, k)?),
        C::Hold { key: k } => input::Command::Hold(key(arena, k)?),
        C::Release => input::Command::Release,
        C::Text { text: t } => input::Command::Text(text(arena, t, "text")?.to_owned()),
        C::Hotkey { argument: Some(r), .. } => input::Command::Spotlight(text(arena, r, "argument")?.to_owned()),
        C::Hotkey { name, argument: None } => input::Command::Hotkey(text(arena, name, "hotkey")?.to_owned()),
        C::Scroll { dx, dy } => input::Command::Scroll { dx, dy },
        _ => return Err(Unsupported("not an input command")),
    })
}

/// Maps the executor's `Instant`s onto the session's monotonic clock, sampled as a pair once: the
/// one origin capture, executor and model clock share (core spec 5.4 rule 4).
#[derive(Debug, Clone, Copy)]
pub struct InstantMap {
    instant: Instant,
    mono: MonoTime,
}

impl InstantMap {
    #[must_use]
    pub const fn new(instant: Instant, mono: MonoTime) -> Self {
        Self { instant, mono }
    }

    pub(crate) const fn anchor(self) -> (Instant, MonoTime) {
        (self.instant, self.mono)
    }

    /// The loop clock and `Instant::now()` taken together.
    #[must_use]
    pub fn sample(clock: &dyn LoopClock) -> Self {
        Self { instant: Instant::now(), mono: clock.now() }
    }

    #[must_use]
    pub fn at(&self, t: Instant) -> MonoTime {
        let ns = |d: std::time::Duration| u64::try_from(d.as_nanos()).unwrap_or(u64::MAX);
        if t >= self.instant {
            self.mono.saturating_add_ns(ns(t.duration_since(self.instant)))
        } else {
            self.mono.saturating_sub_ns(ns(self.instant.duration_since(t)))
        }
    }
}

const MODIFIER_ORDER: [(Modifier, &str); 5] =
    [(Modifier::Cmd, "cmd"), (Modifier::Ctrl, "ctrl"), (Modifier::Option, "option"), (Modifier::Shift, "shift"), (Modifier::Fn, "fn")];

/// The Mac modifiers held, as the core's held keys (a fixed order: the set has no press order).
#[must_use]
pub fn held_keys(m: Modifiers) -> HeldKeys {
    let mut held = HeldKeys::new();
    for (modifier, name) in MODIFIER_ORDER {
        if m.contains(modifier)
            && let Some(k) = HeldKey::from_name(name)
        {
            let _ = held.push(k);
        }
    }
    held
}

fn modifiers_from_bits(bits: u8) -> Modifiers {
    MODIFIER_ORDER.iter().fold(
        Modifiers::NONE,
        |m, (modifier, _)| {
            if Modifiers::NONE.with(*modifier).bits() & bits == 0 { m } else { m.with(*modifier) }
        },
    )
}

/// The core's status and code for how a command ended (a point outside the picture is the command's
/// fault: `invalid_command`; real input is `interrupted`, `user_input`).
fn status(o: &Outcome) -> (ResultStatus, Option<ResultCode>) {
    match o {
        Outcome::Succeeded => (ResultStatus::Succeeded, None),
        Outcome::Interrupted => (ResultStatus::Interrupted, Some(ResultCode::UserInput)),
        Outcome::Failed(Failure::OutOfBounds(_)) => (ResultStatus::Failed, Some(ResultCode::InvalidCommand)),
        Outcome::Failed(Failure::Spotlight(_)) => (ResultStatus::Failed, Some(ResultCode::ExecutionFailed)),
        Outcome::Failed(_) => (ResultStatus::Failed, None),
    }
}

/// The executor's report as the core's input.
#[must_use]
pub fn to_core_report(r: ExecReport, map: &InstantMap) -> InputKind {
    let (status, code) = status(&r.outcome);
    InputKind::ExecReport(CoreReport { id: IdStr::new_truncated(&r.id), status, code, held: held_keys(r.held), at: map.at(r.finished) })
}

/// The loop's handle on the lane: one effect sink for `Sinks::executor`.
pub struct ExecSink {
    timing: ObservationSender<crate::latency::ExecTiming>,
    exec: Weak<ExecutorHandle>,
    ring: InRing<InputKind>,
    held: Arc<AtomicU8>,
    map: InstantMap,
}

impl ExecSink {
    /// Answers a command the lane cannot run `failed` / `invalid_command` (the held keys as last
    /// reported, so the core's view of them does not reset).
    fn fail(&self, id: IdStr) -> Result<(), Refused> {
        let held = held_keys(modifiers_from_bits(self.held.load(Ordering::Acquire)));
        let started_native = Instant::now();
        let at = self.map.at(started_native);
        self.timing.observe(crate::latency::ExecTiming { id, started: at, started_native, finished: at, timing: None });
        let r = CoreReport { id, status: ResultStatus::Failed, code: Some(ResultCode::InvalidCommand), held, at };
        self.ring.send(InputKind::ExecReport(r)).map_err(|_| Refused::Unavailable)
    }
}

impl EffectSink for ExecSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        let Emitted::Effect { effect, arena } = e else { return Err(Refused::Unavailable) };
        let exec = self.exec.upgrade().ok_or(Refused::Unavailable)?;
        match effect {
            Effect::CancelSpotlight => exec.cancel_spotlight().map_err(|_| Refused::Unavailable),
            Effect::ReleaseAll => {
                exec.release_all();
                #[cfg(any(test, feature = "test-util"))]
                super::shutdown_trace::record(super::shutdown_trace::Dispatch::ReleaseAll);
                // Everything is up, as the router's refused-`Execute` answer assumes (`route.rs`).
                self.held.store(0, Ordering::Release);
                Ok(())
            }
            Effect::Execute { id, cmd, epoch } => match to_input_command(&cmd, arena) {
                Ok(c) => exec.execute(id.as_str(), c, CoordEpoch(u64::from(epoch.0))).map_err(|_| Refused::Unavailable),
                Err(_) => self.fail(id),
            },
            _ => Err(Refused::Unavailable),
        }
    }
}

/// Releases everything held, from any thread (a panic hook, a screen lock, a display change). A
/// no-op once the lane is gone: dropping it released everything. The default handle is of no lane
/// (a test's media lane, which has no executor).
#[derive(Clone)]
pub struct ReleaseHandle {
    exec: Weak<ExecutorHandle>,
}

impl Default for ReleaseHandle {
    fn default() -> Self {
        Self { exec: Weak::new() }
    }
}

impl ReleaseHandle {
    pub fn release_all(&self) {
        if let Some(e) = self.exec.upgrade() {
            e.release_all();
        }
    }

    /// Releases everything held and waits, at most `within`, until the executor has: for a caller
    /// about to lose the machine (the computer going to sleep), whose ups must reach the desktop
    /// before it stops. `true` once they have, or when there is no lane or its thread has ended
    /// (which released everything on its way out). `false`: not confirmed in time, or the job could
    /// not be queued. The executor is not held while waiting, so the lane can still end meanwhile.
    #[must_use]
    pub fn release_now(&self, within: Duration) -> bool {
        let Some(heard) = self.exec.upgrade().map(|e| e.release_all_acked()) else { return true };
        match heard {
            Ok(heard) => !matches!(heard.recv_timeout(within), Err(RecvTimeoutError::Timeout)),
            Err(SubmitError::Closed) => true,
            Err(SubmitError::Full) => false,
        }
    }
}

/// The executor thread and the pump that turns its reports into core inputs. Dropping the lane (never
/// on the loop thread, it joins) releases everything held and joins both threads, whatever the loop sent (core spec 5.4, Closing).
pub struct InputLane {
    exec: Option<Arc<ExecutorHandle>>,
    pump: Option<JoinHandle<()>>,
    ring: InRing<InputKind>,
    held: Arc<AtomicU8>,
    refused: Arc<AtomicU64>,
    map: InstantMap,
    timing: Option<ObservationInbox<crate::latency::ExecTiming>>,
    timing_out: ObservationSender<crate::latency::ExecTiming>,
    /// The executor's input epoch: the physical input monitor bumps it (`edge::hooks`).
    epoch: InputEpoch,
}

impl InputLane {
    pub(crate) fn connect_spotlight(&self, overlay: &super::overlay::OverlayThread) -> io::Result<()> {
        self.exec.as_ref().ok_or(io::ErrorKind::BrokenPipe)?.set_spotlight_box(overlay.spotlight_box())
    }

    pub(crate) fn take_timing(&mut self) -> Option<ObservationInbox<crate::latency::ExecTiming>> {
        self.timing.take()
    }

    /// Starts the input thread on `sink` and the pump that feeds `ring` (the executor ring of
    /// `Rings::new`). `epoch` is the physical-input monitor's: real input bumps it.
    ///
    /// # Errors
    /// The OS refused a thread.
    pub fn spawn<S: InputSink>(
        sink: S,
        maps: Arc<dyn MapSource>,
        epoch: InputEpoch,
        cfg: Config,
        ring: InRing<InputKind>,
        map: InstantMap,
    ) -> io::Result<Self> {
        let (tx, rx) = sync_channel::<ExecReport>(REPORTS_CAP);
        let (timing_out, timing) = observations(REPORTS_CAP);
        let timing_tx = timing_out.clone();
        let exec = spawn(sink, maps, epoch.clone(), cfg, tx)?;
        let held = Arc::new(AtomicU8::new(0));
        let refused = Arc::new(AtomicU64::new(0));
        let (pump_ring, pump_held, pump_refused) = (ring.clone(), Arc::clone(&held), Arc::clone(&refused));
        let pump = std::thread::Builder::new().name("skydive-input-pump".to_owned()).spawn(move || {
            // Ends when the executor thread does and drops its end. A report the loop cannot take
            // (its ring is gone, or full: one command is in flight, so it cannot be) is counted.
            for r in rx {
                if let Ok(id) = IdStr::new(&r.id) {
                    timing_tx.observe(crate::latency::ExecTiming {
                        id,
                        started: map.at(r.started),
                        started_native: r.started,
                        finished: map.at(r.finished),
                        timing: Some(r.timing.clone()),
                    });
                }
                pump_held.store(r.held.bits(), Ordering::Release);
                if pump_ring.send(to_core_report(r, &map)).is_err() {
                    pump_refused.fetch_add(1, Ordering::Relaxed);
                }
            }
        })?;
        Ok(Self { exec: Some(Arc::new(exec)), pump: Some(pump), ring, held, refused, map, timing: Some(timing), timing_out, epoch })
    }

    /// The executor's input epoch, for the physical input monitor: real input bumps it and the
    /// command running stops at its next step, without waiting for the loop.
    #[must_use]
    pub fn epoch(&self) -> InputEpoch {
        self.epoch.clone()
    }

    /// Reports the loop's ring did not take (it is full or the loop is gone).
    #[must_use]
    pub fn refused_reports(&self) -> u64 {
        self.refused.load(Ordering::Relaxed)
    }

    /// A strong copy of the executor handle, so a test can hold the lane's drop at its wait for the
    /// last copy. Not for the worker: a copy kept past the lane's drop delays its joins.
    #[doc(hidden)]
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn test_strong_handle(&self) -> Option<Arc<ExecutorHandle>> {
        self.exec.clone()
    }

    /// The sink for `Sinks::executor`. It cannot keep the executor alive.
    #[must_use]
    pub fn sink(&self) -> ExecSink {
        ExecSink {
            exec: self.weak(),
            ring: self.ring.clone(),
            held: Arc::clone(&self.held),
            map: self.map,
            timing: self.timing_out.clone(),
        }
    }

    #[must_use]
    pub fn release_handle(&self) -> ReleaseHandle {
        ReleaseHandle { exec: self.weak() }
    }

    fn weak(&self) -> Weak<ExecutorHandle> {
        self.exec.as_ref().map_or_else(Weak::new, Arc::downgrade)
    }

    /// The session ended: releases everything held and joins the threads.
    pub fn end(self) {}
}

/// An input lane the session can start (wire plan "Threads", `skydive-input`): the executor on the
/// real desktop (wire Task 19) or on `FakeSink` (M2).
pub trait InputStart: Send {
    /// Starts the lane, reporting into `ring` (the executor ring) with times on `origin`.
    ///
    /// # Errors
    /// The OS refused a thread.
    fn start(self: Box<Self>, ring: InRing<InputKind>, origin: InstantMap) -> io::Result<InputLane>;
}

/// The executor on `sink`, with its coordinate maps, the physical-input epoch and its config.
pub struct SinkLane<S> {
    pub sink: S,
    pub maps: Arc<dyn MapSource>,
    pub epoch: InputEpoch,
    pub config: Config,
}

impl<S: InputSink> InputStart for SinkLane<S> {
    fn start(self: Box<Self>, ring: InRing<InputKind>, origin: InstantMap) -> io::Result<InputLane> {
        let Self { sink, maps, epoch, config } = *self;
        InputLane::spawn(sink, maps, epoch, config, ring, origin)
    }
}

impl Drop for InputLane {
    /// Releases everything held, ends the input thread and joins it and the pump. It blocks on
    /// those joins, so it must never run on the loop thread (I16): drop the lane after the loop has
    /// ended, from the thread that owns the session.
    fn drop(&mut self) {
        if let Some(mut arc) = self.exec.take() {
            arc.release_all();
            // The loop's sink holds a strong copy only for the length of one `send`; wait for it to
            // go, so the last copy (and so the join in `ExecutorHandle::drop`) is never the loop's.
            loop {
                match Arc::try_unwrap(arc) {
                    Ok(handle) => {
                        #[cfg(any(test, feature = "test-util"))]
                        joiner::record();
                        handle.shutdown();
                        break;
                    }
                    Err(a) => {
                        arc = a;
                        std::thread::yield_now();
                    }
                }
            }
        }
        if let Some(p) = self.pump.take() {
            let _ = p.join();
        }
    }
}

/// Which thread joined an executor last (W10's open question, answered in wire Task 19): the
/// session tests read it to check that the loop thread never does (I16).
#[cfg(any(test, feature = "test-util"))]
pub mod joiner {
    use std::sync::{Mutex, PoisonError};

    static LAST: Mutex<Option<String>> = Mutex::new(None);

    pub(super) fn record() {
        let name = std::thread::current().name().unwrap_or("unnamed").to_owned();
        *LAST.lock().unwrap_or_else(PoisonError::into_inner) = Some(name);
    }

    /// The name of the thread that last joined an executor, if any has.
    #[must_use]
    pub fn last() -> Option<String> {
        LAST.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}
