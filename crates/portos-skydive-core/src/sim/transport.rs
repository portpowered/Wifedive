//! A fake transport send buffer for the sim (feature `sim`): what the real transport tells History
//! about its data channel (spec 5.8, 7).
//!
//! The buffer drains at a fixed rate. The transport takes every `WireHistory` frame of a tick as that
//! tick ends and queues its bytes. It then reports `DcBuffered { free, taken }` when the queue falls
//! below the low-water mark, or, when it is already below, when the queue has drained: `free` is the
//! room left then, and `taken` the frames it had taken when it worked the report out, so the frames
//! History sends after that are not in `free` and History counts them itself.

use crate::input::InputKind;
use crate::time::MonoTime;

#[derive(Debug, Clone)]
pub struct FakeTransport {
    cap: u64,
    low_water: u64,
    bytes_per_ms: u64,
    /// Bytes queued at `at`.
    queued: u64,
    at: MonoTime,
    taken: u32,
    /// Reports scheduled so far.
    pub reports: u32,
}

impl FakeTransport {
    /// A send buffer of `cap` bytes that reports below `low_water` and drains `bytes_per_ms`.
    #[must_use]
    pub fn new(cap: u64, low_water: u64, bytes_per_ms: u64) -> Self {
        Self { cap, low_water, bytes_per_ms: bytes_per_ms.max(1), queued: 0, at: MonoTime::from_ms(0), taken: 0, reports: 0 }
    }

    /// Frames the transport has taken from the loop.
    #[must_use]
    pub const fn taken(&self) -> u32 {
        self.taken
    }

    fn drain_to(&mut self, t: MonoTime) {
        let ms = t.saturating_since(self.at) / crate::time::NS_PER_MS;
        self.queued = self.queued.saturating_sub(ms.saturating_mul(self.bytes_per_ms));
        self.at = self.at.max(t);
    }

    /// Takes the frames (`bytes` long) a tick at `t` sent; returns the report it owes, if any.
    pub(super) fn take(&mut self, t: MonoTime, bytes: &[u64]) -> Option<(MonoTime, InputKind)> {
        if bytes.is_empty() {
            return None;
        }
        self.drain_to(t);
        for b in bytes {
            self.queued = self.queued.saturating_add(*b);
            self.taken = self.taken.wrapping_add(1);
        }
        // Down to the low-water mark if above it, else empty.
        let target = if self.queued > self.low_water { self.low_water } else { 0 };
        let wait_ms = self.queued.saturating_sub(target).div_ceil(self.bytes_per_ms);
        let at = t.saturating_add_ns(wait_ms.saturating_mul(crate::time::NS_PER_MS));
        let free = u32::try_from(self.cap.saturating_sub(target)).unwrap_or(u32::MAX);
        self.reports = self.reports.saturating_add(1);
        Some((at, InputKind::DcBuffered { free, taken: self.taken }))
    }
}
