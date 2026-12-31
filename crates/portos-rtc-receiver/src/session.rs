//! One WebRTC session: the answer to an offer, then a thread that owns the
//! UDP socket and the str0m state machine until the session ends.

use std::io::ErrorKind;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, Sender};
use std::thread;
use std::time::{Duration, Instant};

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};
use str0m::change::SdpOffer;
use str0m::format::{Codec, PayloadParams};
use str0m::media::{Frequency, KeyframeRequestKind, MediaKind, MediaTime, Mid};
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

use crate::audio::{self, Audio};
use crate::video::{Decoder, FrameSink};
use crate::{AudioSetup, DEFAULT_SESSION_SECONDS, MAX_SESSION_SECONDS, Stats, invalid};

/// How long the caller has to complete ICE and DTLS after the answer.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(30);
/// How long the picture may go without a new frame (before the first, or
/// after the camera switches to a recording the decoder cannot pick up
/// mid-way) before the caller is asked for a keyframe, and how often.
const KEYFRAME_RETRY: Duration = Duration::from_secs(1);
/// The longest either session thread waits before it looks at the stop
/// flag and the window again.
const PUMP_INTERVAL: Duration = Duration::from_millis(15);

/// A parsed `initiate-session-with-offer` body.
#[derive(Debug, Clone)]
pub struct Offer {
    pub session_id: String,
    pub sdp: String,
    pub duration: Duration,
}

impl Offer {
    /// Reads the body, applying the schema's defaults and limits.
    pub fn from_body(body: &Value) -> Result<Self, RpcError> {
        let session_id = body.get("sessionId").and_then(Value::as_str).filter(|s| !s.is_empty());
        let session_id = session_id.ok_or_else(|| invalid("SESSION_ID_REQUIRED", "sessionId is required"))?.to_owned();
        let offer = body.get("offer").ok_or_else(|| invalid("OFFER_REQUIRED", "offer is required"))?;
        if offer.get("format").and_then(Value::as_str).unwrap_or("SDP") != "SDP" {
            return Err(invalid("OFFER_FORMAT", "offer.format must be SDP"));
        }
        let sdp = offer.get("value").and_then(Value::as_str).filter(|s| !s.is_empty());
        let sdp = sdp.ok_or_else(|| invalid("OFFER_REQUIRED", "offer.value must be the SDP offer"))?.to_owned();
        match body.get("sessionMode").and_then(Value::as_str) {
            None | Some("SINGLE_PEER") => {}
            Some(other) => {
                return Err(RpcError::new(
                    error_codes::UNSUPPORTED,
                    format!("sessionMode {other} is not supported; this endpoint takes SINGLE_PEER only"),
                )
                .with_data("type", json!("UNSUPPORTED"))
                .with_data("reason", json!("SESSION_MODE_UNSUPPORTED")));
            }
        }
        let seconds = match body.get("sessionDuration") {
            None | Some(Value::Null) => DEFAULT_SESSION_SECONDS,
            Some(v) => match v.as_u64() {
                Some(n @ 1..=MAX_SESSION_SECONDS) => n,
                _ => {
                    return Err(invalid(
                        "SESSION_DURATION",
                        format!("sessionDuration must be a whole number of seconds from 1 to {MAX_SESSION_SECONDS}"),
                    ));
                }
            },
        };
        Ok(Self { session_id, sdp, duration: Duration::from_secs(seconds) })
    }
}

/// Why a session ended.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum SessionEnd {
    /// `sessionDuration` ran out.
    Expired,
    /// `disconnect-session` or the plugin stopping.
    Requested,
    /// The caller went away (ICE disconnected).
    PeerGone,
    /// Someone closed the video window.
    WindowClosed,
    /// The session failed; the text says how.
    Failed(String),
}

/// The address of the interface with the default route. `connect` on a UDP
/// socket only picks a route: nothing is sent.
fn default_route_address() -> Option<IpAddr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?;
    probe.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

fn unavailable(reason: &str, message: impl Into<String>) -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, message).with_data("type", json!("UNAVAILABLE")).with_data("reason", json!(reason))
}

/// How a session uses this computer, from the instance's settings.
#[derive(Debug, Clone, Default)]
pub struct Options {
    /// The address offered as the ICE host candidate; `None`: the default route's.
    pub host: Option<IpAddr>,
    /// Debugging: the received H.264 (Annex B) goes to this path with
    /// `.h264` added, the audio to `.received.wav` and `.microphone.wav`.
    pub dump: Option<std::path::PathBuf>,
    /// The speaker and the microphone.
    pub audio: AudioSetup,
}

/// Answers `offer` and starts the session. Returns the SDP answer, which
/// carries this side's one host candidate.
///
/// A session is two threads. The network thread owns the UDP socket and the
/// str0m state machine and never blocks on anything else, so packet bursts
/// (a keyframe is dozens of packets) are read as they come. The video thread
/// writes the debug dump, decodes and draws: `make_sink` runs there, since
/// a window belongs to the thread that made it. `on_end` runs once both
/// are done. Audio is handled on the network thread (see [`Audio`]).
pub fn accept_offer(
    offer: &Offer,
    options: Options,
    stop: Arc<AtomicBool>,
    stats: Arc<Stats>,
    make_sink: Box<dyn FnOnce() -> Box<dyn FrameSink> + Send>,
    on_end: impl FnOnce(SessionEnd) + Send + 'static,
) -> Result<String, RpcError> {
    let Options { host, dump, audio } = options;
    let ip = host
        .or_else(default_route_address)
        .ok_or_else(|| unavailable("NO_NETWORK", "this computer has no network address to receive on"))?;
    let socket = bind_udp(SocketAddr::new(ip, 0)).map_err(|e| unavailable("SOCKET", format!("cannot open a UDP socket on {ip}: {e}")))?;
    let local = socket.local_addr().map_err(|e| RpcError::internal(format!("UDP socket address: {e}")))?;

    let mut rtc = RtcConfig::new()
        .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
        .clear_codecs()
        .enable_h264(true)
        .enable_opus(true, false)
        .build(Instant::now());
    let candidate = Candidate::host(local, "udp").map_err(|e| RpcError::internal(format!("host candidate {local}: {e}")))?;
    let _ = rtc.add_local_candidate(candidate);
    let sdp = SdpOffer::from_sdp_string(&offer.sdp).map_err(|e| invalid("OFFER_INVALID", format!("the offer is not valid SDP: {e}")))?;
    let answer = rtc.sdp_api().accept_offer(sdp).map_err(|e| invalid("OFFER_REJECTED", format!("cannot answer the offer: {e}")))?;
    let answer = answer.to_sdp_string();

    let deadline = Instant::now() + offer.duration;
    let shared = Arc::new(VideoShared { started: Instant::now(), last_picture_ms: AtomicU64::new(0), closed: AtomicBool::new(false) });
    let (frames, received) = mpsc::channel::<Arc<[u8]>>();
    let video_shared = Arc::clone(&shared);
    let video_stats = Arc::clone(&stats);
    let video_dump = dump.as_ref().map(|base| base.with_extension("h264"));
    let video = thread::Builder::new()
        .name(format!("rtc-video-{}", offer.session_id))
        .spawn(move || show_video(&received, make_sink(), video_dump.as_deref(), &video_shared, &video_stats))
        .map_err(|e| RpcError::internal(format!("start the video thread: {e}")))?;
    thread::Builder::new()
        .name(format!("rtc-session-{}", offer.session_id))
        .spawn(move || {
            let mut audio = Audio::open(&audio, dump.as_deref(), stats);
            let end = run(&mut rtc, &socket, deadline, &stop, &shared, &frames, &mut audio);
            drop(audio);
            if end != SessionEnd::PeerGone {
                rtc.disconnect();
                flush(&mut rtc, &socket);
            }
            // Closing the channel ends the video thread, which closes the window.
            drop(frames);
            let _ = video.join();
            on_end(end);
        })
        .map_err(|e| RpcError::internal(format!("start the session thread: {e}")))?;
    Ok(answer)
}

/// The receive buffer the session socket asks for: room for several
/// keyframes, which arrive as a burst of packets.
const RECEIVE_BUFFER: usize = 4 << 20;

fn bind_udp(address: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(socket2::Domain::for_address(address), socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Best effort: the system may cap it, and the default still works.
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    socket.bind(&address.into())?;
    Ok(socket.into())
}

/// Sends what str0m still has queued (the DTLS close after `disconnect`).
fn flush(rtc: &mut Rtc, socket: &UdpSocket) {
    while let Ok(out) = rtc.poll_output() {
        match out {
            Output::Transmit(t) => {
                let _ = socket.send_to(&t.contents, t.destination);
            }
            Output::Event(_) => {}
            Output::Timeout(_) => break,
        }
    }
}

/// What the two threads of a session tell each other besides the frames.
struct VideoShared {
    started: Instant,
    /// When the last picture was shown, in milliseconds after `started`; 0: none yet.
    last_picture_ms: AtomicU64,
    /// The window was closed.
    closed: AtomicBool,
}

impl VideoShared {
    fn picture_shown(&self) {
        let ms = u64::try_from(self.started.elapsed().as_millis()).unwrap_or(u64::MAX).max(1);
        self.last_picture_ms.store(ms, Ordering::Relaxed);
    }

    fn last_picture(&self) -> Option<Instant> {
        match self.last_picture_ms.load(Ordering::Relaxed) {
            0 => None,
            ms => Some(self.started + Duration::from_millis(ms)),
        }
    }
}

/// The video thread: dumps, decodes and shows each access unit until the
/// network thread closes the channel or the window is closed.
fn show_video(
    frames: &Receiver<Arc<[u8]>>,
    mut sink: Box<dyn FrameSink>,
    dump: Option<&std::path::Path>,
    shared: &VideoShared,
    stats: &Stats,
) {
    let mut dump = dump.and_then(|path| {
        if let Some(dir) = path.parent() {
            let _ = std::fs::create_dir_all(dir);
        }
        std::fs::File::create(path).map_err(|e| eprintln!("rtc-receiver: cannot write {}: {e}", path.display())).ok()
    });
    let mut decoder: Option<Decoder> = None;
    loop {
        if !sink.pump() {
            shared.closed.store(true, Ordering::Relaxed);
            return;
        }
        let frame = match frames.recv_timeout(PUMP_INTERVAL) {
            Ok(frame) => frame,
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => return,
        };
        if let Some(file) = dump.as_mut() {
            use std::io::Write as _;
            let _ = file.write_all(&frame);
        }
        if decoder.is_none() {
            match Decoder::new() {
                Ok(d) => decoder = Some(d),
                Err(e) => {
                    eprintln!("rtc-receiver: {e}");
                    shared.closed.store(true, Ordering::Relaxed);
                    return;
                }
            }
        }
        if let Some(d) = decoder.as_mut() {
            match d.decode(&frame) {
                Ok(Some(picture)) => {
                    shared.picture_shown();
                    stats.frames_decoded.fetch_add(1, Ordering::Relaxed);
                    sink.show(picture.width, picture.height, picture.pixels);
                }
                Ok(None) => {}
                // A broken frame is not the end of the session: start a fresh
                // decoder, which picks up at the next keyframe.
                Err(e) => {
                    eprintln!("rtc-receiver: decode: {e}");
                    decoder = None;
                }
            }
        }
    }
}

/// Asks the caller for a keyframe while no picture has shown for a while
/// (before the first, or after the camera switched recordings), so the
/// window does not wait for the camera's next scheduled one.
fn want_keyframe(rtc: &mut Rtc, mid: Mid, shared: &VideoShared, last_request: &mut Option<Instant>, now: Instant) {
    let recent = |t: Option<Instant>| t.is_some_and(|t| now.duration_since(t) < KEYFRAME_RETRY);
    if recent(shared.last_picture()) || recent(*last_request) {
        return;
    }
    if let Some(mut writer) = rtc.writer(mid)
        && writer.request_keyframe(None, KeyframeRequestKind::Pli).is_ok()
    {
        *last_request = Some(now);
    }
}

/// Sends what the microphone has ready on the audio stream. False once the
/// stream will take nothing (the caller does not receive audio).
fn send_audio(rtc: &mut Rtc, mid: Mid, audio: &mut Audio, sent: &mut u64) -> bool {
    while let Some(packet) = audio.next_packet() {
        let Some(writer) = rtc.writer(mid) else { return false };
        let Some(pt) = writer.payload_params().find(|p| p.spec().codec == Codec::Opus).map(PayloadParams::pt) else { return false };
        let time = MediaTime::new(*sent, Frequency::FORTY_EIGHT_KHZ);
        if let Err(e) = writer.write(pt, Instant::now(), time, packet) {
            eprintln!("rtc-receiver: microphone not sent: {e}");
            return false;
        }
        *sent += audio::FRAME as u64;
    }
    true
}

/// The network thread: socket and str0m until the session ends.
fn run(
    rtc: &mut Rtc,
    socket: &UdpSocket,
    deadline: Instant,
    stop: &AtomicBool,
    shared: &VideoShared,
    frames: &Sender<Arc<[u8]>>,
    audio: &mut Audio,
) -> SessionEnd {
    let started = Instant::now();
    let mut connected = false;
    let mut video_mid: Option<Mid> = None;
    let mut audio_mid: Option<Mid> = None;
    let mut sending_audio = true;
    let mut audio_sent: u64 = 0;
    let mut last_keyframe_request: Option<Instant> = None;
    let mut buf = vec![0u8; 2000];
    let Ok(local) = socket.local_addr() else { return SessionEnd::Failed("UDP socket has no address".into()) };
    loop {
        let now = Instant::now();
        if stop.load(Ordering::Relaxed) {
            return SessionEnd::Requested;
        }
        if now >= deadline {
            return SessionEnd::Expired;
        }
        if !connected && now.duration_since(started) > CONNECT_TIMEOUT {
            return SessionEnd::Failed("the caller did not connect in time".into());
        }
        if shared.closed.load(Ordering::Relaxed) {
            return SessionEnd::WindowClosed;
        }
        if let (true, Some(mid)) = (connected, video_mid) {
            want_keyframe(rtc, mid, shared, &mut last_keyframe_request, now);
        }
        match (connected && sending_audio, audio_mid) {
            (true, Some(mid)) => sending_audio = send_audio(rtc, mid, audio, &mut audio_sent),
            _ => audio.discard_captured(),
        }

        // Drain everything str0m has to say before waiting for input.
        let timeout = loop {
            match rtc.poll_output() {
                Err(e) => return SessionEnd::Failed(format!("rtc: {e}")),
                Ok(Output::Timeout(t)) => break t,
                Ok(Output::Transmit(t)) => {
                    let _ = socket.send_to(&t.contents, t.destination);
                }
                Ok(Output::Event(event)) => match event {
                    Event::Connected => connected = true,
                    Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return SessionEnd::PeerGone,
                    Event::MediaAdded(m) if m.kind == MediaKind::Video => video_mid = Some(m.mid),
                    Event::MediaAdded(m) if m.kind == MediaKind::Audio => audio_mid = Some(m.mid),
                    Event::MediaData(data) if Some(data.mid) == audio_mid => audio.play(&data.data),
                    Event::MediaData(data) if Some(data.mid) == video_mid => {
                        // The video thread is gone only once the window closed,
                        // which the check above turns into the session's end.
                        let _ = frames.send(data.data);
                    }
                    _ => {}
                },
            }
        };

        let wait = timeout.saturating_duration_since(Instant::now()).min(PUMP_INTERVAL).max(Duration::from_millis(1));
        let input = match skydive_udp::recv_from(socket, &mut buf, wait) {
            Ok((n, source)) => match buf[..n].try_into() {
                Ok(contents) => Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: local, contents }),
                Err(_) => continue, // not STUN, DTLS or RTP: ignore it
            },
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset) => {
                Input::Timeout(Instant::now())
            }
            Err(e) => return SessionEnd::Failed(format!("UDP receive: {e}")),
        };
        if let Err(e) = rtc.handle_input(input) {
            return SessionEnd::Failed(format!("rtc: {e}"));
        }
    }
}
