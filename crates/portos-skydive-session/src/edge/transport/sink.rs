//! The loop's transport sink: the core's wire messages and history frames onto the link.
//!
//! `Wire` is copied onto the link's outbound queue as text. `WireHistory` names a frame in the
//! store's [`FramePool`]: the sink moves it out ([`FramePool::take`], no copy) onto the link and,
//! once frames are sent, frees their places ([`FramePool::release_before`]). A pool the store has
//! locked is [`PoolBusy`]: the frames wait in order and go at the next tick's [`EffectSink::flush`],
//! never a close. The frame path never waits and never allocates (`tests/alloc.rs`).
//!
//! The pool keeps every frame until it is sent here (it refuses a response that does not fit
//! instead of pushing frames out), so a frame is always held when its turn comes. One that is not
//! would be a bug: it is skipped and counted (`frames_missing`, 0 in every test), and the frames
//! after it still go, in order.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};

use portos_skydive_core::effects::{Effect, FrameRef};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::wire::types::{Out, ResultStatus};
use portos_skydive_transport::transport::{LINK_CAPACITY, Outbound};

use crate::edge::{EffectSink, FramePool, PoolBusy, Refused};

/// What the transport edge counted.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct TransportCounts {
    /// Data-channel texts handed to the link.
    pub texts_sent: u64,
    /// Of those, `computer.command.results` whose result `succeeded` (for a caller that waits on a
    /// command's result, as the live M2 test does).
    pub results_succeeded: u64,
    pub results_failed: u64,
    pub results_skipped: u64,
    pub results_interrupted: u64,
    /// History frames handed to the link.
    pub frames_sent: u64,
    /// History frames the pool did not hold when their turn came: never expected (the pool keeps
    /// every frame until it is sent), counted so a test or a report would show one.
    pub frames_missing: u64,
    /// Wire messages and history frames after `session.close`, not sent (I1; the core already
    /// drops them).
    pub after_close: u64,
    /// Reports the pump handed to the loop.
    pub forwarded: u64,
    /// Reports the pump kept from the loop (media, audio, keyframe requests, `Connected`).
    pub kept: u64,
    /// The transport ring was full: the pump reported the transport lost and stopped.
    pub ring_full: bool,
    /// `computer.input.nack`s sent: the person's own input interrupted the agent's command.
    pub interrupts: u64,
    /// What the server sent, by kind (counted by the pump; for status and the live tests).
    pub server: ServerCounts,
}

/// The server's data-channel messages the pump saw, by kind.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ServerCounts {
    /// `memory.update` (unchunked).
    pub memory_updates: u64,
    /// Of those, ones holding a task with `source: "spoken_summary"`: what the user said, as the
    /// server heard it. The server sends no other sign of speech (no audio back, no speech event).
    pub spoken_updates: u64,
    /// `computer.commands` batches.
    pub command_batches: u64,
    /// Of those, ones holding a `computer.stop`.
    pub stop_batches: u64,
    /// The `ready` commands and the `memory.update`s, by tool family ([`super::tools`]).
    pub tools: [u64; super::tools::TOOL_FAMILIES],
}

/// The counts, shared by the sink (loop thread) and the pump.
#[derive(Debug, Default)]
pub struct Counts {
    texts_sent: AtomicU64,
    results_succeeded: AtomicU64,
    results_failed: AtomicU64,
    results_skipped: AtomicU64,
    results_interrupted: AtomicU64,
    frames_sent: AtomicU64,
    frames_missing: AtomicU64,
    after_close: AtomicU64,
    pub(super) forwarded: AtomicU64,
    pub(super) kept: AtomicU64,
    pub(super) ring_full: AtomicBool,
    pub(super) memory_updates: AtomicU64,
    pub(super) spoken_updates: AtomicU64,
    pub(super) command_batches: AtomicU64,
    pub(super) stop_batches: AtomicU64,
    interrupts: AtomicU64,
    pub(super) tools: super::tools::ToolCounts,
}

pub(super) fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

impl Counts {
    fn note_result(&self, status: ResultStatus) {
        bump(match status {
            ResultStatus::Succeeded => &self.results_succeeded,
            ResultStatus::Failed => &self.results_failed,
            ResultStatus::Skipped => &self.results_skipped,
            ResultStatus::Interrupted => &self.results_interrupted,
        });
    }

    #[must_use]
    pub fn snapshot(&self) -> TransportCounts {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        TransportCounts {
            texts_sent: get(&self.texts_sent),
            results_succeeded: get(&self.results_succeeded),
            results_failed: get(&self.results_failed),
            results_skipped: get(&self.results_skipped),
            results_interrupted: get(&self.results_interrupted),
            frames_sent: get(&self.frames_sent),
            frames_missing: get(&self.frames_missing),
            after_close: get(&self.after_close),
            forwarded: get(&self.forwarded),
            kept: get(&self.kept),
            ring_full: self.ring_full.load(Ordering::Relaxed),
            interrupts: get(&self.interrupts),
            server: ServerCounts {
                memory_updates: get(&self.memory_updates),
                spoken_updates: get(&self.spoken_updates),
                command_batches: get(&self.command_batches),
                stop_batches: get(&self.stop_batches),
                tools: self.tools.snapshot(),
            },
        }
    }
}

/// The loop's sink for `Wire` and `WireHistory`: `try_send` on the link's outbound queue. A full or
/// closed link is [`Refused`], and the loop feeds `TransportLost` next tick (core spec 7).
pub struct TransportSink {
    link: SyncSender<Outbound>,
    counts: Arc<Counts>,
    pool: FramePool,
    /// The frames the core sent and the link has not taken yet: pool indices `next..end`.
    next: u32,
    end: u32,
    /// Frames before this pool index are freed in the pool.
    released: u32,
    /// `session.close` went out: nothing follows it (I1).
    closed: bool,
    observed: bool,
}

impl TransportSink {
    /// A sink onto `link`, its frames read from `pool` (the store's).
    #[must_use]
    pub const fn new(link: SyncSender<Outbound>, counts: Arc<Counts>, pool: FramePool) -> Self {
        Self { link, counts, pool, next: 0, end: 0, released: 0, closed: false, observed: false }
    }

    pub(crate) const fn with_timing(mut self) -> Self {
        self.observed = true;
        self
    }

    fn text(&self, event: portos_skydive_core::ids::EventId, out: Out, text: &str) -> Outbound {
        use portos_skydive_transport::timing::TextTiming;
        use std::time::Instant;

        let tag = match out {
            Out::InputText { source: portos_skydive_core::wire::types::TextSource::Typed, .. } if self.observed => {
                Some(TextTiming::Typed { key: crate::latency::event_key(event) })
            }
            Out::CommandResult(_) | Out::ReviewResult { .. } if self.observed => {
                Some(TextTiming::Result { key: crate::latency::event_key(event), enqueued: Instant::now() })
            }
            Out::MemoryUpdated(_) if self.observed => {
                Some(TextTiming::Ack { key: crate::latency::event_key(event), enqueued: Instant::now() })
            }
            _ => None,
        };
        tag.map_or_else(|| Outbound::Text(text.to_owned()), |tag| Outbound::ObservedText(text.to_owned(), tag))
    }

    /// Queues frame `f` behind the ones waiting. The core numbers its frames one after another, so
    /// the waiting ones are always a range.
    fn queue(&mut self, f: FrameRef) {
        if self.next >= self.end {
            self.next = f.index;
        }
        self.end = self.end.max(f.index.saturating_add(1));
    }

    fn send_link(&self, item: Outbound) -> Result<(), Refused> {
        self.link.try_send(item).map_err(|e| match e {
            TrySendError::Full(_) => Refused::Overflow(Overflow::full(OverflowSource::TransportOutput, LINK_CAPACITY)),
            TrySendError::Disconnected(_) => Refused::Unavailable,
        })
    }

    /// Sends the waiting frames, in order, until the pool is busy, then frees what was sent.
    fn frames(&mut self) -> Result<(), Refused> {
        while self.next < self.end {
            let frame = match self.pool.take(self.next) {
                Err(PoolBusy) => break, // next tick
                Ok(frame) => frame,
            };
            self.next = self.next.saturating_add(1);
            let Some(frame) = frame else {
                bump(&self.counts.frames_missing);
                continue;
            };
            let outbound = match frame {
                portos_skydive_core::wire::history::HistoryPacket::Binary(bytes) => Outbound::Binary(bytes),
                portos_skydive_core::wire::history::HistoryPacket::Json(text) => Outbound::HistoryText(text),
            };
            // Counted before it is handed over: once the link has it, the server may refuse the
            // history and close the call before this thread runs again, and the refusal watch
            // must then see the frame as sent.
            bump(&self.counts.frames_sent);
            if let Err(refused) = self.send_link(outbound) {
                self.counts.frames_sent.fetch_sub(1, Ordering::Relaxed);
                return Err(refused);
            }
        }
        // A busy pool frees them next tick.
        if self.released < self.next && self.pool.release_before(self.next).is_ok() {
            self.released = self.next;
        }
        Ok(())
    }

    /// Nothing goes after `session.close`: the waiting frames are dropped.
    fn close(&mut self) {
        self.closed = true;
        let waiting = u64::from(self.end.saturating_sub(self.next));
        self.counts.after_close.fetch_add(waiting, Ordering::Relaxed);
        self.next = self.end;
    }
}

impl EffectSink for TransportSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        if self.closed {
            bump(&self.counts.after_close);
            return Ok(());
        }
        match e {
            Emitted::Wire { out, text, event_id } => {
                // Frames the core sent earlier go first, unless the pool is busy.
                self.frames()?;
                self.send_link(self.text(event_id, out, text))?;
                bump(&self.counts.texts_sent);
                #[cfg(any(test, feature = "test-util"))]
                super::tap::note(super::tap::Dir::Out, text);
                match out {
                    Out::SessionClose => {
                        #[cfg(any(test, feature = "test-util"))]
                        crate::edge::shutdown_trace::record(crate::edge::shutdown_trace::Dispatch::SessionClose);
                        self.close();
                    }
                    Out::InputNack(_) => bump(&self.counts.interrupts),
                    Out::CommandResult(r) | Out::ReviewResult { result: r, .. } => self.counts.note_result(r.status),
                    _ => {}
                }
                Ok(())
            }
            Emitted::Effect { effect: Effect::WireHistory(f), .. } => {
                self.queue(f);
                self.frames()
            }
            // Only `Wire` and `WireHistory` come this way (`route::lane`).
            Emitted::Body { .. } | Emitted::Effect { .. } => Ok(()),
        }
    }

    fn flush(&mut self) -> Result<(), Refused> {
        if self.closed || (self.next >= self.end && self.released >= self.next) {
            return Ok(());
        }
        self.frames()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use portos_skydive_core::bounded::{ArenaRef, BumpArena};
    use portos_skydive_core::ids::{EventIds, IdStr};
    use portos_skydive_core::wire::types::{CommandResult, HeldKeys, TextSource};

    use super::*;

    fn wire(ids: &mut EventIds, out: Out) -> Emitted<'static> {
        Emitted::Wire { event_id: ids.next_id(), out, text: "{}" }
    }

    fn text() -> Out {
        Out::InputText { text: ArenaRef::new(0, 2), source: TextSource::Typed }
    }

    /// A pool holding `n` frames, frame `k` being `[k; 4]`.
    fn pool(n: u8) -> FramePool {
        let pool = FramePool::new();
        pool.push((0..n).map(|k| vec![k; 4]).collect()).unwrap();
        pool
    }

    fn frame(sink: &mut TransportSink, index: u32) -> Result<(), Refused> {
        let store = BumpArena::<16>::new();
        sink.send(Emitted::Effect { effect: Effect::WireHistory(FrameRef { index }), arena: store.read() })
    }

    #[test]
    fn a_full_or_closed_link_refuses_wire_messages() {
        let (tx, rx) = sync_channel(LINK_CAPACITY);
        let counts = Arc::new(Counts::default());
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), FramePool::new());
        let mut ids = EventIds::new(1);
        for _ in 0..LINK_CAPACITY {
            assert_eq!(sink.send(wire(&mut ids, text())), Ok(()));
        }
        assert_eq!(
            sink.send(wire(&mut ids, text())),
            Err(Refused::Overflow(Overflow::full(OverflowSource::TransportOutput, LINK_CAPACITY)))
        );
        assert_eq!(counts.snapshot().texts_sent, LINK_CAPACITY as u64);
        assert_eq!(rx.try_recv().ok(), Some(Outbound::Text("{}".into())));
        drop(rx);
        assert_eq!(sink.send(wire(&mut ids, text())), Err(Refused::Unavailable), "the link is gone");
        assert_eq!(counts.snapshot().texts_sent, LINK_CAPACITY as u64);
    }

    #[test]
    fn counts_each_result_status_handed_to_the_link() {
        let (tx, _rx) = sync_channel(4);
        let counts = Arc::new(Counts::default());
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), FramePool::new());
        let mut ids = EventIds::new(1);
        for status in [ResultStatus::Succeeded, ResultStatus::Failed, ResultStatus::Skipped, ResultStatus::Interrupted] {
            let result = CommandResult {
                held: HeldKeys::new(),
                command_id: IdStr::new("synthetic").unwrap(),
                status,
                code: None,
                timestamp: None,
                output: None,
            };
            assert_eq!(sink.send(wire(&mut ids, Out::CommandResult(result))), Ok(()));
        }
        let c = counts.snapshot();
        assert_eq!((c.results_succeeded, c.results_failed, c.results_skipped, c.results_interrupted), (1, 1, 1, 1));
    }

    #[test]
    fn nothing_follows_session_close() {
        let (tx, rx) = sync_channel(4);
        let counts = Arc::new(Counts::default());
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), pool(1));
        let mut ids = EventIds::new(1);
        assert_eq!(sink.send(wire(&mut ids, Out::SessionClose)), Ok(()));
        assert_eq!(sink.send(wire(&mut ids, text())), Ok(()), "taken and dropped, not refused");
        assert_eq!(frame(&mut sink, 0), Ok(()), "a frame too");
        assert_eq!(rx.try_iter().count(), 1);
        assert_eq!((counts.snapshot().texts_sent, counts.snapshot().after_close), (1, 2));
    }

    /// Frames go on the link in order as the pool's own buffers, and their places are freed.
    #[test]
    fn frames_are_sent_from_the_pool_and_released() {
        let (tx, rx) = sync_channel(8);
        let counts = Arc::new(Counts::default());
        let pool = pool(3);
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), pool.clone());
        for k in 0..3 {
            assert_eq!(frame(&mut sink, k), Ok(()));
        }
        let got: Vec<Outbound> = rx.try_iter().collect();
        assert_eq!(got, (0..3).map(|k| Outbound::Binary(vec![k; 4])).collect::<Vec<_>>());
        assert_eq!((counts.snapshot().frames_sent, pool.len(), pool.released()), (3, 0, 3));
    }

    /// A busy pool holds the frames back, in order, until a later tick's flush; a text sent
    /// meanwhile is not held back.
    #[test]
    fn a_busy_pool_holds_frames_for_the_next_tick() {
        let (tx, rx) = sync_channel(8);
        let counts = Arc::new(Counts::default());
        let pool = pool(2);
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), pool.clone());
        let hold = pool.hold();
        assert_eq!(frame(&mut sink, 0), Ok(()), "busy is not a refusal");
        assert_eq!(frame(&mut sink, 1), Ok(()));
        assert_eq!(sink.send(wire(&mut EventIds::new(1), text())), Ok(()));
        assert_eq!(sink.flush(), Ok(()));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Outbound::Text("{}".into())]);
        drop(hold);
        assert_eq!(sink.flush(), Ok(()));
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [Outbound::Binary(vec![0; 4]), Outbound::Binary(vec![1; 4])]);
        assert_eq!((counts.snapshot().frames_sent, pool.released(), pool.busy()), (2, 2, 4));
    }

    /// A frame the pool does not hold (never expected) is skipped and counted; the ones after it
    /// still go.
    #[test]
    fn a_frame_the_pool_no_longer_holds_is_skipped() {
        let (tx, rx) = sync_channel(8);
        let counts = Arc::new(Counts::default());
        let pool = pool(3);
        assert_eq!(pool.release_before(1), Ok(1)); // freed before it was sent: a bug elsewhere
        let mut sink = TransportSink::new(tx, Arc::clone(&counts), pool);
        for k in 0..3 {
            assert_eq!(frame(&mut sink, k), Ok(()));
        }
        assert_eq!(rx.try_iter().count(), 2);
        let c = counts.snapshot();
        assert_eq!((c.frames_sent, c.frames_missing), (2, 1));
    }

    #[test]
    fn a_full_link_refuses_a_frame() {
        let (tx, _rx) = sync_channel(LINK_CAPACITY);
        for _ in 0..LINK_CAPACITY {
            tx.try_send(Outbound::Text("queued".into())).unwrap();
        }
        let mut sink = TransportSink::new(tx, Arc::new(Counts::default()), pool(2));
        let overflow = Overflow::full(OverflowSource::TransportOutput, LINK_CAPACITY);
        assert_eq!(frame(&mut sink, 0), Err(Refused::Overflow(overflow)));
    }
}
