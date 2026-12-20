//! W4's seam: what the session core needs from a WebRTC stack, so str0m
//! ([`crate::str0m_transport`]) can be swapped for a libwebrtc shim
//! (plan risk R1) without touching signalling or the protocol.
//!
//! A transport makes the offer, takes the answer, then runs on its own
//! thread. The caller talks to it through a [`Link`]: two bounded std
//! channels, [`Outbound`] in and [`Inbound`] out. Nothing in a [`Link`] is
//! async, so a blocking capture or audio thread can feed it directly.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::error::SkydiveError;
use crate::timing::{ObservationInbox, TextTiming, Timing, VideoTiming};

/// How many messages each direction of a [`Link`] holds.
pub const LINK_CAPACITY: usize = 256;

/// Encoder mark for a video access unit, carried unchanged to the wire observer.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoMark {
    pub seq: u64,
    pub epoch: u32,
    pub ntp_ms: u64,
    pub mono_ns: u64,
    pub inspect: bool,
    /// Geometry of the display epoch seen by the executor. Absent for stale or synthetic frames.
    pub display: Option<VideoDisplay>,
}

/// The captured desktop in physical pixels, with its effective Windows DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct VideoDisplay {
    pub epoch: u32,
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    pub dpi: u32,
}

/// What the session sends.
#[derive(Debug, Clone, PartialEq)]
pub enum Outbound {
    /// A data-channel text message (a JSON event).
    Text(String),
    /// A legacy JSON history page, counted with binary history for send-buffer credit.
    HistoryText(String),
    ObservedText(String, TextTiming),
    /// A data-channel binary message (a history frame).
    Binary(Vec<u8>),
    /// One H.264 access unit, Annex B, at `rtp_time` on the 90 kHz clock.
    Video {
        annex_b: Vec<u8>,
        rtp_time: u64,
        mark: Option<VideoMark>,
    },
    /// One H.264 access unit with local send timing.
    ObservedVideo {
        annex_b: Vec<u8>,
        rtp_time: u64,
        timing: VideoTiming,
        mark: Option<VideoMark>,
    },
    /// One Opus packet at `rtp_time` on the 48 kHz clock.
    Audio {
        opus: Vec<u8>,
        rtp_time: u64,
        /// The encoder's input, for a local recording only (`None` otherwise). Shared, so the
        /// transport thread hands the recording the same samples without copying them.
        pcm: Option<std::sync::Arc<[f32]>>,
    },
}

/// What the transport reports.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Inbound {
    /// ICE and DTLS are up.
    Connected {
        at: Instant,
    },
    /// The data channel is open; data-channel messages can flow.
    ChannelOpen {
        at: Instant,
    },
    Text(String),
    ReceivedText {
        text: String,
        at: Instant,
    },
    Binary(Vec<u8>),
    /// One Opus packet from the server.
    Audio {
        opus: Vec<u8>,
        rtp_time: u64,
    },
    /// Reliable local receipt from the H.264 writer. Unlike diagnostic samples it cannot be
    /// silently dropped when the observation queue fills.
    InspectWritten {
        request: u64,
        capture: u64,
        at: Instant,
    },
    /// The server asked for a keyframe (PLI or FIR).
    KeyframeRequest,
    /// The data channel's send buffer, for the core's `DcBuffered` (History's credit): `free` is
    /// the buffer's room net of the messages taken but not yet queued on the channel, `taken` the
    /// history messages taken so far (wrapping). Sent after each turn that took or
    /// wrote a history message, and whenever the buffered amount falls below the low-water mark;
    /// coalesced while the caller has not taken the last one.
    Buffered {
        free: u32,
        taken: u32,
    },
    /// The session is over; nothing follows.
    Closed(CloseReason),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum CloseReason {
    /// [`Link::close`], or the [`Link`] dropped.
    Local,
    /// The server closed DTLS or SCTP, or ICE went away.
    Remote,
    /// ICE and DTLS did not come up in time.
    ConnectTimeout,
    /// The reader stopped keeping up with reliable inbound events: `capacity` and `fill` count
    /// events ([`crate::str0m_transport::INBOUND_BACKLOG`]), or bytes when the byte cap
    /// ([`crate::str0m_transport::INBOUND_BACKLOG_BYTES`]) was the one passed.
    InboundBacklog { capacity: usize, fill: usize },
    /// Data-channel texts (everything but history) waiting for the channel passed their byte cap
    /// ([`crate::str0m_transport::OUTBOUND_TEXT_BYTES`]): the channel stopped draining while the
    /// peer still answered ICE. `capacity` and `fill` are bytes.
    OutboundBacklog { capacity: usize, fill: usize },
    /// The transport failed; the text says how.
    Failed(String),
}

/// When each phase of the connection came up (absolute: the caller turns
/// them into times since its own start).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct PhaseStamps {
    /// ICE connected (str0m `IceConnectionStateChange`).
    pub ice_connected: Option<Instant>,
    /// DTLS up (str0m `Event::Connected`).
    pub dtls_connected: Option<Instant>,
    /// SCTP up: the negotiated channel opened, whether or not DTLS was yet.
    pub sctp_up: Option<Instant>,
}

/// Counters a transport keeps, readable while it runs.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct LinkStats {
    /// UDP datagrams sent (STUN, DTLS, RTP, RTCP, SCTP).
    pub datagrams_sent: u64,
    /// Of `datagrams_sent`, ones the socket refused (a full send buffer): lost before the wire.
    pub datagrams_send_failed: u64,
    /// Every UDP datagram read from the socket and handed to the link thread, whatever it is (a
    /// stray one str0m drops included).
    pub datagrams_received: u64,
    /// RTP packets received from any SSRC, before str0m sorts them by the tracks it knows: audio
    /// on an SSRC the answer did not declare would show here and not in `audio_packets_received`.
    pub rtp_packets_received: u64,
    pub video_frames_sent: u64,
    pub video_frames_dropped: u64,
    pub audio_packets_sent: u64,
    pub audio_packets_received: u64,
    pub audio_packets_dropped: u64,
    pub messages_sent: u64,
    pub messages_received: u64,
    pub phases: PhaseStamps,
    /// For each datagram, from its arrival (the receive thread's read returning) to the link
    /// thread handing it to str0m.
    pub receive_latency: LatencyHistogram,
    /// The longest turn of the link thread's loop: from waking (a datagram, a message, str0m's
    /// timer) to waiting again, so the time it was busy, or held off the CPU while busy.
    pub longest_turn: Duration,
    /// The longest single UDP `send_to`.
    pub longest_send: Duration,
}

/// Width of one [`LatencyHistogram`] bucket.
pub const LATENCY_BUCKET: Duration = Duration::from_micros(32);
/// Buckets in a [`LatencyHistogram`]: 0 to 2 ms in steps of [`LATENCY_BUCKET`], and the last for
/// everything longer.
pub const LATENCY_BUCKETS: usize = 64;
/// A percentile's whole: `percentile(100)` is the largest.
const PERCENT: u64 = 100;
const P50: u64 = 50;
const P99: u64 = 99;

/// Durations counted in fixed buckets ([`LATENCY_BUCKET`] wide), so recording never allocates.
#[derive(Clone, PartialEq, Eq)]
pub struct LatencyHistogram {
    buckets: [u64; LATENCY_BUCKETS],
}

impl Default for LatencyHistogram {
    fn default() -> Self {
        LatencyHistogram { buckets: [0; LATENCY_BUCKETS] }
    }
}

impl LatencyHistogram {
    pub fn record(&mut self, d: Duration) {
        let bucket = usize::try_from(d.as_nanos() / LATENCY_BUCKET.as_nanos()).unwrap_or(usize::MAX).min(LATENCY_BUCKETS - 1);
        self.buckets[bucket] += 1;
    }

    /// How many durations were recorded.
    #[must_use]
    pub fn count(&self) -> u64 {
        self.buckets.iter().sum()
    }

    /// The upper bound of the bucket holding the `percent`th percentile (`None` when empty);
    /// [`Duration::MAX`] when it falls in the last, open bucket.
    #[must_use]
    pub fn percentile(&self, percent: u64) -> Option<Duration> {
        let count = self.count();
        if count == 0 {
            return None;
        }
        let rank = (count * percent.min(PERCENT)).div_ceil(PERCENT).max(1);
        let mut seen = 0;
        let bucket = self.buckets.iter().position(|n| {
            seen += n;
            seen >= rank
        })?;
        if bucket == LATENCY_BUCKETS - 1 {
            return Some(Duration::MAX);
        }
        Some(LATENCY_BUCKET * (u32::try_from(bucket).unwrap_or(u32::MAX) + 1))
    }
}

impl std::fmt::Debug for LatencyHistogram {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("LatencyHistogram")
            .field("count", &self.count())
            .field("p50", &self.percentile(P50))
            .field("p99", &self.percentile(P99))
            .finish()
    }
}

/// A WebRTC stack that can carry one Skydive session.
pub trait Transport: Send {
    /// The local SDP offer: audio (send and receive), video (send), the
    /// negotiated data channel, `a=setup:actpass`.
    fn offer(&mut self) -> Result<String, SkydiveError>;
    /// Applies the server's answer and starts the session thread.
    fn start(self: Box<Self>, answer_sdp: &str) -> Result<Link, SkydiveError>;
}

/// A running session.
pub struct Link {
    outbound: SyncSender<Outbound>,
    /// Dropped by [`Link::close`] before joining, so a driver blocked
    /// handing over events wakes up instead of hanging the close.
    inbound: Option<Receiver<Inbound>>,
    stop: Arc<AtomicBool>,
    stats: Arc<Mutex<LinkStats>>,
    thread: Option<JoinHandle<()>>,
    /// Wakes the transport's thread once `stop` is set, if it waits for something else.
    stop_waker: Option<Box<dyn Fn() + Send + Sync>>,
    timing: Option<ObservationInbox<Timing>>,
}

impl Link {
    /// Assembles a link: the transport's thread holds the other ends.
    #[must_use]
    pub fn new(
        outbound: SyncSender<Outbound>,
        inbound: Receiver<Inbound>,
        stop: Arc<AtomicBool>,
        stats: Arc<Mutex<LinkStats>>,
        thread: JoinHandle<()>,
    ) -> Link {
        Link { outbound, inbound: Some(inbound), stop, stats, thread: Some(thread), stop_waker: None, timing: None }
    }

    /// Has the close call `waker` after setting the stop flag, for a transport thread that does
    /// not look at the flag often.
    #[must_use]
    pub(crate) fn with_stop_waker(mut self, waker: Box<dyn Fn() + Send + Sync>) -> Link {
        self.stop_waker = Some(waker);
        self
    }

    #[must_use]
    pub(crate) fn with_timing(mut self, timing: ObservationInbox<Timing>) -> Self {
        self.timing = Some(timing);
        self
    }

    /// Takes the bounded, diagnostic-only stream independently of normal traffic.
    pub fn take_timing(&mut self) -> Option<ObservationInbox<Timing>> {
        self.timing.take()
    }

    /// Queues `message`, waiting while the queue is full. Data-channel
    /// messages must not be lost, so they use this.
    pub fn send(&self, message: Outbound) -> Result<(), SkydiveError> {
        self.outbound.send(message).map_err(|_| SkydiveError::Transport("the session has ended".into()))
    }

    /// Queues `message` unless the queue is full (then `Ok(false)`): for
    /// media, where a late frame is worth less than a dropped one.
    pub fn try_send(&self, message: Outbound) -> Result<bool, SkydiveError> {
        match self.outbound.try_send(message) {
            Ok(()) => Ok(true),
            Err(TrySendError::Full(_)) => Ok(false),
            Err(TrySendError::Disconnected(_)) => Err(SkydiveError::Transport("the session has ended".into())),
        }
    }

    /// A clone of the outbound queue, for a media thread.
    #[must_use]
    pub fn sender(&self) -> SyncSender<Outbound> {
        self.outbound.clone()
    }

    /// The next event, waiting up to `timeout`; `None` on timeout.
    #[must_use]
    pub fn recv_timeout(&self, timeout: Duration) -> Option<Inbound> {
        match self.recv_stamped_timeout(timeout)? {
            Inbound::ReceivedText { text, .. } => Some(Inbound::Text(text)),
            event => Some(event),
        }
    }

    #[must_use]
    pub fn recv_stamped_timeout(&self, timeout: Duration) -> Option<Inbound> {
        let Some(inbound) = &self.inbound else {
            return Some(Inbound::Closed(CloseReason::Local));
        };
        match inbound.recv_timeout(timeout) {
            Ok(event) => Some(event),
            Err(RecvTimeoutError::Timeout) => None,
            Err(RecvTimeoutError::Disconnected) => Some(Inbound::Closed(CloseReason::Local)),
        }
    }

    /// A shared view of the last counters published by the link thread. The thread counts on its
    /// own copy and publishes it without waiting (skipped while a reader holds the lock) after each
    /// turn that changed it, so a view is at most one turn old; the phases are published before
    /// the event that reports them, and the final counters before `Closed`.
    #[must_use]
    pub fn stats_handle(&self) -> Arc<Mutex<LinkStats>> {
        self.stats.clone()
    }

    #[must_use]
    pub fn stats(&self) -> LinkStats {
        self.stats.lock().map_or_else(|_| LinkStats::default(), |s| s.clone())
    }

    /// Ends the session (DTLS close to the peer), waits for the thread and
    /// returns the final counters. Events not yet taken are dropped.
    #[allow(clippy::must_use_candidate)] // closing for its effect alone is normal
    pub fn close(mut self) -> LinkStats {
        self.shut();
        self.stats()
    }

    fn shut(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(wake) = &self.stop_waker {
            wake();
        }
        // Unread events must not keep the driver (and so this join) waiting.
        self.inbound = None;
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

impl Drop for Link {
    fn drop(&mut self) {
        self.shut();
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::{LATENCY_BUCKET, LatencyHistogram};

    #[test]
    fn percentiles_are_bucket_bounds() {
        let mut h = LatencyHistogram::default();
        assert_eq!(h.percentile(50), None, "empty");
        for _ in 0..98 {
            h.record(Duration::from_micros(10));
        }
        h.record(Duration::from_micros(100));
        h.record(Duration::from_secs(1));
        assert_eq!(h.count(), 100);
        assert_eq!(h.percentile(50), Some(LATENCY_BUCKET));
        assert_eq!(h.percentile(99), Some(LATENCY_BUCKET * 4), "100 µs is in the fourth bucket");
        assert_eq!(h.percentile(100), Some(Duration::MAX), "a second is past the last bound");
        assert_eq!(format!("{h:?}"), "LatencyHistogram { count: 100, p50: Some(32µs), p99: Some(128µs) }");
    }
}
