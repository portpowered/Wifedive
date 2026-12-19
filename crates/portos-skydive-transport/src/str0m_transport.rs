//! W4 with str0m: one `Rtc` and one UDP socket, driven by one blocking
//! thread.
//!
//! The offer matches the app's shape (plan §2.1): BUNDLE of audio (Opus PT 111,
//! send and receive), video (H.264 PT 98 with RTX 99, constrained baseline
//! 3.1, packetization mode 1, send) and the application m-line with the data
//! channel negotiated out of band on stream 0. Every offer str0m makes is
//! `a=setup:actpass`; the server answers `active`, so this side is the DTLS
//! server. The server is ICE-lite, so this side is the controlling agent
//! and runs the checks from its one host candidate.
//!
//! The thread never blocks on the caller: outbound messages reach it through
//! [`crate::link_io`] (with every datagram), inbound ones are handed over with
//! `try_send` and held back (up to [`INBOUND_BACKLOG`] events and
//! [`INBOUND_BACKLOG_BYTES`]) while the caller is slow. Nothing reads the socket
//! with a timeout (W7b): a helper thread blocks on it and the link thread waits
//! on a channel up to str0m's next deadline. It counts on its own copy of the
//! [`LinkStats`] and publishes it without waiting on readers.
//!
//! Data-channel texts (acks, results, NACKs, telemetry, typed text) go out ahead of history
//! frames waiting for the channel, each kind in its own order (`outbound`): the core's wire-order
//! guarantees (core spec 8) order history only among itself.

mod outbound;
mod timing;

use std::collections::VecDeque;
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError, TryLockError};
use std::thread;
use std::time::{Duration, Instant};

use str0m::change::{SdpAnswer, SdpPendingOffer};
use str0m::channel::{ChannelConfig, ChannelId, Reliability};
use str0m::config::DtlsVersion;
use str0m::format::{Codec, FormatParams};
use str0m::media::{Direction, Frequency, MediaKind, Mid, Pt};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use crate::error::SkydiveError;
pub use crate::link_io::receive_threads;
use crate::link_io::{Datagram, LinkIo, Wake};
use crate::profile::{AudioShape, Profile, VideoShape};
use crate::transport::{CloseReason, Inbound, LINK_CAPACITY, Link, LinkStats, Outbound, PhaseStamps, Transport};

/// The most inbound events held back for a slow caller before the session
/// is failed rather than grow without bound.
pub const INBOUND_BACKLOG: usize = 8192;
/// The most bytes of inbound events (texts, binaries, audio) held back for a slow caller: a text
/// can be 256 KiB, so the event count alone would allow 2 GiB.
pub const INBOUND_BACKLOG_BYTES: usize = 64 << 20;
/// The most bytes of data-channel texts (everything but history, which the core paces by the
/// send buffer's room) waiting for the channel. More means the channel stopped draining while
/// ICE still answers: the session ends ([`CloseReason::OutboundBacklog`]) rather than grow.
pub const OUTBOUND_TEXT_BYTES: usize = 1 << 20;
/// History goes on the channel only while it buffers less than this; the rest of History's credit
/// waits in the transport, where a text can still overtake it. On the ordered channel a text
/// waits for everything buffered before it, so this bounds an ack's wait behind history to about
/// this plus one frame (96 KiB: 150 ms at 5 Mbit/s), not the whole 256 KiB credit.
pub const HISTORY_IN_CHANNEL: usize = SEND_LOW_WATER;
/// The send buffer asked of the system, so a burst of datagrams (a keyframe) is queued by the
/// system rather than block `send_to` on the link thread.
const SEND_SOCKET_BUFFER: usize = 1 << 20;
/// The longest a close waits for str0m to send its goodbyes.
const CLOSE_DRAIN: Duration = Duration::from_millis(250);
/// The receive buffer asked of the system: a keyframe burst both ways.
const RECEIVE_BUFFER: usize = 4 << 20;
/// The data channel's send buffer: str0m refuses a write past it. The 256 KiB the core's History
/// assumes before the first [`Inbound::Buffered`] (`DEFAULT_CREDIT`).
pub const SEND_BUFFER: usize = 262_144;
/// Below this many buffered bytes str0m says so, and the caller is told the room.
pub const SEND_LOW_WATER: usize = SEND_BUFFER / 4;
/// The SCTP `a=max-message-size` this client offers: 256 KiB.
const MAX_MESSAGE_SIZE: u32 = 262_144;
/// The first STUN retransmit waits at most this long.
const INITIAL_STUN_RTO_MAX: Duration = Duration::from_millis(250);

/// How a [`Str0mTransport`] is set up.
#[derive(Debug, Clone)]
pub struct Str0mConfig {
    /// The address offered as the ICE host candidate; `None`: the address
    /// of the interface with the default route.
    pub host: Option<IpAddr>,
    /// How long ICE and DTLS may take once the answer is applied.
    pub connect_timeout: Duration,
    /// `Auto` as DTLS server takes 1.3 when the client offers it (the app
    /// forces 1.3) and falls back to 1.2.
    pub dtls: DtlsVersion,
    /// SCTP over DTLS with the INIT in the SDP (`a=sctp-init`), as the app.
    pub snap: bool,
    pub channel_id: u16,
    pub channel_label: String,
    /// The data channel's largest message, announced in the offer.
    pub max_message_size: u32,
    pub video: VideoShape,
    pub audio: AudioShape,
    /// How soon a peer that stopped answering is noticed. `None` keeps
    /// str0m's (3 s and 9: about 24 s of silence). Tests shorten it to see a
    /// killed server end the session.
    pub ice_liveness: Option<IceLiveness>,
    /// Test observer for access units accepted by the RTC writer, keyed by RTP time.
    #[cfg(feature = "test-util")]
    pub video_written: Option<fn(u64)>,
    /// Tests can make str0m reject a write after track and codec lookup.
    #[cfg(feature = "test-util")]
    pub reject_media_writes: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Drop the socket without a DTLS/SCTP goodbye on the next pump iteration.
    #[cfg(feature = "test-util")]
    pub cut_link: Option<Arc<AtomicBool>>,
    /// While set, nothing is written to the data channel, as if SCTP never drained.
    #[cfg(feature = "test-util")]
    pub hold_channel: Option<Arc<AtomicBool>>,
}

/// How soon a silent peer is noticed: the cap on the STUN retransmission
/// timeout and the retransmits before ICE gives up. The first retransmit
/// waits at most 250 ms; each one after doubles up to `max_rto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IceLiveness {
    pub max_rto: Duration,
    pub retransmits: usize,
}

impl IceLiveness {
    /// The product's (owner's ruling, 2026-12-16): about 1 s × 8, so a
    /// silent server is noticed in about 7 to 9 s rather than str0m's 24 s.
    /// There is no reconnect before M5, so a Wi-Fi blip longer than that
    /// ends the call. To confirm in the live test.
    pub const PRODUCT: IceLiveness = IceLiveness { max_rto: Duration::from_secs(1), retransmits: 8 };
}

/// str0m's ICE and DTLS budget in the product: longer than the core's 8 s
/// data-channel deadline (`CONNECT_TIMEOUT_NS`), so the core's fires first
/// and a connect that runs out of time always closes as the core's
/// `HandshakeTimeout`, never as this transport's `ConnectTimeout`.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(8_500);

impl Str0mConfig {
    /// The shape `profile` recorded, with the product's connect budget
    /// ([`CONNECT_TIMEOUT`]) and liveness ([`IceLiveness::PRODUCT`]).
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Str0mConfig {
        Str0mConfig {
            host: None,
            connect_timeout: CONNECT_TIMEOUT,
            dtls: DtlsVersion::Auto,
            snap: true,
            channel_id: profile.data_channel_id,
            channel_label: profile.data_channel_label.clone(),
            max_message_size: MAX_MESSAGE_SIZE,
            video: profile.video.clone(),
            audio: profile.audio.clone(),
            ice_liveness: Some(IceLiveness::PRODUCT),
            #[cfg(feature = "test-util")]
            video_written: None,
            #[cfg(feature = "test-util")]
            reject_media_writes: None,
            #[cfg(feature = "test-util")]
            cut_link: None,
            #[cfg(feature = "test-util")]
            hold_channel: None,
        }
    }
}

/// The str0m transport, before its answer.
pub struct Str0mTransport {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    config: Str0mConfig,
    pending: Option<SdpPendingOffer>,
    audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
    channel: Option<ChannelId>,
    tap: Option<WireTap>,
}

/// Application traffic at the str0m boundary. The observer runs on the transport thread between
/// str0m taking a write and sending it, so it must return without waiting or copying media: video
/// and the recorded microphone samples come shared (`Arc`), and keeping them is a reference count.
pub enum WireEvent<'a> {
    Message { incoming: bool, binary: bool, data: &'a [u8] },
    Video { rtp_time: u64, mark: crate::transport::VideoMark, timing: Option<crate::timing::VideoTiming>, data: &'a Arc<[u8]> },
    Audio { incoming: bool, rtp_time: u64, data: &'a [u8], pcm: Option<&'a Arc<[f32]>> },
    ChannelOpen,
}

type WireTap = Box<dyn Fn(WireEvent<'_>) + Send>;

impl Str0mTransport {
    pub fn new(config: Str0mConfig) -> Result<Str0mTransport, SkydiveError> {
        let ip = config
            .host
            .or_else(default_route_address)
            .ok_or_else(|| SkydiveError::Setup("this computer has no network address to send from".into()))?;
        // Bound to every interface of the family, so the receive thread's loopback wake still gets
        // through once `ip` is gone (Wi-Fi drop, VPN toggle, sleep). `ip` is only the host
        // candidate; the ICE checks decide which peers count.
        let any = if ip.is_ipv4() { IpAddr::V4(Ipv4Addr::UNSPECIFIED) } else { IpAddr::V6(Ipv6Addr::UNSPECIFIED) };
        let socket = bind_udp(SocketAddr::new(any, 0)).map_err(|e| SkydiveError::Setup(format!("UDP socket: {e}")))?;
        let port = socket.local_addr().map_err(|e| SkydiveError::Setup(format!("UDP socket address: {e}")))?.port();
        let local = SocketAddr::new(ip, port);
        let profile_level_id = u32::from_str_radix(&config.video.profile_level_id, 16)
            .map_err(|_| SkydiveError::Setup(format!("bad profile-level-id {}", config.video.profile_level_id)))?;
        let mut rtc_config = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .clear_codecs()
            .set_dtls_version(config.dtls)
            .set_snap_enabled(config.snap)
            .set_sctp_max_message_size(config.max_message_size)
            .set_sctp_max_buffered_amount(SEND_BUFFER)
            .set_stats_interval(Some(Duration::from_secs(1)));
        if let Some(IceLiveness { max_rto, retransmits }) = config.ice_liveness {
            rtc_config.set_initial_stun_rto(max_rto.min(INITIAL_STUN_RTO_MAX));
            rtc_config.set_max_stun_rto(max_rto);
            rtc_config.set_max_stun_retransmits(retransmits);
        }
        let codecs = rtc_config.codec_config();
        codecs.add_config(
            Pt::from(config.audio.payload_type),
            None,
            Codec::Opus,
            Frequency::new(config.audio.clock_rate).unwrap_or(Frequency::FORTY_EIGHT_KHZ),
            Some(config.audio.channels),
            FormatParams {
                min_p_time: Some(config.audio.min_ptime),
                use_inband_fec: Some(config.audio.inband_fec),
                ..FormatParams::default()
            },
        );
        codecs.add_h264(Pt::from(config.video.payload_type), Some(Pt::from(config.video.rtx_payload_type)), true, profile_level_id);
        let mut rtc = rtc_config.build(Instant::now());
        let candidate = Candidate::host(local, "udp").map_err(|e| SkydiveError::Setup(format!("host candidate {local}: {e}")))?;
        rtc.add_local_candidate(candidate);
        Ok(Str0mTransport { rtc, socket, local, config, pending: None, audio_mid: None, video_mid: None, channel: None, tap: None })
    }

    /// Observe the negotiated data channel and received Opus without exposing signalling bodies.
    pub fn observe(&mut self, tap: impl Fn(WireEvent<'_>) + Send + 'static) {
        self.tap = Some(Box::new(tap));
    }

    /// The host candidate: the interface address and the socket's port (the socket itself is
    /// bound to every interface).
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }
}

impl Transport for Str0mTransport {
    fn offer(&mut self) -> Result<String, SkydiveError> {
        let mut api = self.rtc.sdp_api();
        let audio = api.add_media(MediaKind::Audio, Direction::SendRecv, Some("skydive".into()), Some("audio".into()), None);
        let video = api.add_media(MediaKind::Video, Direction::SendOnly, Some("skydive".into()), Some("screen".into()), None);
        let channel = api.add_channel_with_config(ChannelConfig {
            label: self.config.channel_label.clone(),
            ordered: true,
            reliability: Reliability::Reliable,
            negotiated: Some(self.config.channel_id),
            protocol: String::new(),
        });
        let (offer, pending) = api.apply().ok_or_else(|| SkydiveError::Setup("str0m made no offer".into()))?;
        self.audio_mid = Some(audio);
        self.video_mid = Some(video);
        self.channel = Some(channel);
        self.pending = Some(pending);
        Ok(offer.to_sdp_string())
    }

    fn start(mut self: Box<Self>, answer_sdp: &str) -> Result<Link, SkydiveError> {
        let pending = self.pending.take().ok_or_else(|| SkydiveError::Transport("start before offer".into()))?;
        let answer = SdpAnswer::from_sdp_string(answer_sdp).map_err(|e| SkydiveError::Transport(format!("the answer is not SDP: {e}")))?;
        self.rtc.sdp_api().accept_answer(pending, answer).map_err(|e| SkydiveError::Transport(format!("cannot apply the answer: {e}")))?;

        let (out_tx, out_rx) = mpsc::sync_channel::<Outbound>(LINK_CAPACITY);
        let (timing, timing_rx) = crate::timing::observations(LINK_CAPACITY);
        let (in_tx, in_rx) = mpsc::sync_channel::<Inbound>(LINK_CAPACITY);
        let stop = Arc::new(AtomicBool::new(false));
        let stats = Arc::new(Mutex::new(LinkStats::default()));
        let Str0mTransport { rtc, socket, local, config, audio_mid, video_mid, channel, tap, .. } = *self;
        let (io, stop_waker) = LinkIo::start(&socket, out_rx, out_tx.clone())
            .map_err(|e| SkydiveError::Transport(format!("start the session threads: {e}")))?;
        let mut driver = Driver {
            rtc,
            socket,
            io,
            local,
            connect_timeout: config.connect_timeout,
            #[cfg(feature = "test-util")]
            video_written: config.video_written,
            #[cfg(feature = "test-util")]
            reject_media_writes: config.reject_media_writes,
            #[cfg(feature = "test-util")]
            cut_link: config.cut_link,
            #[cfg(feature = "test-util")]
            hold_channel: config.hold_channel,
            audio_mid,
            video_mid,
            channel,
            channel_open: false,
            connected: false,
            inbound: in_tx,
            backlog: Backlog::default(),
            pending: outbound::Pending::default(),
            timing,
            history_taken: 0,
            report_due: false,
            counts: LinkStats::default(),
            unpublished: Unpublished::Nothing,
            stats: Arc::clone(&stats),
            stop: Arc::clone(&stop),
            tap,
            remote: std::cell::Cell::new(None),
        };
        let thread = thread::Builder::new()
            .name("skydive-rtc".into())
            .spawn(move || {
                crate::os::favour_this_thread();
                driver.run();
            })
            .map_err(|e| SkydiveError::Transport(format!("start the session thread: {e}")))?;
        Ok(Link::new(out_tx, in_rx, stop, stats, thread).with_timing(timing_rx).with_stop_waker(Box::new(move || stop_waker.wake())))
    }
}

struct Driver {
    rtc: Rtc,
    /// Sends; the receive thread in `io` reads.
    socket: UdpSocket,
    /// Datagrams and outbound messages as they come (dropping it stops its threads).
    io: LinkIo,
    /// The host candidate, which str0m matches each datagram's destination against (the socket
    /// is bound to every interface, so its own address would not match).
    local: SocketAddr,
    connect_timeout: Duration,
    #[cfg(feature = "test-util")]
    video_written: Option<fn(u64)>,
    #[cfg(feature = "test-util")]
    reject_media_writes: Option<Arc<std::sync::atomic::AtomicUsize>>,
    #[cfg(feature = "test-util")]
    cut_link: Option<Arc<AtomicBool>>,
    #[cfg(feature = "test-util")]
    hold_channel: Option<Arc<AtomicBool>>,
    audio_mid: Option<Mid>,
    video_mid: Option<Mid>,
    channel: Option<ChannelId>,
    channel_open: bool,
    connected: bool,
    inbound: SyncSender<Inbound>,
    /// Inbound events the caller has not taken yet.
    backlog: Backlog,
    /// Data-channel messages waiting for the channel to open or for room.
    pending: outbound::Pending,
    /// History messages taken (wrapping), for [`Inbound::Buffered`].
    history_taken: u32,
    timing: crate::timing::ObservationSender<crate::timing::Timing>,
    /// A history packet was taken or written, or the buffer ran low: report the room.
    report_due: bool,
    /// The counters as this thread keeps them; `stats` is the copy readers see.
    counts: LinkStats,
    /// What changed in `counts` since it was last published.
    unpublished: Unpublished,
    stats: Arc<Mutex<LinkStats>>,
    stop: Arc<AtomicBool>,
    tap: Option<WireTap>,
    /// The selected pair's remote candidate, as last reported.
    remote: std::cell::Cell<Option<SocketAddr>>,
}

impl Driver {
    fn run(&mut self) {
        let reason = self.pump();
        self.close_gracefully();
        let (turn, send) = (self.counts.longest_turn, self.counts.longest_send);
        tracing::info!(
            longest_turn_us = u64::try_from(turn.as_micros()).unwrap_or(u64::MAX),
            longest_send_us = u64::try_from(send.as_micros()).unwrap_or(u64::MAX),
            "skydive transport: the link thread's longest turn and UDP send this call"
        );
        self.unpublished = self.unpublished.max(Unpublished::Counts);
        self.publish(true);
        // Best effort, in order: what the caller has not taken, then the end.
        while let Some(event) = self.backlog.pop_front() {
            if self.inbound.send(event).is_err() {
                return;
            }
        }
        let _ = self.inbound.send(Inbound::Closed(reason));
    }

    fn pump(&mut self) -> CloseReason {
        let connect_by = Instant::now() + self.connect_timeout;
        // When this turn began: the last wake.
        let mut woke = Instant::now();
        loop {
            #[cfg(feature = "test-util")]
            if self.link_cut() {
                return CloseReason::Remote;
            }
            if self.stop.load(Ordering::Relaxed) {
                return CloseReason::Local;
            }
            if !self.connected && Instant::now() > connect_by {
                return CloseReason::ConnectTimeout;
            }
            if let Err(e) = self.write_messages() {
                return CloseReason::Failed(e);
            }
            self.report_buffered();
            // Before the datagrams go: a peer that saw a message finds it counted.
            self.publish(false);
            let timeout = match self.poll() {
                Ok(t) => t,
                Err(reason) => return reason,
            };
            // Before the events go: a caller that took one finds it counted.
            self.publish(self.unpublished == Unpublished::Phases);
            if let Err(reason) = self.hand_over() {
                return reason;
            }
            let busy = woke.elapsed();
            if busy > self.counts.longest_turn {
                self.count(|s| s.longest_turn = busy);
            }
            let deadline = if self.connected { timeout } else { timeout.min(connect_by) };
            let wake = self.io.next(deadline);
            woke = Instant::now();
            let handled = match wake {
                None => self.rtc.handle_input(Input::Timeout(Instant::now())).map_err(|e| format!("rtc: {e}")),
                Some(Wake::Datagram(datagram)) => self.receive(datagram),
                Some(Wake::Outbound(message)) => {
                    if let Err(reason) = self.take(message) {
                        return reason;
                    }
                    // A steady stream of messages must not hold str0m's timers back.
                    let now = Instant::now();
                    if now < deadline {
                        continue;
                    }
                    self.rtc.handle_input(Input::Timeout(now)).map_err(|e| format!("rtc: {e}"))
                }
                // The Link closed.
                Some(Wake::Stop) => return CloseReason::Local,
                Some(Wake::ReceiveFailed(e)) => return CloseReason::Failed(format!("UDP receive: {e}")),
                Some(Wake::HelpersGone) => return CloseReason::Failed("the session's socket threads ended".into()),
            };
            if let Err(e) = handled {
                return CloseReason::Failed(e);
            }
        }
    }

    /// Handles str0m's output until it asks for a timeout, which it returns.
    fn poll(&mut self) -> Result<Instant, CloseReason> {
        loop {
            match self.rtc.poll_output() {
                Err(e) => return Err(CloseReason::Failed(format!("rtc: {e}"))),
                Ok(Output::Timeout(t)) => return Ok(t),
                Ok(Output::Transmit(t)) => self.transmit(&t),
                Ok(Output::Event(event)) => {
                    if let Some(reason) = self.on_event(event) {
                        return Err(reason);
                    }
                }
            }
        }
    }

    /// Counts one datagram, feeds it to str0m and hands its buffer back.
    fn receive(&mut self, datagram: Datagram) -> Result<(), String> {
        // str0m is given the time it is handled, not `datagram.at`: str0m's clock must never go
        // back, and a datagram read before the last timeout str0m handled would take it back.
        // The arrival time only feeds the latency counter.
        let now = Instant::now();
        let rtp = is_rtp(datagram.bytes());
        self.count(|s| {
            s.datagrams_received += 1;
            s.rtp_packets_received += u64::from(rtp);
            s.receive_latency.record(now.saturating_duration_since(datagram.at));
        });
        let handled = match datagram.bytes().try_into() {
            Ok(contents) => {
                let receive = Receive { proto: Protocol::Udp, source: datagram.source, destination: self.local, contents };
                self.rtc.handle_input(Input::Receive(now, receive)).map_err(|e| format!("rtc: {e}"))
            }
            Err(_) => Ok(()), // not STUN, DTLS or RTP
        };
        self.io.recycle(datagram);
        handled
    }

    /// Sends one datagram str0m made, counting it (and a refusal: a full send buffer) and timing
    /// the send.
    fn transmit(&mut self, t: &Transmit) {
        let started = Instant::now();
        let failed = self.socket.send_to(&t.contents, t.destination).is_err();
        let took = started.elapsed();
        self.count(|s| {
            s.datagrams_sent += 1;
            s.datagrams_send_failed += u64::from(failed);
            s.longest_send = s.longest_send.max(took);
        });
    }

    fn on_event(&mut self, event: Event) -> Option<CloseReason> {
        self.observe_stats(&event);
        match event {
            // With SNAP str0m opens the negotiated channel as soon as SCTP
            // is set up, which can be before DTLS is: the caller is told it
            // is open once both are, after `Connected`.
            Event::Connected => {
                self.connected = true;
                let now = Instant::now();
                self.stamp(|p| _ = p.dtls_connected.get_or_insert(now));
                self.backlog.push_back(Inbound::Connected { at: now });
                if self.channel_open {
                    self.channel_opened(now);
                }
            }
            Event::ChannelOpen(id, _) if Some(id) == self.channel => {
                self.channel_open = true;
                if let Some(mut channel) = self.rtc.channel(id) {
                    channel.set_buffered_amount_low_threshold(SEND_LOW_WATER);
                }
                let now = Instant::now();
                self.stamp(|p| _ = p.sctp_up.get_or_insert(now));
                if self.connected {
                    self.channel_opened(now);
                }
            }
            Event::ChannelData(data) if Some(data.id) == self.channel => {
                let received = Instant::now();
                self.count(|s| s.messages_received += 1);
                self.observe(crate::timing::Timing::ServerReceipt(received));
                if let Some(tap) = &self.tap {
                    tap(WireEvent::Message { incoming: true, binary: data.binary, data: &data.data });
                }
                self.backlog.push_back(if data.binary {
                    Inbound::Binary(data.data)
                } else {
                    Inbound::ReceivedText { text: String::from_utf8_lossy(&data.data).into_owned(), at: received }
                });
            }
            Event::ChannelBufferedAmountLow(id) if Some(id) == self.channel => self.report_due = true,
            Event::ChannelClose(id) if Some(id) == self.channel => return Some(CloseReason::Remote),
            Event::MediaData(data) if Some(data.mid) == self.audio_mid => {
                self.observe(crate::timing::Timing::ServerReceipt(Instant::now()));
                self.count(|s| s.audio_packets_received += 1);
                if let Some(tap) = &self.tap {
                    tap(WireEvent::Audio { incoming: true, rtp_time: data.time.numer(), data: &data.data, pcm: None });
                }
                self.backlog.push_back(Inbound::Audio { opus: data.data.to_vec(), rtp_time: data.time.numer() });
            }
            Event::KeyframeRequest(r) if Some(r.mid) == self.video_mid => self.backlog.push_back(Inbound::KeyframeRequest),
            Event::IceConnectionStateChange(IceConnectionState::Connected | IceConnectionState::Completed) => {
                let now = Instant::now();
                self.stamp(|p| _ = p.ice_connected.get_or_insert(now));
            }
            Event::IceConnectionStateChange(IceConnectionState::Disconnected) | Event::Closed => return Some(CloseReason::Remote),
            _ => {}
        }
        None
    }

    fn channel_opened(&mut self, at: Instant) {
        if let Some(tap) = &self.tap {
            tap(WireEvent::ChannelOpen);
        }
        self.backlog.push_back(Inbound::ChannelOpen { at });
    }

    /// Hands the backlog to the caller without waiting.
    fn hand_over(&mut self) -> Result<(), CloseReason> {
        while let Some(event) = self.backlog.pop_front() {
            match self.inbound.try_send(event) {
                Ok(()) => {}
                Err(TrySendError::Full(event)) => {
                    if matches!(event, Inbound::Audio { .. }) {
                        // Late audio is useless: drop it rather than hold it.
                        self.count(|s| s.audio_packets_dropped += 1);
                    } else {
                        self.backlog.push_front(event);
                    }
                    break;
                }
                Err(TrySendError::Disconnected(_)) => return Err(CloseReason::Local),
            }
        }
        if self.backlog.len() > INBOUND_BACKLOG {
            return Err(CloseReason::InboundBacklog { capacity: INBOUND_BACKLOG, fill: self.backlog.len() });
        }
        if self.backlog.bytes > INBOUND_BACKLOG_BYTES {
            return Err(CloseReason::InboundBacklog { capacity: INBOUND_BACKLOG_BYTES, fill: self.backlog.bytes });
        }
        Ok(())
    }

    /// Closes as the app does: RTCP BYE, SCTP shutdown, DTLS `close_notify`,
    /// drained for at most [`CLOSE_DRAIN`]; then stops dead.
    fn close_gracefully(&mut self) {
        #[cfg(feature = "test-util")]
        if self.link_cut() {
            return;
        }
        if self.rtc.close().is_err() {
            self.rtc.disconnect();
            return;
        }
        let deadline = Instant::now() + CLOSE_DRAIN;
        while self.rtc.is_alive() && Instant::now() < deadline {
            let fed = match self.rtc.poll_output() {
                Ok(Output::Transmit(t)) => {
                    self.transmit(&t);
                    true
                }
                Ok(Output::Event(_)) => true,
                Ok(Output::Timeout(t)) => match self.io.next(t.min(deadline)) {
                    None => self.rtc.handle_input(Input::Timeout(Instant::now())).is_ok(),
                    Some(Wake::Datagram(datagram)) => self.receive(datagram).is_ok(),
                    // Too late for the caller's messages.
                    Some(Wake::Outbound(_) | Wake::Stop) => true,
                    Some(Wake::ReceiveFailed(_) | Wake::HelpersGone) => false,
                },
                Err(_) => false,
            };
            if !fed {
                break;
            }
        }
        self.rtc.disconnect();
    }

    #[cfg(feature = "test-util")]
    fn link_cut(&self) -> bool {
        self.cut_link.as_ref().is_some_and(|cut| cut.load(Ordering::Acquire))
    }

    fn count(&mut self, f: impl FnOnce(&mut LinkStats)) {
        f(&mut self.counts);
        self.unpublished = self.unpublished.max(Unpublished::Counts);
    }

    fn stamp(&mut self, f: impl FnOnce(&mut PhaseStamps)) {
        f(&mut self.counts.phases);
        self.unpublished = Unpublished::Phases;
    }

    /// Publishes the counters if they changed: waiting for the lock when `wait`, else skipped
    /// (and tried again next turn) while a reader holds it. The link thread never waits on a
    /// status read but for the phase stamps and the final counters.
    fn publish(&mut self, wait: bool) {
        if self.unpublished == Unpublished::Nothing {
            return;
        }
        let mut stats = if wait {
            self.stats.lock().unwrap_or_else(PoisonError::into_inner)
        } else {
            match self.stats.try_lock() {
                Ok(stats) => stats,
                Err(TryLockError::Poisoned(poisoned)) => poisoned.into_inner(),
                Err(TryLockError::WouldBlock) => return,
            }
        };
        stats.clone_from(&self.counts);
        drop(stats);
        self.unpublished = Unpublished::Nothing;
    }
}

/// What the link thread's counters hold that readers have not seen, least to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
enum Unpublished {
    Nothing,
    Counts,
    /// A phase stamp: published before the event that reports it, waiting for the lock.
    Phases,
}

/// Inbound events the caller has not taken yet, and the bytes they hold.
#[derive(Default)]
struct Backlog {
    events: VecDeque<Inbound>,
    bytes: usize,
}

impl Backlog {
    fn push_back(&mut self, event: Inbound) {
        self.bytes = self.bytes.saturating_add(inbound_bytes(&event));
        self.events.push_back(event);
    }

    fn push_front(&mut self, event: Inbound) {
        self.bytes = self.bytes.saturating_add(inbound_bytes(&event));
        self.events.push_front(event);
    }

    fn pop_front(&mut self) -> Option<Inbound> {
        let event = self.events.pop_front()?;
        self.bytes = self.bytes.saturating_sub(inbound_bytes(&event));
        Some(event)
    }

    fn len(&self) -> usize {
        self.events.len()
    }

    /// Queues a send-buffer report, replacing one the caller has not taken yet if it is last.
    fn report(&mut self, report: Inbound) {
        match self.events.back_mut() {
            Some(last @ Inbound::Buffered { .. }) => *last = report,
            _ => self.push_back(report),
        }
    }
}

/// The payload bytes an inbound event holds.
fn inbound_bytes(event: &Inbound) -> usize {
    match event {
        Inbound::Text(text) | Inbound::ReceivedText { text, .. } => text.len(),
        Inbound::Binary(bytes) | Inbound::Audio { opus: bytes, .. } => bytes.len(),
        _ => 0,
    }
}

/// The address of the interface with the default route. `connect` on a UDP
/// socket only picks a route: nothing is sent.
fn default_route_address() -> Option<IpAddr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?;
    probe.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

/// A UDP socket with a larger receive buffer, which std cannot set.
fn bind_udp(address: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(socket2::Domain::for_address(address), socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Best effort: the system may cap them, and the defaults still work.
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let _ = socket.set_send_buffer_size(SEND_SOCKET_BUFFER);
    socket.bind(&address.into())?;
    Ok(socket.into())
}

/// An RTP packet (any SSRC, declared or not), not RTCP, STUN or DTLS: the first byte is 128 to 191
/// (RFC 7983) and the payload type is not RTCP's 64 to 95 (RFC 5761). The header is not encrypted.
fn is_rtp(datagram: &[u8]) -> bool {
    match datagram {
        [first, second, ..] => (128..=191).contains(first) && !(64..=95).contains(&(second & 0x7f)),
        _ => false,
    }
}

#[cfg(test)]
mod tests {
    use super::is_rtp;

    #[test]
    fn rtp_is_told_from_rtcp_stun_and_dtls() {
        assert!(is_rtp(&[0x80, 111, 0, 1]), "Opus, payload type 111");
        assert!(is_rtp(&[0x80, 0x80 | 0x60, 0, 1]), "video (payload type 96) with the marker bit");
        assert!(!is_rtp(&[0x80, 200, 0, 6]), "an RTCP sender report");
        assert!(!is_rtp(&[0x81, 201, 0, 7]), "an RTCP receiver report");
        assert!(!is_rtp(&[0x00, 0x01, 0, 0]), "STUN");
        assert!(!is_rtp(&[22, 0xfe, 0xfd]), "DTLS");
        assert!(!is_rtp(&[0x80]), "too short");
    }
}
