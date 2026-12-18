//! History (C12): the store builds `gzip-binary-v1` frames or a legacy JSON page.
//! History sends the replies in (page, chunk) order as the data channel's send buffer allows.
//!
//! A request becomes a `Snapshot` in `update`, so it follows every `StorePut` Memory emitted in the
//! same tick (History runs after Memory), and the store selects the requested revision after those
//! writes. The store frames the page into its pool and answers `HistoryFrames` or `HistoryJson`; History sends them
//! as `WireHistory` while the credit lasts. An absent stream requests a legacy JSON page,
//! an unknown stream is ignored, and an out-of-range page closes with `protocol_error`.
//! Attachments are not kept yet: a request is answered
//! `memory.attachment.unavailable`.
//!
//! Frame numbers (`FrameRef.index`) count the session's frames from 0, so each `HistoryFrames` range
//! starts where the last one ended, and `next` is how many frames History has sent.
//! Credit is the room in the send buffer: 256 KiB before any report, then each `DcBuffered { free,
//! taken }` sets it to `free` less the cost of each frame sent but not yet `taken` by the
//! transport, including the base64 and envelope of each legacy event. The transport reports whenever its buffer falls
//! below the low-water mark and at least once after each drain while frames are pending, so a stall
//! for credit always ends; the time stalled is counted for the problem report.

mod costs;

use crate::check::Violation;
use crate::effects::{Effect, FrameRef, HISTORY_EFFECTS_MAX, Outbox};
use crate::ids::{IdStr, Revision};
use crate::input::FrameRange;
use crate::input::bus::{CloseLane, CloseReason};
use crate::input::views::{Phase, Views};
use crate::time::{MonoTime, NS_PER_MS, Now, TICK_NS};
use crate::wire::types::{AttachmentChunk, AttachmentRef, HistoryRequest, HistoryStream, Out};
use costs::Costs;

/// Credit before the transport has reported its send buffer.
pub const DEFAULT_CREDIT: u32 = 262_144;
/// What one frame may take of the send buffer: a full 32 KiB chunk and its 24-byte header
/// (`wire::history`; `tests/history.rs` checks they agree).
pub const FRAME_COST: u32 = 24 + 32_768;
/// Most frames sent in one tick, leaving the outbox room for everyone else.
pub const FRAMES_PER_TICK: u32 = 32;

/// What History owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HistoryInput {
    Request(HistoryRequest),
    AttachmentRequest {
        transfer: AttachmentRef,
        update_id: Option<IdStr>,
    },
    AttachmentChunk(AttachmentChunk),
    AttachmentUnavailable(AttachmentRef),
    Frames(FrameRange),
    Json {
        index: u32,
        bytes: u32,
    },
    Refused,
    /// The transport's send-buffer report (`InputKind::DcBuffered`).
    Buffered {
        free: u32,
        taken: u32,
    },
}

/// The senders History may use.
pub struct HistoryPorts<'a> {
    pub close: &'a mut CloseLane,
    pub outbox: &'a mut Outbox,
}

/// History receives nothing from other systems.
#[derive(Debug, Default)]
pub struct HistoryInbox;

/// Counted for the problem report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct HistoryCounts {
    /// Requests for an unsupported explicit stream, not answered.
    pub legacy: u16,
    /// Attachment chunks and unavailable notices from the server, dropped.
    pub attachments_in: u16,
    /// Milliseconds with frames to send and no credit for them.
    pub stalled_ms: u32,
}

/// Why History is between frames.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Pace {
    /// Nothing to send, or sending.
    Idle,
    /// The per-tick cap stopped frames the credit allows: wake on the next tick (`since`).
    More,
    /// Frames to send and no credit for them, since `since`.
    Stalled,
}

pub struct History {
    /// The request waiting for its `Snapshot`, when `waiting`.
    origin: Revision,
    page: u64,
    /// Frames the store built, `next` of them sent. Later ranges extend it.
    costs: Box<Costs>,
    next: u32,
    credit: u32,
    pace: Pace,
    since: MonoTime,
    counts: HistoryCounts,
    waiting: bool,
    legacy: bool,
    /// A `HistoryFrames` range did not follow the last one.
    broken: bool,
}

// Spec 5.8: the cursor and a pointer to the fixed byte-charge window.
const _: () = assert!(core::mem::size_of::<History>() <= 64);
// The outbox reserve covers a tick's snapshot and frames.
const _: () = assert!(FRAMES_PER_TICK as usize + 1 == HISTORY_EFFECTS_MAX);

impl History {
    #[must_use]
    pub fn new() -> Self {
        Self {
            origin: Revision(0),
            page: 0,
            costs: Box::default(),
            next: 0,
            credit: DEFAULT_CREDIT,
            pace: Pace::Idle,
            since: MonoTime::from_ms(0),
            counts: HistoryCounts { legacy: 0, attachments_in: 0, stalled_ms: 0 },
            waiting: false,
            legacy: false,
            broken: false,
        }
    }

    pub fn on_input(&mut self, _now: Now, input: HistoryInput, ports: &mut HistoryPorts<'_>) {
        match input {
            HistoryInput::Request(r) if r.stream != HistoryStream::Other => {
                // A second request in one tick: the first's snapshot goes now, in arrival order.
                if self.waiting {
                    self.snapshot(ports);
                }
                (self.origin, self.page, self.legacy, self.waiting) = (r.origin, r.page, r.stream == HistoryStream::Legacy, true);
            }
            HistoryInput::Request(_) => self.counts.legacy = self.counts.legacy.saturating_add(1),
            HistoryInput::AttachmentRequest { transfer, .. } => {
                let _ = ports.outbox.push(Effect::Wire(Out::AttachmentUnavailable(transfer)));
            }
            HistoryInput::AttachmentChunk(_) | HistoryInput::AttachmentUnavailable(_) => {
                self.counts.attachments_in = self.counts.attachments_in.saturating_add(1);
            }
            HistoryInput::Frames(f) => self.on_frames(f, FRAME_COST, ports),
            HistoryInput::Json { index, bytes } => self.on_frames(FrameRange { first: index, count: 1 }, bytes, ports),
            HistoryInput::Refused => ports.close.push(CloseReason::ProtocolError),
            HistoryInput::Buffered { free, taken } => {
                self.credit = free.saturating_sub(self.costs.in_flight(self.next, taken));
            }
        }
    }

    /// Frames sent this session.
    #[must_use]
    pub const fn sent(&self) -> u32 {
        self.next
    }

    fn on_frames(&mut self, f: FrameRange, cost: u32, ports: &mut HistoryPorts<'_>) {
        if f.first != self.costs.end || !self.costs.append(f.count, cost) {
            self.broken = true;
            ports.close.push(CloseReason::ProtocolError);
        }
    }

    /// The waiting snapshot, then frames while the credit lasts; on `Closing`, nothing more.
    pub fn update(&mut self, now: Now, views: &Views<'_>, _inbox: HistoryInbox, ports: &mut HistoryPorts<'_>) {
        if self.pace == Pace::More {
            self.pace = Pace::Idle;
        }
        if matches!(views.phase.phase, Phase::Closing | Phase::Closed) {
            self.waiting = false;
            self.next = self.costs.end;
            self.end_stall(now);
            return;
        }
        if self.waiting {
            self.waiting = false;
            self.snapshot(ports);
        }
        let mut sent = 0;
        let mut capped = false;
        while self.next < self.costs.end && self.credit >= self.costs.at(self.next) {
            if sent == FRAMES_PER_TICK {
                capped = true;
                break;
            }
            let frame = FrameRef { index: self.sent() };
            if ports.outbox.push(Effect::WireHistory(frame)).is_err() {
                return;
            }
            self.credit = self.credit.saturating_sub(self.costs.at(self.next));
            self.next = self.next.saturating_add(1);
            sent = sent.saturating_add(1);
        }
        if self.next < self.costs.end && self.credit < self.costs.at(self.next) {
            if self.pace != Pace::Stalled {
                (self.pace, self.since) = (Pace::Stalled, now.mono);
            }
        } else {
            self.end_stall(now);
            if capped {
                (self.pace, self.since) = (Pace::More, now.mono.saturating_add_ns(TICK_NS));
            }
        }
    }

    fn end_stall(&mut self, now: Now) {
        if self.pace == Pace::Stalled {
            let ms = now.mono.saturating_since(self.since) / NS_PER_MS;
            self.counts.stalled_ms = self.counts.stalled_ms.saturating_add(u32::try_from(ms).unwrap_or(u32::MAX));
        }
        self.pace = Pace::Idle;
    }

    fn snapshot(&self, ports: &mut HistoryPorts<'_>) {
        let _ = ports.outbox.push(Effect::Snapshot { origin_revision: self.origin, page: self.page, legacy: self.legacy });
    }

    /// The next tick, when the per-tick cap stopped frames the credit would allow.
    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        if matches!(self.pace, Pace::More) { Some(self.since) } else { None }
    }

    /// # Errors
    /// More frames sent than the store built, or a frame range out of order.
    pub const fn check(&self) -> Result<(), Violation> {
        if self.next > self.costs.end {
            return Err(Violation::new("history", "frames-sent-were-built"));
        }
        if self.broken {
            return Err(Violation::new("history", "frame-ranges-follow-on"));
        }
        Ok(())
    }

    #[must_use]
    pub const fn counts(&self) -> HistoryCounts {
        self.counts
    }

    /// Frames built and not sent yet.
    #[must_use]
    pub const fn unsent(&self) -> u32 {
        self.costs.end.saturating_sub(self.next)
    }
}

impl Default for History {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects, clippy::assert_is_empty)]
mod tests {
    use super::*;
    use crate::fresh::InputContext;
    use crate::ids::Epoch;
    use crate::input::MarkRing;
    use crate::input::views::{CommandsView, ContextView, GuardView, PhaseView};

    fn now(ms: u64) -> Now {
        Now { mono: MonoTime::from_ms(ms), ntp: crate::time::NtpMs(ms) }
    }
    fn request(page: u64, stream: HistoryStream) -> HistoryInput {
        HistoryInput::Request(HistoryRequest { origin: Revision(11_144), page, stream })
    }
    fn snap(page: u64) -> Effect {
        Effect::Snapshot { origin_revision: Revision(11_144), page, legacy: false }
    }
    fn frames(first: u32, count: u32) -> HistoryInput {
        HistoryInput::Frames(FrameRange { first, count })
    }
    fn buffered(free: u32, taken: u32) -> HistoryInput {
        HistoryInput::Buffered { free, taken }
    }

    struct Rig {
        h: History,
        out: Outbox,
        lane: CloseLane,
        marks: MarkRing<64>,
        phase: Phase,
        /// The next update's time, in ms; each update moves it on by a tick.
        t: u64,
    }

    impl Rig {
        fn new() -> Self {
            Self { h: History::new(), out: Outbox::new(), lane: CloseLane::new(), marks: MarkRing::new(), phase: Phase::Open, t: 1 }
        }
        fn input(&mut self, i: HistoryInput) {
            self.h.on_input(now(self.t), i, &mut HistoryPorts { close: &mut self.lane, outbox: &mut self.out });
        }
        fn update(&mut self) -> Vec<Effect> {
            let views = Views {
                context: ContextView { ctx: InputContext::new(), newest: None, epoch: Epoch(1), marks: &self.marks },
                commands: CommandsView::default(),
                guard: GuardView::default(),
                phase: PhaseView { phase: self.phase },
            };
            self.h.update(now(self.t), &views, HistoryInbox, &mut HistoryPorts { close: &mut self.lane, outbox: &mut self.out });
            assert_eq!(self.h.check(), Ok(()));
            self.t += 5;
            self.effects()
        }
        fn effects(&mut self) -> Vec<Effect> {
            let mut v = Vec::new();
            while let Some(e) = self.out.pop() {
                v.push(e);
            }
            v
        }
    }

    fn sent(effects: &[Effect]) -> Vec<u32> {
        effects.iter().filter_map(|e| if let Effect::WireHistory(f) = e { Some(f.index) } else { None }).collect()
    }

    #[test]
    fn a_request_becomes_a_snapshot_in_update_and_two_in_a_tick_keep_their_order() {
        let mut r = Rig::new();
        r.input(request(0, HistoryStream::GzipBinaryV1));
        assert!(r.effects().is_empty(), "the snapshot waits for update, behind Memory's puts");
        assert_eq!(r.update(), [snap(0)]);
        r.input(request(0, HistoryStream::GzipBinaryV1));
        r.input(request(2, HistoryStream::GzipBinaryV1));
        assert_eq!(r.update(), [snap(0), snap(2)]);
    }

    #[test]
    fn an_unknown_stream_request_is_counted_not_downgraded() {
        let mut r = Rig::new();
        r.input(request(0, HistoryStream::Other));
        assert!(r.update().is_empty());
        assert_eq!(r.h.counts().legacy, 1);
    }

    #[test]
    fn frames_go_in_order_while_the_default_credit_lasts_then_as_reports_allow() {
        let mut r = Rig::new();
        r.input(frames(0, 12));
        assert_eq!(sent(&r.update()), (0..7).collect::<Vec<_>>(), "256 KiB is 7 full frames");
        assert!(r.update().is_empty());
        assert_eq!(r.h.deadline(), None, "waits for the transport's report");
        // The transport took all 7 and has room for one more.
        r.input(buffered(FRAME_COST + 100, 7));
        assert_eq!(sent(&r.update()), [7]);
        r.input(buffered(FRAME_COST - 1, 8));
        assert!(r.update().is_empty());
        r.input(frames(12, 3));
        r.input(buffered(u32::MAX, 8));
        assert_eq!(sent(&r.update()), (8..15).collect::<Vec<_>>(), "the next range extends the first");
        assert_eq!(r.h.unsent(), 0);
    }

    #[test]
    fn frames_the_transport_has_not_taken_yet_are_not_counted_twice() {
        let mut r = Rig::new();
        r.input(frames(0, 20));
        assert_eq!(sent(&r.update()).len(), 7);
        // Measured when the transport had taken only 3 of the 7: 4 are still on their way to it.
        r.input(buffered(6 * FRAME_COST, 3));
        assert_eq!(sent(&r.update()), [7, 8], "room for 6, less the 4 in flight");
        // A report that has seen everything sent.
        r.input(buffered(3 * FRAME_COST, 9));
        assert_eq!(sent(&r.update()), [9, 10, 11]);
        // A report claiming more taken than sent is read as nothing in flight.
        r.input(buffered(FRAME_COST, 99));
        assert_eq!(sent(&r.update()), [12]);
    }

    #[test]
    fn legacy_events_charge_the_encoded_bytes_even_before_the_transport_takes_them() {
        let mut r = Rig::new();
        r.input(HistoryInput::Json { index: 0, bytes: 43_880 });
        r.input(HistoryInput::Json { index: 1, bytes: 280 });
        r.input(frames(2, 1));
        r.input(buffered(43_879, 0));
        assert!(r.update().is_empty());
        r.input(buffered(43_880, 0));
        assert_eq!(sent(&r.update()), [0]);
        r.input(buffered(44_159, 0));
        assert!(r.update().is_empty());
        r.input(buffered(44_160, 0));
        assert_eq!(sent(&r.update()), [1]);
        r.input(buffered(FRAME_COST + 279, 1));
        assert!(r.update().is_empty());
        r.input(buffered(FRAME_COST, 2));
        assert_eq!(sent(&r.update()), [2]);
    }

    #[test]
    fn the_time_stalled_without_credit_is_counted() {
        let mut r = Rig::new();
        r.input(frames(0, 9));
        r.update(); // t = 1: 7 frames, then out of credit with 2 to go
        for _ in 0..20 {
            assert!(r.update().is_empty());
        }
        assert_eq!(r.h.counts().stalled_ms, 0, "counted when the stall ends");
        r.input(buffered(u32::MAX, 7));
        assert_eq!(sent(&r.update()), [7, 8]); // t = 106
        assert_eq!(r.h.counts().stalled_ms, 105);
        r.update();
        assert_eq!(r.h.counts().stalled_ms, 105, "nothing to send is not a stall");
    }

    #[test]
    fn a_tick_sends_at_most_its_cap_and_wakes_for_the_rest() {
        let mut r = Rig::new();
        r.input(buffered(u32::MAX, 0));
        r.input(frames(0, FRAMES_PER_TICK + 5));
        assert_eq!(sent(&r.update()).len(), FRAMES_PER_TICK as usize);
        assert_eq!(r.h.deadline(), Some(MonoTime::from_ms(6)), "the next tick");
        assert_eq!(sent(&r.update()).len(), 5);
        assert_eq!(r.h.deadline(), None);
    }

    #[test]
    fn a_range_out_of_order_closes_and_is_a_violation() {
        let mut r = Rig::new();
        r.input(frames(0, 9));
        r.input(frames(20, 1));
        assert_eq!(r.lane.take(), Some(CloseReason::ProtocolError));
        assert_eq!(r.h.check(), Err(Violation::new("history", "frame-ranges-follow-on")));
    }

    #[test]
    fn closing_stops_the_frames_and_the_snapshot() {
        let mut r = Rig::new();
        r.input(frames(0, 9));
        r.input(request(0, HistoryStream::GzipBinaryV1));
        r.phase = Phase::Closing;
        assert!(r.update().is_empty());
        assert_eq!(r.h.unsent(), 0);
    }

    #[test]
    fn an_attachment_request_is_answered_unavailable_and_inbound_attachments_dropped() {
        let mut r = Rig::new();
        let t = AttachmentRef { transfer_id: IdStr::new("t1").unwrap(), attachment_id: IdStr::new("a1").unwrap() };
        r.input(HistoryInput::AttachmentRequest { transfer: t, update_id: None });
        assert_eq!(r.effects(), [Effect::Wire(Out::AttachmentUnavailable(t))]);
        r.input(HistoryInput::AttachmentUnavailable(t));
        assert_eq!(r.h.counts().attachments_in, 1);
        assert!(r.effects().is_empty());
    }
}
