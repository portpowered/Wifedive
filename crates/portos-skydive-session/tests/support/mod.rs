//! The loop tests' rig (wire Task 6): a hand-driven clock, the real rings, recording sinks, and a
//! guard that stops, releases and joins the loop thread whatever happens, so a failed assertion
//! never leaves a thread running. Each test crate uses only some of it.
#![allow(dead_code, unreachable_pub, clippy::unwrap_used, clippy::expect_used)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_core::ids::{Epoch, FrameSeq, Revision};
use portos_skydive_core::input::{CaptureMark, InputKind};
use portos_skydive_core::schedule::{Emitted, Schedule, SessionConfig};
use portos_skydive_core::sim::Sent;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types::Out;
use portos_skydive_session::edge::{Discard, EffectSink, LoopClock, ManualClock, Refused, Sinks};
use portos_skydive_session::rings::{Rings, Senders};
use portos_skydive_session::run_loop::{Loop, LoopReport, StatsCell};
use portos_skydive_transport::transport::Inbound;
use serde_json::json;

/// Runs on every effect a sink sees, before it is recorded (a slow tick, a panic).
pub type Hook = Box<dyn FnMut(&Sent) + Send>;
/// Makes a [`Hook`] that may move the rig's clock.
pub type MakeHook = Box<dyn FnOnce(Arc<ManualClock>) -> Hook>;

pub const LIMIT: Duration = Duration::from_secs(10);
pub const START: MonoTime = MonoTime(1_000_000_000);
pub const NTP0: u64 = 4_006_385_000_000;

pub const CREATED: &str = r#"{"type":"session.created","event_id":"evt:1","session":{"id":"sess_1","state_revision":11144,"window_index":0,"history":{"number":91,"id":"hist:1"},"tools":[]}}"#;

pub fn cfg() -> SessionConfig {
    cfg_at(START)
}

/// A session whose offer and answer were at `start` (the connect deadline counts from it).
pub fn cfg_at(start: MonoTime) -> SessionConfig {
    SessionConfig {
        seed: 3,
        epoch: Epoch(1),
        lifecycle: LifecycleConfig {
            t_offer: start,
            t_answer: start,
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(11_144)), history_number: Some(91), history: None },
        },
        quiet: QuietPeriods::default(),
    }
}

/// A `memory.update` on base `11_143 + n`, padded with `pad` bytes the store keeps.
pub fn update(n: u64, pad: usize) -> String {
    json!({"type":"memory.update","event_id":format!("evt:u{n}"),"update":{"update_id":format!("upd:{n}"),"base_revision":11_143 + n,
        "next_task_id":1,"upsert_tasks":[],"delete_task_ids":[],"upsert_items":[{"id":"i","text":"x".repeat(pad)}],
        "upsert_files":[],"delete_file_ids":[]}})
    .to_string()
}

/// A capture mark taken at `at`, on the rig's clock map.
pub fn mark(n: u64, at: MonoTime) -> InputKind {
    let ntp = NtpMs(NTP0 + at.saturating_since(START) / 1_000_000);
    InputKind::CaptureMark(CaptureMark { seq: FrameSeq(n), ntp, mono: at, epoch: Epoch(1), inspect: false })
}

/// A sink that records into a bounded channel with `try_send` (it never blocks either) and takes
/// at most `room` effects, refusing the rest like a full ring.
pub struct Recorder {
    lane: &'static str,
    log: SyncSender<(&'static str, Sent)>,
    room: usize,
    capacity: usize,
    hook: Option<Hook>,
}

impl EffectSink for Recorder {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        let sent = Sent::from(e);
        if let Some(h) = self.hook.as_mut() {
            h(&sent);
        }
        if self.room == 0 {
            use portos_skydive_core::overflow::{Overflow, OverflowSource};
            let source = match self.lane {
                "store" => OverflowSource::StoreQueue,
                "job" => OverflowSource::JobQueue,
                _ => return Err(Refused::Unavailable),
            };
            return Err(Refused::Overflow(Overflow::full(source, self.capacity)));
        }
        self.room -= 1;
        self.log.try_send((self.lane, sent)).map_err(|_| Refused::Unavailable)
    }
}

/// A running loop thread. Dropping it sets `stop`, releases the manual clock (a sleeping loop
/// wakes) and joins the thread.
pub struct Running {
    pub stop: Arc<AtomicBool>,
    handle: Option<JoinHandle<LoopReport>>,
    clock: Option<Arc<ManualClock>>,
}

impl Running {
    pub fn spawn(lp: Loop, clock: Option<Arc<ManualClock>>) -> Self {
        let stop = Arc::new(AtomicBool::new(false));
        let handle = Some(lp.spawn(Arc::clone(&stop)).unwrap());
        Self { stop, handle, clock }
    }

    pub fn is_finished(&self) -> bool {
        self.handle.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Waits (deadline loop, no fixed sleep) for the thread to end and joins it.
    pub fn join(&mut self) -> std::thread::Result<LoopReport> {
        let end = Instant::now() + LIMIT;
        while !self.is_finished() {
            assert!(Instant::now() < end, "the loop thread did not end");
            std::thread::yield_now();
        }
        self.handle.take().unwrap().join()
    }

    pub fn finish(&mut self) -> LoopReport {
        self.join().expect("the loop thread did not panic")
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(c) = &self.clock {
            c.release();
        }
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

pub struct Rig {
    pub clock: Arc<ManualClock>,
    pub tx: Option<Senders>,
    pub run: Running,
    pub log: Receiver<(&'static str, Sent)>,
    pub stats: StatsCell,
}

/// Every lane but the overlay recorded; `rooms` limits some.
pub fn rig(rooms: &[(&'static str, usize)]) -> Rig {
    rig_with(rooms, None)
}

/// As [`rig`], with a hook on one lane.
pub fn rig_with(rooms: &[(&'static str, usize)], hook: Option<(&'static str, MakeHook)>) -> Rig {
    rig_full(cfg(), rooms, hook, None)
}

/// Makes the executor lane's sink from the senders (the executor ring) and the loop clock.
pub type MakeExec = Box<dyn FnOnce(&Senders, &Arc<dyn LoopClock>) -> Box<dyn EffectSink>>;

/// As [`rig`], with `exec` as the executor sink in place of the recorder.
pub fn rig_exec(exec: MakeExec) -> Rig {
    rig_full(cfg(), &[], None, Some(exec))
}

/// As [`rig_exec`], with the session's config `cfg` (its quiet periods).
pub fn rig_exec_cfg(cfg: SessionConfig, exec: MakeExec) -> Rig {
    rig_full(cfg, &[], None, Some(exec))
}

fn rig_full(cfg: SessionConfig, rooms: &[(&'static str, usize)], hook: Option<(&'static str, MakeHook)>, exec: Option<MakeExec>) -> Rig {
    let clock = Arc::new(ManualClock::new(START, ClockMap { mono0: START, ntp0: NtpMs(NTP0) }));
    let dyn_clock: Arc<dyn LoopClock> = Arc::clone(&clock) as Arc<dyn LoopClock>;
    let (log_tx, log) = sync_channel(4_096);
    let mut hook = hook;
    let mut sink = |lane: &'static str| {
        let room = rooms.iter().find(|(l, _)| *l == lane).map_or(usize::MAX, |(_, n)| *n);
        let mine = hook.as_ref().is_some_and(|(l, _)| *l == lane);
        let hook = if mine { hook.take().map(|(_, make)| make(Arc::clone(&clock))) } else { None };
        Box::new(Recorder { lane, log: log_tx.clone(), room, capacity: room, hook })
    };
    let (tx, rings) = Rings::new(&dyn_clock);
    let executor: Box<dyn EffectSink> = match exec {
        Some(make) => make(&tx, &dyn_clock),
        None => sink("executor"),
    };
    let sinks = Sinks {
        transport: sink("transport"),
        executor,
        capture: sink("capture"),
        overlay: Box::new(Discard),
        store: sink("store"),
        job: sink("job"),
        ui: sink("ui"),
    };
    let lp = Loop::new(Schedule::new(cfg), dyn_clock, rings, sinks);
    let stats = lp.stats();
    let run = Running::spawn(lp, Some(Arc::clone(&clock)));
    Rig { clock, tx: Some(tx), run, log, stats }
}

impl Rig {
    pub fn tx(&self) -> &Senders {
        self.tx.as_ref().unwrap()
    }

    pub fn text(&self, t: &str) {
        self.tx().transport.send(Inbound::Text(t.into())).unwrap();
    }

    /// Opens the data channel and the session in the next tick.
    pub fn open(&self) {
        self.tx().transport.send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
        self.text(CREATED);
        self.step();
    }

    /// The loop asleep at its next boundary; returns it.
    pub fn asleep(&self) -> MonoTime {
        self.clock.asleep(LIMIT).expect("the loop sleeps between ticks")
    }

    /// Lets one tick run and waits for the loop to sleep again.
    pub fn step(&self) {
        assert!(self.clock.step(LIMIT), "the loop ticked and slept again");
    }

    pub fn sent(&self) -> Vec<(&'static str, Sent)> {
        self.log.try_iter().collect()
    }

    pub fn finish(&mut self) -> LoopReport {
        self.run.finish()
    }

    /// Stops it at its next boundary: it wakes, sees `stop` and ends without a tick.
    pub fn stop(&mut self) -> LoopReport {
        let at = self.asleep();
        self.run.stop.store(true, Ordering::Release);
        self.clock.set(at);
        self.finish()
    }

    /// Lets ticks run, one boundary at a time, until the thread ends by itself.
    pub fn run_out(&mut self) -> LoopReport {
        let end = Instant::now() + LIMIT;
        while !self.run.is_finished() {
            assert!(Instant::now() < end, "the loop thread did not end");
            if let Some(at) = self.clock.asleep(Duration::from_millis(20)) {
                self.clock.set(at);
            }
        }
        self.finish()
    }
}

pub fn wires(sent: &[(&'static str, Sent)]) -> Vec<Out> {
    sent.iter().filter_map(|(_, s)| if let Sent::Wire { out, .. } = s { Some(*out) } else { None }).collect()
}
