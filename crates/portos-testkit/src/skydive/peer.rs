//! The WebRTC half of the fake Skydive server: a str0m answerer (ICE-lite,
//! DTLS client, like the real server) running one call on its own thread.

#![allow(clippy::unwrap_used, clippy::expect_used)]

use std::collections::VecDeque;
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use str0m::change::SdpOffer;
use str0m::channel::{ChannelConfig, ChannelId};
use str0m::format::Codec;
use str0m::media::{Frequency, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive, Transmit};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use super::nal;
use super::steps::Driver;

/// How long one call may last before the peer hangs up on its own.
const LIFETIME: Duration = Duration::from_secs(60);
/// The most frames `Seen::frames` keeps.
const MAX_FRAMES: usize = 4096;
/// The most packets `Seen::audio` keeps (80 s at 50 a second).
const MAX_AUDIO: usize = 4096;
/// One Opus packet's length on the 48 kHz clock: 20 ms.
const AUDIO_STEP: u64 = 960;
/// How often the fake server sends a queued audio packet.
const AUDIO_EVERY: Duration = Duration::from_millis(20);

/// Opus packets for the client, sent one every 20 ms once the call is up.
pub type AudioOut = Arc<Mutex<VecDeque<Vec<u8>>>>;
/// Text messages for the client, one sent with each audio packet.
pub type TextOut = Arc<Mutex<VecDeque<String>>>;
/// Binary data-channel messages waiting for the client.
pub type BinaryOut = Arc<Mutex<VecDeque<Vec<u8>>>>;

/// What a [`Peer`] does with the session.
#[derive(Default)]
pub struct PeerScript {
    /// Echo every text message back with `echo:` in front.
    pub echo: bool,
    /// Send this `session.created` once video has arrived (the real
    /// server's gate) and the channel is open.
    pub session_created: Option<Value>,
    /// Messages for the client, sent as soon as the channel is open.
    pub pushed: Arc<Mutex<Vec<String>>>,
    /// A scripted conversation ([`super::Script`]).
    pub driver: Option<Driver>,
    /// Go silent as soon as ICE is connected: the client's ICE completes,
    /// its DTLS handshake never does.
    pub deaf_after_ice: bool,
    /// The model's voice: sent to the client in order, 20 ms apart, with
    /// RTP times 960 apart.
    pub audio_out: AudioOut,
    /// Data-channel messages paced like the audio: one goes with each audio packet sent.
    pub text_out: TextOut,
    /// Binary messages sent once the channel is open.
    pub binary_out: BinaryOut,
}

/// One received audio packet.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioSeen {
    /// The RTP sequence number (extended).
    pub seq: u64,
    /// The RTP timestamp (48 kHz).
    pub rtp_time: u64,
    /// The Opus payload's length.
    pub len: usize,
    /// When it arrived, since the peer started.
    pub at: Duration,
}

/// One received video frame.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VideoSeen {
    /// The RTP timestamp (90 kHz).
    pub rtp_time: u64,
    /// The capture time in NTP milliseconds from the STIME SEI, if the
    /// frame has one.
    pub stime: Option<u64>,
    /// Whether the frame holds an IDR slice.
    pub idr: bool,
}

/// What the fake server saw.
#[derive(Debug, Default, Clone)]
#[allow(clippy::struct_excessive_bools)] // independent milestones a test polls for, not a state machine
pub struct Seen {
    pub channel_open: bool,
    pub texts: Vec<String>,
    /// For each of `texts`, the time since the peer started.
    pub text_at: Vec<Duration>,
    pub binaries: Vec<Vec<u8>>,
    /// For each of `texts`, how many of `binaries` had come before it.
    pub binaries_before_text: Vec<usize>,
    pub video_frames: u64,
    /// The first [`MAX_FRAMES`] frames.
    pub frames: Vec<VideoSeen>,
    /// The STIME of the newest frame that carried one (not capped like `frames`).
    pub newest_stime: Option<u64>,
    /// The STIME of the newest frame a later one (with an STIME) has followed. A client's lane
    /// sends a frame, then tells its loop of the frame's capture mark, then sends the next frame:
    /// once the next one is here, the loop has this frame's mark before any command stamped with
    /// it can reach the client. The newest frame's mark can still be on its way (on a loaded
    /// machine the lane can wait tens of milliseconds between the two), and the client refuses a
    /// command stamped with it as `stale_context`.
    pub settled_stime: Option<u64>,
    /// The capture time each [`Step::SendFresh`](super::Step::SendFresh) or
    /// [`Step::SendStampedBeforeClient`](super::Step::SendStampedBeforeClient) batch was stamped with.
    pub stamped: Vec<u64>,
    /// `newest_stime` when `session.created` went.
    pub created_stime: Option<u64>,
    /// How many binary frames had come when [`Step::RefuseHistory`](super::Step::RefuseHistory)
    /// asked for the history.
    pub history_asked: Option<usize>,
    /// NAL unit types of each keyframe (one with an IDR) as received.
    pub keyframe_nal_types: Vec<Vec<u8>>,
    pub audio_packets: u64,
    /// The first [`MAX_AUDIO`] audio packets.
    pub audio: Vec<AudioSeen>,
    /// Audio packets the fake server sent the client.
    pub audio_sent: u64,
    /// [`PeerScript::text_out`] messages queued on the channel for the client.
    pub texts_sent: u64,
    /// UDP datagrams handed to the socket for the client (counted before the send), and of
    /// those the ones the socket refused: `datagrams_sent - datagrams_send_failed` is never
    /// below what left.
    pub datagrams_sent: u64,
    pub datagrams_send_failed: u64,
    pub created_sent: bool,
    /// The peer's ICE connected.
    pub ice_up: bool,
    pub ended: Option<String>,
    /// Why the script stopped early (an `AwaitClient` that timed out).
    pub script_error: Option<String>,
    /// Every step of the script was played.
    pub script_finished: bool,
}

pub struct Peer {
    pub answer: String,
    pub seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Peer {
    /// Answers `offer` on 127.0.0.1 and runs the call on its own thread.
    #[must_use]
    pub fn answer(offer: &str, script: PeerScript) -> Peer {
        Peer::answer_into(offer, script, Arc::new(Mutex::new(Seen::default())))
    }

    /// As [`Peer::answer`], recording into `seen`.
    #[must_use]
    pub fn answer_into(offer: &str, script: PeerScript, seen: Arc<Mutex<Seen>>) -> Peer {
        let socket = bind_udp(SocketAddr::from((Ipv4Addr::LOCALHOST, 0))).unwrap();
        let local = socket.local_addr().unwrap();
        let mut rtc =
            RtcConfig::new().set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags())).set_ice_lite(true).build(Instant::now());
        rtc.add_local_candidate(Candidate::host(local, "udp").unwrap());
        let offer = SdpOffer::from_sdp_string(offer).unwrap();
        let answer = rtc.sdp_api().accept_offer(offer).unwrap().to_sdp_string();
        // The server's side of the negotiated channel (id 0).
        let channel = rtc.direct_api().create_data_channel(ChannelConfig { negotiated: Some(0), ..ChannelConfig::default() });
        let stop = Arc::new(AtomicBool::new(false));
        let mut call = Call::new(rtc, socket, local, channel, script, Arc::clone(&seen), Arc::clone(&stop));
        let thread = std::thread::spawn(move || call.run());
        Peer { answer, seen, stop, thread: Some(thread) }
    }

    #[must_use]
    pub fn seen(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }

    /// Waits up to `limit` for `done` to hold of what the peer saw.
    #[allow(clippy::must_use_candidate)]
    pub fn wait_for(&self, limit: Duration, done: impl Fn(&Seen) -> bool) -> Seen {
        let deadline = Instant::now() + limit;
        loop {
            let seen = self.seen();
            if done(&seen) || Instant::now() >= deadline {
                return seen;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
    }
}

impl Drop for Peer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

struct Call {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    channel: ChannelId,
    script: PeerScript,
    seen: Arc<Mutex<Seen>>,
    stop: Arc<AtomicBool>,
    outbox: Vec<String>,
    video_mid: Option<Mid>,
    audio_mid: Option<Mid>,
    started: Instant,
    /// When the next queued audio packet is due, and its RTP time.
    audio_due: Option<Instant>,
    audio_rtp: u64,
}

impl Call {
    fn new(
        rtc: Rtc,
        socket: UdpSocket,
        local: SocketAddr,
        channel: ChannelId,
        script: PeerScript,
        seen: Arc<Mutex<Seen>>,
        stop: Arc<AtomicBool>,
    ) -> Call {
        Call {
            rtc,
            socket,
            local,
            channel,
            script,
            seen,
            stop,
            outbox: Vec::new(),
            video_mid: None,
            audio_mid: None,
            started: Instant::now(),
            audio_due: None,
            audio_rtp: 0,
        }
    }

    fn end(&self, why: &str) {
        self.seen.lock().unwrap().ended = Some(why.to_owned());
    }

    fn run(&mut self) {
        let mut buf = vec![0u8; 2000];
        loop {
            if self.stop.load(Ordering::Relaxed) || self.started.elapsed() > LIFETIME {
                self.rtc.disconnect();
                self.end("stopped");
                break;
            }
            self.drive_script();
            self.send_audio();
            if let Some(mut ch) = self.rtc.channel(self.channel) {
                self.outbox.retain(|m| !ch.write(false, m.as_bytes()).unwrap_or(false));
                let mut binary = self.script.binary_out.lock().unwrap();
                while binary.front().is_some_and(|bytes| ch.write(true, bytes).unwrap_or(false)) {
                    binary.pop_front();
                }
            }
            let Some(timeout) = self.poll() else { return };
            if self.seen.lock().unwrap().ended.is_some() {
                break;
            }
            if self.script.deaf_after_ice && self.seen.lock().unwrap().ice_up {
                // Real-time silence, not a wait for state.
                std::thread::sleep(Duration::from_millis(5));
                continue;
            }
            if !self.receive(timeout, &mut buf) {
                break;
            }
        }
        // Drain what is left (the DTLS close).
        while let Ok(Output::Transmit(t)) = self.rtc.poll_output() {
            self.transmit(&t);
        }
    }

    /// The gated `session.created`, pushed messages and the scripted steps.
    fn drive_script(&mut self) {
        self.outbox.append(&mut self.script.pushed.lock().unwrap());
        let mut s = self.seen.lock().unwrap();
        if let Some(created) = &self.script.session_created
            && s.channel_open
            && s.video_frames > 0
            && !s.created_sent
        {
            self.outbox.push(created.to_string());
            s.created_sent = true;
            s.created_stime = s.newest_stime;
        }
        if let Some(driver) = &mut self.script.driver {
            driver.tick(&mut s, &mut self.outbox);
        }
    }

    /// Sends the next queued audio packet when it is due (once connected).
    fn send_audio(&mut self) {
        let Some(mid) = self.audio_mid else { return };
        let now = Instant::now();
        if !self.rtc.is_connected() || self.audio_due.is_some_and(|due| now < due) {
            return;
        }
        let Some(opus) = self.script.audio_out.lock().unwrap().pop_front() else {
            // Nothing queued: the next packet goes as soon as one is.
            self.audio_due = None;
            return;
        };
        let Some(writer) = self.rtc.writer(mid) else { return };
        let Some(pt) = writer.payload_params().find(|p| p.spec().codec == Codec::Opus).map(str0m::format::PayloadParams::pt) else {
            return;
        };
        if writer.write(pt, now, MediaTime::new(self.audio_rtp, Frequency::FORTY_EIGHT_KHZ), opus).is_ok() {
            self.seen.lock().unwrap().audio_sent += 1;
        }
        if let Some(text) = self.script.text_out.lock().unwrap().pop_front() {
            self.outbox.push(text);
            self.seen.lock().unwrap().texts_sent += 1;
        }
        self.audio_rtp += AUDIO_STEP;
        self.audio_due = Some(self.audio_due.unwrap_or(now) + AUDIO_EVERY);
    }

    /// Handles rtc output until it wants a timeout; `None` if rtc failed.
    fn poll(&mut self) -> Option<Instant> {
        loop {
            match self.rtc.poll_output() {
                Ok(Output::Timeout(t)) => return Some(t),
                Ok(Output::Transmit(t)) => self.transmit(&t),
                Ok(Output::Event(e)) => self.on_event(e),
                Err(e) => {
                    self.end(&format!("rtc: {e}"));
                    return None;
                }
            }
        }
    }

    /// Sends one datagram, counted.
    fn transmit(&self, t: &Transmit) {
        self.seen.lock().unwrap().datagrams_sent += 1;
        if self.socket.send_to(&t.contents, t.destination).is_err() {
            self.seen.lock().unwrap().datagrams_send_failed += 1;
        }
    }

    fn on_event(&mut self, event: Event) {
        let mut s = self.seen.lock().unwrap();
        match event {
            Event::ChannelOpen(id, _) if id == self.channel => s.channel_open = true,
            Event::ChannelData(d) if d.binary => s.binaries.push(d.data),
            Event::ChannelData(d) => {
                let text = String::from_utf8_lossy(&d.data).into_owned();
                if self.script.echo {
                    self.outbox.push(format!("echo:{text}"));
                }
                if text.contains("\"session.close\"") {
                    self.outbox.push(json!({"type": "session.closed", "reason": "client_closed"}).to_string());
                }
                s.text_at.push(self.started.elapsed());
                let before = s.binaries.len();
                s.binaries_before_text.push(before);
                s.texts.push(text);
            }
            Event::IceConnectionStateChange(IceConnectionState::Connected | IceConnectionState::Completed) => s.ice_up = true,
            Event::MediaAdded(m) if m.kind == MediaKind::Video => self.video_mid = Some(m.mid),
            Event::MediaAdded(m) if m.kind == MediaKind::Audio => self.audio_mid = Some(m.mid),
            Event::MediaData(d) if Some(d.mid) == self.video_mid => {
                let types = nal::nal_types(&d.data);
                let idr = types.contains(&5);
                if idr && s.keyframe_nal_types.len() < 64 {
                    s.keyframe_nal_types.push(types);
                }
                let stime = nal::stime_ntp_ms(&d.data);
                if stime.is_some() && stime != s.newest_stime {
                    s.settled_stime = s.newest_stime;
                    s.newest_stime = stime;
                }
                if s.frames.len() < MAX_FRAMES {
                    s.frames.push(VideoSeen { rtp_time: d.time.numer(), stime, idr });
                }
                s.video_frames += 1;
            }
            Event::MediaData(d) if Some(d.mid) == self.audio_mid => {
                if s.audio.len() < MAX_AUDIO {
                    let seq = **d.seq_range.start();
                    s.audio.push(AudioSeen { seq, rtp_time: d.time.numer(), len: d.data.len(), at: self.started.elapsed() });
                }
                s.audio_packets += 1;
            }
            // DTLS close_notify, or the SCTP shutdown before it: either
            // means the client closed.
            Event::Closed | Event::ChannelClose(_) => s.ended = Some("closed by the client".into()),
            _ => {}
        }
    }

    /// Reads one datagram (or, with none waiting, paces a moment) and feeds rtc; false to end.
    ///
    /// The socket is non-blocking: on Windows a `recv_from` whose read timeout fires can lose a
    /// datagram that arrives at that moment (about one packet in 150 here), which a timed read on
    /// every turn would hit.
    fn receive(&mut self, timeout: Instant, buf: &mut [u8]) -> bool {
        let input = if let Ok((n, source)) = self.socket.recv_from(buf) {
            let Ok(contents) = buf[..n].try_into() else { return true };
            Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: self.local, contents })
        } else {
            // Real-time pacing while nothing has arrived, not a wait for state.
            std::thread::sleep(timeout.saturating_duration_since(Instant::now()).clamp(Duration::from_micros(200), PACE));
            Input::Timeout(Instant::now())
        };
        if self.rtc.handle_input(input).is_err() {
            self.end("handle_input failed");
            return false;
        }
        true
    }
}

/// The longest the fake sleeps when no datagram is waiting.
const PACE: Duration = Duration::from_millis(1);

/// The fake's receive buffer: the link's own (`str0m_transport::RECEIVE_BUFFER`), so a burst of
/// video and audio is not lost in the fake's socket while its thread is busy.
const RECEIVE_BUFFER: usize = 4 << 20;

/// A non-blocking UDP socket with a larger receive buffer, which std cannot set (as the link binds
/// its own).
fn bind_udp(address: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(socket2::Domain::for_address(address), socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    socket.set_recv_buffer_size(RECEIVE_BUFFER)?;
    socket.set_nonblocking(true)?;
    socket.bind(&address.into())?;
    Ok(socket.into())
}
