//! Bounded local observations from str0m. No wire payloads enter this channel.

use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TryIter, sync_channel};
use std::time::Instant;

/// Bytes in the formatted event UUID used to correlate ICE/SCTP writes locally.
pub const RESULT_KEY_BYTES: usize = 36;

/// Metadata on an outbound data-channel message. Keys are opaque and used locally for correlation.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TextTiming {
    Typed { key: [u8; RESULT_KEY_BYTES] },
    Result { key: [u8; RESULT_KEY_BYTES], enqueued: Instant },
    Ack { key: [u8; RESULT_KEY_BYTES], enqueued: Instant },
}

impl std::fmt::Debug for TextTiming {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Typed { .. } => "Typed",
            Self::Result { .. } => "Result",
            Self::Ack { .. } => "Ack",
        })
    }
}

/// Video pipeline marks in session-clock nanoseconds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoTiming {
    /// The picture's composition time: the vsync a refresh before the compositor's present target,
    /// never after the picture was taken from capture (`arrived`).
    pub captured: u64,
    /// The frame's `capture_mark.mono_ns`: its composition time, or when it was taken if that was
    /// earlier (for a resent picture, when it was resent). It precedes the frame's encoding.
    pub marked: u64,
    /// When the pipeline took the picture from capture (`TryGetNextFrame`); for a resent picture,
    /// when it first did. Between `captured` (the composition) and `submitted`.
    pub arrived: u64,
    /// The encode started: the picture was scaled and handed to the encoder.
    pub submitted: u64,
    /// When Media Foundation accepted the sample, where reported.
    pub accepted: Option<u64>,
    pub encoded: u64,
    pub inspect_selected: Option<u64>,
    /// Session-local request serial. Set only for the still chosen for that request.
    pub inspect_for: Option<u64>,
    /// Cropped width and height read from the still's SPS.
    pub inspect_size: Option<[u32; 2]>,
    pub fresh: bool,
    /// The frame's `capture_mark.seq`, as recorded.
    pub seq: u64,
    /// Why the frame pacer sent a context frame (`change`, `after_action`, `steady` or `keyframe`);
    /// `None` for an inspect.
    pub reason: Option<&'static str>,
    /// A steady slot moved onto a predicted composite.
    pub postponed: bool,
}

#[derive(Clone, Copy)]
pub enum Timing {
    TextWritten {
        tag: TextTiming,
        at: Instant,
    },
    VideoWritten {
        tag: VideoTiming,
        at: Instant,
    },
    ServerReceipt(Instant),
    IceRtt(u64),
    /// The receiver's RTCP reports for the video stream, as str0m totals them (about once a second).
    VideoEgress {
        nacks: u64,
        plis: u64,
        firs: u64,
        packets_lost: Option<u64>,
        loss: Option<f32>,
    },
    /// The selected pair's remote candidate, when it is first known or changes.
    RemoteCandidate(std::net::SocketAddr),
    AudioSendJitter(u64),
    AudioReceiveJitter(u64),
}

/// A diagnostic stream independent of traffic and scheduling. Full queues drop their new sample.
#[must_use]
pub fn observations<T>(capacity: usize) -> (ObservationSender<T>, ObservationInbox<T>) {
    let (tx, rx) = sync_channel(capacity);
    let dropped = Arc::new(AtomicU64::new(0));
    (ObservationSender { tx, dropped: dropped.clone() }, ObservationInbox { rx, dropped })
}

pub struct ObservationSender<T> {
    tx: SyncSender<T>,
    dropped: Arc<AtomicU64>,
}

impl<T> Clone for ObservationSender<T> {
    fn clone(&self) -> Self {
        Self { tx: self.tx.clone(), dropped: self.dropped.clone() }
    }
}

impl<T> ObservationSender<T> {
    pub fn observe(&self, event: T) {
        if self.tx.try_send(event).is_err() {
            self.dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

pub struct ObservationInbox<T> {
    rx: Receiver<T>,
    dropped: Arc<AtomicU64>,
}

impl<T> ObservationInbox<T> {
    #[must_use]
    pub fn try_iter(&self) -> TryIter<'_, T> {
        self.rx.try_iter()
    }

    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }
}

#[cfg(test)]
mod tests {
    use super::observations;

    #[test]
    fn observation_queue_drops_and_counts_without_delaying_the_producer() {
        let (tx, rx) = observations(1);
        tx.observe(1);
        tx.observe(2);
        assert_eq!(rx.dropped(), 1);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [1]);
        tx.observe(3);
        assert_eq!(rx.try_iter().collect::<Vec<_>>(), [3]);
        assert_eq!(rx.dropped(), 1);
    }
}
