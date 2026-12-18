//! The fake capture path: a frame mark every 1/30 s, and the inspect IDR 30 ms after it is asked
//! for.

use crate::ids::Epoch;
use crate::input::InspectSent;
use crate::time::{MonoTime, NtpMs};

/// 30 fps.
pub const FRAME_NS: u64 = 33_333_333;
/// How long the encoder takes to send the inspect IDR.
pub const INSPECT_NS: u64 = 30_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FakeCapture {
    /// When the next frame mark leaves the capture path.
    pub next: MonoTime,
    pub period_ns: u64,
    pub epoch: Epoch,
    /// Whether the encoder sends the inspect IDR it is asked for (`InspectSent`). A replay of a
    /// recording whose capture never sent one turns it off.
    pub sends_inspect: bool,
}

impl FakeCapture {
    /// Frames from `first` on, at 30 fps.
    #[must_use]
    pub const fn new(first: MonoTime, epoch: Epoch) -> Self {
        Self { next: first, period_ns: FRAME_NS, epoch, sends_inspect: true }
    }

    /// The stamps of every frame due by `t`, in order.
    pub fn frames_until(&mut self, t: MonoTime) -> Vec<MonoTime> {
        let mut out = Vec::new();
        while self.next <= t {
            out.push(self.next);
            self.next = self.next.saturating_add_ns(self.period_ns.max(1));
        }
        out
    }

    /// Capture at dispatch, then report transport acceptance after encoding.
    #[must_use]
    pub const fn inspect(asked: MonoTime, request: u64, capture: NtpMs) -> (MonoTime, InspectSent) {
        let at = asked.saturating_add_ns(INSPECT_NS);
        (at, InspectSent { request, capture, at })
    }
}
