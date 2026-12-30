//! The network thread both peers share: str0m and the packet path, until the session ends.

use std::fmt;
use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use str0m::channel::ChannelId;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Frequency, KeyframeRequestKind, MediaKind as StrKind, MediaTime, Mid, Pt, Writer};
use str0m::net::{Protocol, Receive};
use str0m::{Event, IceConnectionState, Input, Output, Rtc};

use crate::codec::AudioIn;
use crate::path::PacketPath;
use crate::{MediaKind, MediaPacket, RtcStats};

/// How long the other side has to complete ICE and DTLS.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// The longest the network thread waits on the path before it looks at outgoing media and the
/// stop flag again: the most outgoing media waits.
const POLL_INTERVAL: Duration = Duration::from_millis(5);
/// How long the viewer goes without a decoded picture before it asks for a keyframe, and how often.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);
/// How long a session that is closed goes on for the other side to get the last texts. Without an answer, a text is sent
/// again after a second.
const DELIVERY_LIMIT: Duration = Duration::from_millis(1500);
/// The biggest datagram read.
const DATAGRAM: usize = 2048;
/// Outgoing media queued for the network thread (both kinds).
pub(crate) const OUTGOING_QUEUE: usize = 256;
/// Access units queued for the viewer's decoder.
pub(crate) const DECODE_QUEUE: usize = 64;
/// Decoded audio chunks queued for the consumer (a second).
pub(crate) const AUDIO_QUEUE: usize = 50;

/// Texts queued for the data channel.
pub(crate) const TEXTS_OUT: usize = 64;
/// Received texts queued for the consumer. One that leaves more waiting has stopped reading.
pub(crate) const TEXTS_IN: usize = 1024;

/// A callback that sees received media.
pub(crate) type PacketHook = Arc<Mutex<Option<Box<dyn FnMut(MediaPacket) + Send>>>>;

/// Media for the network thread to send.
pub(crate) enum Outgoing {
    Video { data: Vec<u8>, at: Instant, rtp_time: u64 },
    Audio { data: Vec<u8>, at: Instant, rtp_time: u64 },
}

/// One received access unit for the viewer's decoder.
pub(crate) struct VideoUnit {
    pub(crate) data: Arc<[u8]>,
    pub(crate) received: Instant,
    pub(crate) rtp_time: u32,
    /// Units were lost before this one: the decoder waits for an IDR.
    pub(crate) resync: bool,
}

/// What a session's threads share.
pub(crate) struct Shared {
    pub(crate) started: Instant,
    pub(crate) stop: AtomicBool,
    pub(crate) connected: AtomicBool,
    /// The data channel can be written to.
    pub(crate) channel_open: AtomicBool,
    /// The network thread has ended.
    pub(crate) ended: AtomicBool,
    /// The viewer wants the other side to send a keyframe (PLI).
    pub(crate) pli_wanted: AtomicBool,
    /// The other side asked the streamer for a keyframe.
    pub(crate) keyframe_requested: AtomicBool,
    /// When the viewer last decoded a picture, in milliseconds after `started`; 0: never.
    pub(crate) last_picture_ms: AtomicU64,
    video_frames: AtomicU64,
    audio_packets: AtomicU64,
    pub(crate) outgoing_audio: AtomicU64,
    bytes_in: AtomicU64,
    bytes_out: AtomicU64,
    /// The newest round trip in microseconds; `u64::MAX`: none yet.
    rtt_us: AtomicU64,
    /// Threads of this session still running.
    pub(crate) live: Arc<AtomicUsize>,
}

impl Shared {
    pub(crate) fn new() -> Arc<Shared> {
        Arc::new(Shared {
            started: Instant::now(),
            stop: AtomicBool::new(false),
            connected: AtomicBool::new(false),
            channel_open: AtomicBool::new(false),
            ended: AtomicBool::new(false),
            pli_wanted: AtomicBool::new(false),
            keyframe_requested: AtomicBool::new(false),
            last_picture_ms: AtomicU64::new(0),
            video_frames: AtomicU64::new(0),
            audio_packets: AtomicU64::new(0),
            outgoing_audio: AtomicU64::new(0),
            bytes_in: AtomicU64::new(0),
            bytes_out: AtomicU64::new(0),
            rtt_us: AtomicU64::new(u64::MAX),
            live: Arc::new(AtomicUsize::new(0)),
        })
    }

    pub(crate) fn connected(&self) -> bool {
        self.connected.load(Ordering::Relaxed)
    }

    pub(crate) fn stats(&self) -> RtcStats {
        let rtt = self.rtt_us.load(Ordering::Relaxed);
        #[allow(clippy::cast_precision_loss)]
        let rtt_ms = (rtt != u64::MAX).then(|| rtt as f64 / 1000.0);
        RtcStats {
            rtt_ms,
            video_frames: self.video_frames.load(Ordering::Relaxed),
            audio_packets: self.audio_packets.load(Ordering::Relaxed),
            bytes_in: self.bytes_in.load(Ordering::Relaxed),
            bytes_out: self.bytes_out.load(Ordering::Relaxed),
        }
    }

    pub(crate) fn picture_decoded(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX).max(1);
        self.last_picture_ms.store(ms, Ordering::Relaxed);
    }

    fn last_picture(&self) -> Option<Instant> {
        match self.last_picture_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(self.started + Duration::from_millis(ms)),
        }
    }

    fn set_rtt(&self, rtt: Duration) {
        let us = u64::try_from(rtt.as_micros()).unwrap_or(u64::MAX - 1);
        self.rtt_us.store(us, Ordering::Relaxed);
    }
}

/// Counts a session's running threads down when one ends, however it ends.
struct LiveGuard(Arc<AtomicUsize>);

impl Drop for LiveGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Starts a named session thread, counted in `shared.live` while it runs.
pub(crate) fn spawn(name: &str, shared: &Shared, f: impl FnOnce() + Send + 'static) -> io::Result<JoinHandle<()>> {
    shared.live.fetch_add(1, Ordering::SeqCst);
    let guard = LiveGuard(Arc::clone(&shared.live));
    thread::Builder::new().name(name.to_owned()).spawn(move || {
        let _guard = guard;
        f();
    })
}

/// The 32-bit RTP timestamp of a str0m media time (RTP time wraps at 32 bits).
#[allow(clippy::cast_possible_truncation)]
pub(crate) fn rtp32(time: u64) -> u32 {
    time as u32
}

/// Why a session's network thread ended.
enum End {
    Requested,
    PeerGone,
    Failed(String),
}

impl fmt::Display for End {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            End::Requested => f.write_str("closed"),
            End::PeerGone => f.write_str("the other side went away"),
            End::Failed(why) => f.write_str(why),
        }
    }
}

/// What the network thread does with received media.
pub(crate) struct Inbound {
    /// The viewer's decoder.
    pub(crate) video: Option<SyncSender<VideoUnit>>,
    pub(crate) audio: Option<AudioIn>,
    pub(crate) on_packet: Option<PacketHook>,
}

/// The session's data channel, on the network thread.
pub(crate) struct Texts {
    pub(crate) label: &'static str,
    /// `None` on the answering side until the channel opens.
    pub(crate) id: Option<ChannelId>,
    pub(crate) outgoing: Receiver<String>,
    /// Taken from `outgoing`, but the channel had no room for it.
    pub(crate) unsent: Option<String>,
    pub(crate) incoming: SyncSender<String>,
}

/// The network thread's state.
pub(crate) struct Driver {
    pub(crate) role: &'static str,
    pub(crate) rtc: Rtc,
    pub(crate) path: Box<dyn PacketPath>,
    pub(crate) shared: Arc<Shared>,
    pub(crate) outgoing: Receiver<Outgoing>,
    pub(crate) video_mid: Option<Mid>,
    pub(crate) audio_mid: Option<Mid>,
    pub(crate) inbound: Inbound,
    pub(crate) texts: Option<Texts>,
    /// The decoder's queue overflowed: the next unit it gets must resync.
    video_gap: bool,
    last_pli: Option<Instant>,
}

impl Driver {
    pub(crate) fn new(
        role: &'static str,
        rtc: Rtc,
        path: Box<dyn PacketPath>,
        shared: Arc<Shared>,
        outgoing: Receiver<Outgoing>,
    ) -> Driver {
        Driver {
            role,
            rtc,
            path,
            shared,
            outgoing,
            video_mid: None,
            audio_mid: None,
            inbound: Inbound { video: None, audio: None, on_packet: None },
            texts: None,
            video_gap: false,
            last_pli: None,
        }
    }

    /// Runs the session until it is closed or fails, then says goodbye to the other side of a call.
    pub(crate) fn run(mut self) {
        let end = self.drive();
        tracing::debug!(role = self.role, "skydive-rtc: session ended: {end}");
        self.shared.connected.store(false, Ordering::Relaxed);
        self.shared.channel_open.store(false, Ordering::Release);
        self.shared.ended.store(true, Ordering::Release);
        if !matches!(end, End::PeerGone) {
            if matches!(end, End::Requested) && matches!(self.deliver_texts(), Err(End::PeerGone)) {
                return;
            }
            // `disconnect` tells the other side nothing. A camera finds out by itself, as it always
            // has; a call has to end for its service at once.
            if self.texts.is_none() || self.rtc.close().is_err() {
                self.rtc.disconnect();
            }
            let _ = self.poll();
        }
    }

    /// Goes on until the other side has all the texts, for [`DELIVERY_LIMIT`] at most. What was said last is part of
    /// the goodbye, and a datagram that is lost has to be sent again.
    fn deliver_texts(&mut self) -> Result<(), End> {
        let deadline = Instant::now() + DELIVERY_LIMIT;
        let mut buf = vec![0u8; DATAGRAM];
        while Instant::now() < deadline && self.rtc.is_alive() {
            self.send_texts();
            let Some(texts) = &self.texts else { return Ok(()) };
            let Some(mut channel) = texts.id.and_then(|id| self.rtc.channel(id)) else { return Ok(()) };
            if texts.unsent.is_none() && channel.buffered_amount() == 0 {
                return Ok(());
            }
            let timeout = self.poll()?;
            self.wait(&mut buf, timeout)?;
        }
        Ok(())
    }

    fn drive(&mut self) -> End {
        let started = Instant::now();
        let mut buf = vec![0u8; DATAGRAM];
        loop {
            if self.shared.stop.load(Ordering::Relaxed) {
                return End::Requested;
            }
            if !self.rtc.is_alive() {
                return End::PeerGone;
            }
            let connected = self.shared.connected();
            if !connected && started.elapsed() > CONNECT_TIMEOUT {
                return End::Failed("the other side did not connect in time".into());
            }
            if connected {
                self.send_outgoing();
                self.send_texts();
                self.keyframes();
            } else {
                while self.outgoing.try_recv().is_ok() {}
            }
            let timeout = match self.poll() {
                Ok(t) => t,
                Err(end) => return end,
            };
            if let Err(end) = self.wait(&mut buf, timeout) {
                return end;
            }
        }
    }

    /// Hands str0m the next datagram, or the time once it is `timeout` or [`POLL_INTERVAL`] has passed.
    fn wait(&mut self, buf: &mut [u8], timeout: Instant) -> Result<(), End> {
        let wait = timeout.saturating_duration_since(Instant::now()).min(POLL_INTERVAL);
        let input = if wait.is_zero() {
            Input::Timeout(Instant::now())
        } else {
            match self.path.recv(buf, wait) {
                Ok(Some((source, destination, n))) => {
                    self.shared.bytes_in.fetch_add(n as u64, Ordering::Relaxed);
                    match buf[..n].try_into() {
                        Ok(contents) => Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination, contents }),
                        // Not STUN, DTLS or RTP: ignore it.
                        Err(_) => return Ok(()),
                    }
                }
                Ok(None) => Input::Timeout(Instant::now()),
                Err(e) => return Err(End::Failed(format!("packet path: {e}"))),
            }
        };
        self.rtc.handle_input(input).map_err(|e| End::Failed(format!("rtc: {e}")))
    }

    /// Handles everything str0m has to say; returns its next deadline.
    fn poll(&mut self) -> Result<Instant, End> {
        loop {
            match self.rtc.poll_output() {
                Err(e) => return Err(End::Failed(format!("rtc: {e}"))),
                Ok(Output::Timeout(t)) => return Ok(t),
                Ok(Output::Transmit(t)) => {
                    self.shared.bytes_out.fetch_add(t.contents.len() as u64, Ordering::Relaxed);
                    if let Err(e) = self.path.send(t.source, t.destination, &t.contents) {
                        tracing::trace!(role = self.role, "skydive-rtc: send: {e}");
                    }
                }
                Ok(Output::Event(event)) => {
                    if let Some(end) = self.on_event(event) {
                        return Err(end);
                    }
                }
            }
        }
    }

    fn on_event(&mut self, event: Event) -> Option<End> {
        match event {
            Event::Connected => {
                self.shared.connected.store(true, Ordering::Relaxed);
                // The first picture sent is a keyframe.
                self.shared.keyframe_requested.store(true, Ordering::Relaxed);
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return Some(End::PeerGone),
            Event::MediaAdded(m) if m.kind == StrKind::Video && self.video_mid.is_none() => self.video_mid = Some(m.mid),
            Event::MediaAdded(m) if m.kind == StrKind::Audio && self.audio_mid.is_none() => self.audio_mid = Some(m.mid),
            Event::MediaData(data) => {
                let at = Instant::now();
                let rtp_time = rtp32(data.time.numer());
                let kind = if Some(data.mid) == self.video_mid {
                    MediaKind::Video
                } else if Some(data.mid) == self.audio_mid {
                    MediaKind::Audio
                } else {
                    return None;
                };
                if let Some(hook) = &self.inbound.on_packet
                    && let Some(f) = hook.lock().unwrap_or_else(PoisonError::into_inner).as_mut()
                {
                    f(MediaPacket { kind, at, rtp_time, data: data.data.to_vec() });
                }
                match kind {
                    MediaKind::Video => {
                        self.shared.video_frames.fetch_add(1, Ordering::Relaxed);
                        if !data.contiguous {
                            self.shared.pli_wanted.store(true, Ordering::Relaxed);
                        }
                        if let Some(tx) = &self.inbound.video {
                            let resync = self.video_gap || !data.contiguous;
                            match tx.try_send(VideoUnit { data: data.data, received: at, rtp_time, resync }) {
                                Ok(()) => self.video_gap = false,
                                Err(TrySendError::Full(_)) => {
                                    self.video_gap = true;
                                    self.shared.pli_wanted.store(true, Ordering::Relaxed);
                                }
                                Err(TrySendError::Disconnected(_)) => {}
                            }
                        }
                    }
                    MediaKind::Audio => {
                        self.shared.audio_packets.fetch_add(1, Ordering::Relaxed);
                        if let Some(audio) = &mut self.inbound.audio {
                            audio.decode(&data.data, rtp_time, at);
                        }
                    }
                }
            }
            Event::ChannelOpen(id, label) => {
                if let Some(texts) = &mut self.texts
                    && label == texts.label
                {
                    texts.id = Some(id);
                    self.shared.channel_open.store(true, Ordering::Release);
                }
            }
            Event::ChannelData(data) => {
                if let Some(texts) = &self.texts
                    && texts.id == Some(data.id)
                    && let Ok(text) = String::from_utf8(data.data)
                    && let Err(TrySendError::Full(_)) = texts.incoming.try_send(text)
                {
                    // Leaving one out could lose the one that matters.
                    return Some(End::Failed("nobody reads the data channel".into()));
                }
            }
            Event::ChannelClose(id) if self.texts.as_ref().is_some_and(|t| t.id == Some(id)) => {
                self.shared.channel_open.store(false, Ordering::Release);
            }
            Event::KeyframeRequest(_) => self.shared.keyframe_requested.store(true, Ordering::Relaxed),
            Event::PeerStats(stats) => {
                let ice = stats.selected_candidate_pair.and_then(|pair| pair.current_round_trip_time);
                if let Some(rtt) = ice.or(stats.rtt) {
                    self.shared.set_rtt(rtt);
                }
            }
            Event::MediaEgressStats(stats) => {
                if let Some(rtt) = stats.rtt
                    && self.shared.rtt_us.load(Ordering::Relaxed) == u64::MAX
                {
                    self.shared.set_rtt(rtt);
                }
            }
            _ => {}
        }
        None
    }

    /// Writes what the codecs have ready.
    fn send_outgoing(&mut self) {
        while let Ok(item) = self.outgoing.try_recv() {
            let (mid, codec, at, time, data) = match item {
                Outgoing::Video { data, at, rtp_time } => {
                    (self.video_mid, Codec::H264, at, MediaTime::new(rtp_time, Frequency::NINETY_KHZ), data)
                }
                Outgoing::Audio { data, at, rtp_time } => {
                    (self.audio_mid, Codec::Opus, at, MediaTime::new(rtp_time, Frequency::FORTY_EIGHT_KHZ), data)
                }
            };
            let Some(writer) = mid.and_then(|mid| self.rtc.writer(mid)) else { continue };
            let Some(pt) = payload_type(&writer, codec) else { continue };
            if let Err(e) = writer.write(pt, at, time, data) {
                tracing::debug!(role = self.role, "skydive-rtc: {codec:?} not sent: {e}");
            } else if codec == Codec::Opus {
                self.shared.outgoing_audio.fetch_add(1, Ordering::Release);
            }
        }
    }

    /// Writes the texts that wait, in order, as far as the channel has room.
    fn send_texts(&mut self) {
        let Some(texts) = &mut self.texts else { return };
        let Some(mut channel) = texts.id.and_then(|id| self.rtc.channel(id)) else { return };
        while let Some(text) = texts.unsent.take().or_else(|| texts.outgoing.try_recv().ok()) {
            match channel.write(false, text.as_bytes()) {
                Ok(true) => {}
                Ok(false) => {
                    texts.unsent = Some(text);
                    return;
                }
                Err(e) => tracing::debug!(role = self.role, "skydive-rtc: text not sent: {e}"),
            }
        }
    }

    /// The viewer asks for a keyframe when told to, or while no picture has been decoded for a
    /// while (before the first, or after a loss the decoder could not get over).
    fn keyframes(&mut self) {
        let Some(mid) = self.video_mid else { return };
        if self.inbound.video.is_none() {
            return;
        }
        let now = Instant::now();
        let recent = |t: Option<Instant>| t.is_some_and(|t| now.duration_since(t) < KEYFRAME_RETRY);
        let wanted = self.shared.pli_wanted.swap(false, Ordering::Relaxed);
        if !wanted && (recent(self.shared.last_picture()) || recent(self.last_pli)) {
            return;
        }
        if let Some(mut writer) = self.rtc.writer(mid)
            && writer.request_keyframe(None, KeyframeRequestKind::Pli).is_ok()
        {
            self.last_pli = Some(now);
        }
    }
}

/// The payload type to send `codec` with. For H.264, packetization mode 1 and constrained
/// baseline (what the encoder makes) first.
fn payload_type(writer: &Writer<'_>, codec: Codec) -> Option<Pt> {
    let rank = |p: &PayloadParams| {
        let format = p.spec().format;
        let mode1 = format.packetization_mode == Some(1);
        let profile = format.profile_level_id.map(|id| id >> 8);
        match (mode1, profile) {
            (true, Some(0x42e0)) => 0,
            (true, Some(0x4200)) => 1,
            (true, _) => 2,
            _ => 3,
        }
    };
    writer.payload_params().filter(|p| p.spec().codec == codec).min_by_key(|p| rank(p)).map(PayloadParams::pt)
}
