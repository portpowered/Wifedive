//! Golden replay (Task 7): a [`Sim`] set up to replay a recorded session, and what a replay needs
//! from the core between the recording's lines.
//!
//! The recording itself is the test's business (`tests/support/golden.rs`): it reads the JSON
//! lines, undoes the trace normaliser and pushes each message here at its time, as wire text: JSON
//! values stay in `wire`. What it owns:
//!
//! * the clock grid: a replay runs at the shipped 5 ms tick or on a finer grid (plan 4: 0.1 ms).
//!   Only inputs and the schedule move to the finer grid: the core's own pacing (command retry,
//!   history pacing, owed deadlines) still steps by `TICK_NS`, 5 ms;
//! * the stand-ins: the fake capture at 30 fps from the origin, the fake store and job, and a
//!   fake send buffer behind History, so `DcBuffered` is exercised;
//! * [`Replay::run_before`], which runs every tick with work before a line's time, so the test can
//!   read what the core has sent (such as event ids to answer) before it builds
//!   the line;
//! * [`Note`]s: what the core decided that has no wire message of its own, read after every tick,
//!   for the replay's derived log lines.

use super::{FakeCapture, FakeStore, FakeTransport, Sim, VirtualClock};
use crate::ids::Epoch;
use crate::input::bus::CloseReason;
use crate::input::views::Phase;
use crate::schedule::SessionConfig;
use crate::time::{MonoTime, NtpMs};

/// The store answers 1 ms after each effect leaves its tick.
pub const STORE_DELAY_MS: u64 = 1;
/// The fake send buffer: 1 MiB, reporting below 256 KiB, draining 2 MB/s.
pub const SEND_BUFFER: (u64, u64, u64) = (1 << 20, 1 << 18, 2_000);

/// What the core decided in a tick that the wire does not show by itself.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Note {
    /// A receipt matched a pending text submission.
    TextAccepted,
    /// Something not sent because the session had closed: a server input dropped after close
    /// (so it is never answered), or an effect phase C dropped behind `session.close`.
    Suppressed,
    /// The session started closing (or ended without a close), for this reason.
    Closing(Option<CloseReason>),
}

#[derive(Debug, Clone, Copy, Default)]
struct Seen {
    accepted: u32,
    suppressed: u32,
    closing: bool,
}

/// A sim on a replay's clock, with the stand-ins attached.
pub struct Replay {
    pub sim: Sim,
    origin: MonoTime,
    notes: Vec<(MonoTime, Note)>,
    seen: Seen,
}

impl Replay {
    /// A replay whose recording starts (`dt_ms` 0) at `origin`, ticking every `tick_ns`. Frames
    /// leave the fake capture every 1/30 s from `origin`, in `cfg.epoch`.
    #[must_use]
    pub fn new(cfg: SessionConfig, origin: MonoTime, ntp0: NtpMs, tick_ns: u64) -> Self {
        let mut sim = Sim::with_clock(cfg, VirtualClock::with_period(origin, ntp0, tick_ns));
        sim.capture = Some(FakeCapture::new(origin, cfg.epoch));
        sim.attach_store(FakeStore::new(STORE_DELAY_MS));
        let (cap, low, rate) = SEND_BUFFER;
        sim.attach_transport(FakeTransport::new(cap, low, rate));
        Self { sim, origin, notes: Vec::new(), seen: Seen::default() }
    }

    /// The replay's time `dt_ns` after the recording's start.
    #[must_use]
    pub const fn at(&self, dt_ns: u64) -> MonoTime {
        self.origin.saturating_add_ns(dt_ns)
    }

    #[must_use]
    pub const fn origin(&self) -> MonoTime {
        self.origin
    }

    /// The tick period.
    #[must_use]
    pub const fn tick_ns(&self) -> u64 {
        self.sim.clock.period()
    }

    /// The capture time (NTP) of the newest frame that has left the capture by `t`, if any. The
    /// capture's frames fall every `period_ns` from the origin, whether or not a tick has run.
    #[must_use]
    pub fn newest_frame(&self, t: MonoTime) -> Option<NtpMs> {
        let c = self.sim.capture?;
        if t < self.origin {
            return None;
        }
        let k = t.saturating_since(self.origin).checked_div(c.period_ns).unwrap_or(0);
        Some(self.sim.clock.at(self.origin.saturating_add_ns(k.saturating_mul(c.period_ns))).ntp)
    }

    /// Runs every tick with work strictly before `t`.
    pub fn run_before(&mut self, t: MonoTime) {
        if t.as_ns() > 0 {
            self.run_until(t.saturating_sub_ns(1));
        }
    }

    /// Runs every tick with work up to and including `until`, noting after each what it decided.
    pub fn run_until(&mut self, until: MonoTime) {
        while let Some(t) = self.sim.next_wake() {
            if t > until {
                break;
            }
            self.sim.tick_at(t);
            self.observe(t);
        }
    }

    fn observe(&mut self, t: MonoTime) {
        let sched = self.sim.schedule();
        let accepted = sched.text_input().accepted;
        let c = sched.counters();
        let suppressed = c.after_close.saturating_add(c.dropped_after_close);
        let closing = matches!(sched.phase(), Phase::Closing | Phase::Closed);
        let reason = sched.close_reason();
        for _ in self.seen.accepted..accepted {
            self.notes.push((t, Note::TextAccepted));
        }
        for _ in self.seen.suppressed..suppressed {
            self.notes.push((t, Note::Suppressed));
        }
        if closing && !self.seen.closing {
            self.notes.push((t, Note::Closing(reason)));
        }
        self.seen = Seen { accepted: accepted.max(self.seen.accepted), suppressed: suppressed.max(self.seen.suppressed), closing };
    }

    /// Every note so far, with the tick it was made on.
    #[must_use]
    pub fn notes(&self) -> &[(MonoTime, Note)] {
        &self.notes
    }

    /// The epoch the replay's capture marks frames in.
    #[must_use]
    pub fn epoch(&self) -> Option<Epoch> {
        self.sim.capture.map(|c| c.epoch)
    }
}
