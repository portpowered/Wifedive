//! Virtual clock and fake edges for tests (feature `sim`).
//!
//! [`Sim`] owns a [`Schedule`] and the inputs the fake threads will produce. [`Sim::run_until`] jumps
//! straight to the next tick that has work (an input arrives, or a deadline is due), so a test that
//! spans minutes runs a few dozen ticks. Nothing here reads a real clock.
//!
//! Sequence numbers count per source from 0, in push order. The fake capture numbers frames from 1:
//! `FrameSeq(0)` is never a frame, because the guard uses it for "no NACK sent yet".

pub mod capture;
pub mod clock;
pub mod executor;
pub mod overlay;
pub mod replay;
pub mod rng;
pub mod store;
pub mod transport;

pub use capture::FakeCapture;
pub use clock::VirtualClock;
pub use executor::{FakeExecutor, Scripted};
pub use overlay::FakeOverlay;
pub use replay::{Note, Replay};
pub use rng::SplitMix64;
pub use store::FakeStore;
pub use transport::FakeTransport;

use crate::effects::Effect;
use crate::ids::{Epoch, EventId, FrameSeq};
use crate::input::{CaptureMark, Input, InputKind, Source};
use crate::schedule::{Emitted, Schedule, SessionConfig, TextRefused};
use crate::systems::history::FRAME_COST;
use crate::time::{MonoTime, Now, NtpMs};
use crate::wire::types::{Out, TextSource};

/// An owned copy of what phase C let through, for tests to inspect after the tick.
#[derive(Debug, Clone, PartialEq)]
pub enum Sent {
    Wire {
        event_id: EventId,
        out: Out,
        text: String,
    },
    /// An effect and the bytes phase C handed over with it (`Emitted::Body`).
    Body {
        effect: Effect,
        body: String,
    },
    Effect(Effect),
}

impl From<Emitted<'_>> for Sent {
    fn from(e: Emitted<'_>) -> Self {
        match e {
            Emitted::Wire { event_id, out, text } => Self::Wire { event_id, out, text: text.to_owned() },
            Emitted::Body { effect, body } => Self::Body { effect, body: body.to_owned() },
            Emitted::Effect { effect, .. } => Self::Effect(effect),
        }
    }
}

/// Hooks around `Schedule::tick`, for a counting allocator or a timer in a test. `pause` and `resume`
/// bracket the sim's own copy of each emitted effect, which is the driver's work, not the core's.
/// Before the tick, `resume` and `pause` also bracket each `Schedule::receive_text` and
/// `receive_user_text` call that feeds it: that is the core's work, counted with the tick that
/// follows (so `before` must not reset what they counted), and left out of its time.
#[derive(Clone, Copy)]
pub struct TickProbe {
    /// Just before the tick, with the number of inputs it gets and the data-channel texts among them.
    pub before: fn(inputs: usize, texts: &[String]),
    pub after: fn(),
    pub pause: fn(),
    pub resume: fn(),
}

/// Runs `f`, the core's work, with the probe counting.
fn probed<T>(probe: Option<TickProbe>, f: impl FnOnce() -> T) -> T {
    if let Some(p) = probe {
        (p.resume)();
    }
    let out = f();
    if let Some(p) = probe {
        (p.pause)();
    }
    out
}

/// An input not yet handed to the schedule.
#[derive(Debug, Clone)]
enum Payload {
    Kind(Box<InputKind>),
    /// Data-channel text: handed to `Schedule::receive_text` on the tick it is drained.
    Text(String),
    /// User text: handed to `Schedule::receive_user_text` on the tick it is drained.
    UserText(String, TextSource),
}

#[derive(Debug, Clone)]
struct Pending {
    /// When the loop thread can drain it. Usually the stamp; later for a late arrival.
    arrives: MonoTime,
    stamp: MonoTime,
    source: Source,
    seq: u32,
    payload: Payload,
}

/// Test-only phase C adapter. The arena is valid during the callback only.
pub type Component = Box<dyn FnMut(MonoTime, Emitted<'_>) -> Option<InputKind>>;

/// A schedule on a virtual clock, with the fake threads' inputs queued by arrival.
pub struct Sim {
    pub clock: VirtualClock,
    sched: Box<Schedule>,
    pending: Vec<Pending>,
    seqs: [u32; crate::metrics::SOURCES],
    next_frame: u64,
    sent: Vec<(MonoTime, Sent)>,
    /// Answers `Execute`; on by default (2 ms per command).
    pub executor: Option<FakeExecutor>,
    /// An optional component in place of the scripted executor. Reports arrive next tick.
    pub component: Option<Component>,
    /// Frame marks at 30 fps and inspect IDRs; off by default (tests push marks themselves).
    pub capture: Option<FakeCapture>,
    pub overlay: FakeOverlay,
    /// The fake store and job, when attached: fed what each tick sends, answering as inputs.
    store: Option<FakeStore>,
    /// The fake send buffer, when attached: takes each tick's frames and reports `DcBuffered`.
    transport: Option<FakeTransport>,
    /// Called around every tick, when set.
    pub probe: Option<TickProbe>,
}

impl Sim {
    /// Ticks fall on `mono0 + k * 5 ms`.
    #[must_use]
    pub fn new(cfg: SessionConfig, mono0: MonoTime, ntp0: NtpMs) -> Self {
        Self::with_clock(cfg, VirtualClock::new(mono0, ntp0))
    }

    /// Ticks fall on `clock`'s grid.
    #[must_use]
    pub fn with_clock(cfg: SessionConfig, clock: VirtualClock) -> Self {
        Self {
            clock,
            sched: Schedule::new(cfg),
            pending: Vec::new(),
            seqs: [0; crate::metrics::SOURCES],
            next_frame: 1,
            sent: Vec::new(),
            executor: Some(FakeExecutor::new(2)),
            component: None,
            capture: None,
            overlay: FakeOverlay::default(),
            store: None,
            transport: None,
            probe: None,
        }
    }

    /// Puts a send buffer behind the schedule: from the next tick on it takes the frames and
    /// reports the room it has.
    pub fn attach_transport(&mut self, transport: FakeTransport) {
        self.transport = Some(transport);
    }

    #[must_use]
    pub const fn transport(&self) -> Option<&FakeTransport> {
        self.transport.as_ref()
    }

    /// Puts `store` behind the schedule: from the next tick on it gets the store and job effects
    /// and answers them.
    pub fn attach_store(&mut self, store: FakeStore) {
        self.store = Some(store);
    }

    #[must_use]
    pub const fn store(&self) -> Option<&FakeStore> {
        self.store.as_ref()
    }

    pub const fn store_mut(&mut self) -> Option<&mut FakeStore> {
        self.store.as_mut()
    }

    /// Lets every answer a paused store held out at `stamp`, in order.
    pub fn resume_store(&mut self, stamp: MonoTime) {
        if let Some(store) = &mut self.store {
            store.resume(stamp);
        }
        self.collect_store();
    }

    /// Hands the job, the store and the transport what the tick at `t` sent, from `from` on, and
    /// queues their answers.
    fn feed_edges(&mut self, from: usize, t: MonoTime) {
        let mut frames = Vec::new();
        for (_, s) in self.sent.get(from..).unwrap_or_default() {
            if let Sent::Effect(Effect::WireHistory(f)) = s {
                let pool = self.store.as_ref().map(FakeStore::frames);
                let len =
                    pool.and_then(|p| p.get(usize::try_from(f.index).ok()?)).map_or(u64::from(FRAME_COST), |b| b.bytes().len() as u64);
                frames.push(len);
            } else if let Some(store) = &mut self.store {
                store.feed(t, s, self.sched.session().and_then(|info| info.revision));
            }
        }
        if let Some(report) = self.transport.as_mut().and_then(|tr| tr.take(t, &frames)) {
            self.push(report.0, report.1);
        }
        self.collect_store();
    }

    fn collect_store(&mut self) {
        let answers = self.store.as_mut().map_or_else(Vec::new, FakeStore::take_out);
        for (stamp, kind) in answers {
            self.push(stamp, kind);
        }
    }

    fn next_seq(&mut self, source: Source) -> u32 {
        let slot = self.seqs.get_mut(usize::from(source.rank()));
        slot.map_or(0, |s| {
            let v = *s;
            *s = s.saturating_add(1);
            v
        })
    }

    fn queue(&mut self, arrives: MonoTime, stamp: MonoTime, source: Source, payload: Payload) -> u32 {
        let seq = self.next_seq(source);
        self.pending.push(Pending { arrives, stamp, source, seq, payload });
        seq
    }

    /// `kind` stamped `stamp`, drained on the first tick at or after it. Returns its `seq`.
    pub fn push(&mut self, stamp: MonoTime, kind: InputKind) -> u32 {
        self.queue(stamp, stamp, kind.source(), Payload::Kind(Box::new(kind)))
    }

    /// `kind` stamped `stamp` but drained only on the first tick at or after `arrives`, as from a
    /// thread that was slow to hand it over.
    pub fn push_late(&mut self, stamp: MonoTime, arrives: MonoTime, kind: InputKind) -> u32 {
        self.queue(arrives, stamp, kind.source(), Payload::Kind(Box::new(kind)))
    }

    /// A data-channel text message received at `stamp`.
    pub fn push_text(&mut self, stamp: MonoTime, text: &str) -> u32 {
        self.queue(stamp, stamp, Source::Transport, Payload::Text(text.to_owned()))
    }

    /// Text the user typed or spoke at `stamp`.
    pub fn push_user_text(&mut self, stamp: MonoTime, text: &str, source: TextSource) -> u32 {
        self.queue(stamp, stamp, Source::Ui, Payload::UserText(text.to_owned(), source))
    }

    /// A capture mark for the next frame (numbered from 1), left the capture path at `stamp`.
    pub fn push_mark(&mut self, stamp: MonoTime, epoch: Epoch, inspect: bool) -> FrameSeq {
        let seq = FrameSeq(self.next_frame);
        self.next_frame = self.next_frame.saturating_add(1);
        let ntp = self.clock.at(stamp).ntp;
        self.push(stamp, InputKind::CaptureMark(CaptureMark { seq, ntp, mono: stamp, epoch, inspect }));
        seq
    }

    /// Runs one tick at `t` (which should be tick-aligned and after the last), handing over every
    /// input that has arrived by then.
    ///
    /// Back-pressure as the real driver does it (`HOLD_BYTES`): a text the schedule refuses for now
    /// stays queued, and so does every transport input after it, in order, for the next tick.
    pub fn tick_at(&mut self, t: MonoTime) {
        if let Some(c) = self.capture.as_mut() {
            let (epoch, frames) = (c.epoch, c.frames_until(t));
            for f in frames {
                self.push_mark(f, epoch, false);
            }
        }
        let now: Now = self.clock.advance(t);
        let (due, rest): (Vec<Pending>, Vec<Pending>) = core::mem::take(&mut self.pending).into_iter().partition(|p| p.arrives <= t);
        let mut inputs = Vec::with_capacity(due.len());
        let mut kept = Vec::new();
        let mut ring_blocked = false;
        let mut texts = Vec::new();
        for p in due {
            if ring_blocked && p.source == Source::Transport {
                kept.push(p);
                continue;
            }
            let kind = match &p.payload {
                Payload::Kind(k) => Some(**k),
                Payload::Text(text) => match probed(self.probe, || self.sched.receive_text(text)) {
                    Ok(kind) => {
                        if self.probe.is_some() {
                            texts.push(text.clone());
                        }
                        Some(kind)
                    }
                    Err(TextRefused::NotNow) => {
                        ring_blocked = true;
                        kept.push(p);
                        continue;
                    }
                    // Never for a data-channel text: over the cap it is `DcOversized`.
                    Err(TextRefused::TooLarge) => None,
                },
                Payload::UserText(text, source) => match probed(self.probe, || self.sched.receive_user_text(text, *source)) {
                    Ok(kind) => Some(kind),
                    Err(TextRefused::NotNow) => {
                        kept.push(p);
                        continue;
                    }
                    Err(TextRefused::TooLarge) => None,
                },
            };
            if let Some(kind) = kind {
                inputs.push(Input { stamp: p.stamp, received: None, source: p.source, seq: p.seq, kind });
            }
        }
        kept.extend(rest);
        self.pending = kept;
        let from = self.sent.len();
        self.tick_probed(now, inputs, &texts, t);
        self.feed_edges(from, t);
        self.fake_edges(from, t);
    }

    /// One `Schedule::tick` at `t`, between the probe's hooks; what phase C sends is copied to `sent`.
    fn tick_probed(&mut self, now: Now, inputs: Vec<Input>, texts: &[String], t: MonoTime) {
        let mut reports = Vec::new();
        let sent = &mut self.sent;
        let probe = self.probe;
        if let Some(p) = probe {
            (p.before)(inputs.len(), texts);
        }
        self.sched.tick(now, inputs, |e| {
            if let Some(p) = probe {
                (p.pause)();
            }
            if let Some(report) = self.component.as_mut().and_then(|run| run(t, e)) {
                reports.push(report);
            }
            sent.push((t, Sent::from(e)));
            if let Some(p) = probe {
                (p.resume)();
            }
        });
        if let Some(p) = probe {
            (p.after)();
        }
        for report in reports {
            self.push(t.saturating_add_ns(crate::time::TICK_NS), report);
        }
    }

    /// The fake executor, capture and overlay answer the effects of the tick at `t`.
    fn fake_edges(&mut self, from: usize, t: MonoTime) {
        let effects: Vec<Effect> = self
            .sent
            .get(from..)
            .unwrap_or_default()
            .iter()
            .filter_map(|(_, e)| match e {
                Sent::Effect(e) | Sent::Body { effect: e, .. } => Some(*e),
                Sent::Wire { .. } => None,
            })
            .collect();
        for e in effects {
            if let Some((at, generation)) = self.overlay.take(t, e) {
                self.push(at, InputKind::ReviewContinue(generation));
            }
            if let Effect::Execute { id, cmd, .. } = e
                && let Some((at, kind)) = self.executor.as_mut().map(|x| x.execute(t, id, cmd))
            {
                self.push(at, kind);
            }
            if e == Effect::ReleaseAll
                && let Some(x) = self.executor.as_mut()
            {
                x.released = x.released.saturating_add(1);
            }
            if let Effect::InspectCapture { request, .. } = e
                && self.capture.is_some_and(|c| c.sends_inspect)
            {
                let (at, sent) = FakeCapture::inspect(t, request, self.clock.at(t).ntp);
                self.push(at, InputKind::InspectSent(sent));
            }
        }
    }

    /// The next tick with work: an input arriving or a deadline due. `None` when there is none.
    #[must_use]
    pub fn next_wake(&self) -> Option<MonoTime> {
        let arrival = self.pending.iter().map(|p| p.arrives).min();
        let frame = self.capture.map(|c| c.next);
        let wanted = [arrival, self.sched.deadline(), frame].into_iter().flatten().min()?;
        Some(self.clock.next_tick(wanted))
    }

    /// Runs every tick with work up to and including `until`, jumping over idle ticks. Returns the
    /// number of ticks run.
    pub fn run_until(&mut self, until: MonoTime) -> u32 {
        let mut ran = 0u32;
        while let Some(t) = self.next_wake() {
            if t > until {
                break;
            }
            self.tick_at(t);
            ran = ran.saturating_add(1);
        }
        ran
    }

    /// Everything phase C let through so far, with the tick it left on.
    #[must_use]
    pub fn sent(&self) -> &[(MonoTime, Sent)] {
        &self.sent
    }

    /// Takes everything sent so far.
    pub fn take_sent(&mut self) -> Vec<(MonoTime, Sent)> {
        core::mem::take(&mut self.sent)
    }

    #[must_use]
    pub fn schedule(&self) -> &Schedule {
        &self.sched
    }

    pub fn schedule_mut(&mut self) -> &mut Schedule {
        &mut self.sched
    }
}
