//! The owner and a run far away: one WebRTC session through a TURN relay (design 5.4).
//!
//! `skydive-roborock join <vm>` on the owner's desktop is the [`Joiner`]: it offers to receive the
//! panel's picture and to send this computer's microphone. `skydive-roborock answer`, started by
//! `join` over SSH next to the robot's run (`docker exec -i <container> skydive-roborock ...
//! answer`), is the [`Answerer`]: it answers, sends the panel the model sees and hands the owner's
//! voice to the mixer's `owner` source. The offer and the answer are one line each on the SSH pipe
//! ([`offer_line`], [`answer_line`]); media never goes through SSH.
//!
//! Both sides dial out to the relay and offer only their relayed address ([`TurnPath`]), so the
//! container keeps "outbound only" and needs no open port. The relay's credentials come from a
//! file ([`TurnCredentials::load`]), never an argument, an environment value or a log line; the
//! signalling lines carry SDP (codecs, the session's ICE and DTLS values, relayed addresses), never
//! a token or the relay's password.

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use skydive_rtc::{AudioChunk, PacketPath, RtcError, Streamer, StreamerSession, VideoFrame, Viewer, ViewerOptions, ViewerSession};
use skydive_turn::{TurnError, TurnSocket};
use str0m::Candidate;

use crate::exit::Failure;

/// How long the relay has to grant an allocation or a permission.
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long each side waits for the other's line, and for media to connect after the swap.
pub const SWAP_TIMEOUT: Duration = Duration::from_secs(30);
/// A connected session that has heard nothing from the far side for this long is lost: `answer`
/// stops its run (the robot stops, remote control goes off) and `join` ends (`RELAY_LOST`). Media
/// and WebRTC's own checks flow several times a second while the session is up.
pub const LOST_AFTER: Duration = Duration::from_secs(10);
/// The format of the signalling lines; a line of another version is refused.
const LINE_VERSION: u64 = 1;

/// The relay's long-term credentials, read from a file: `{"username": "...", "password": "..."}`.
#[derive(Clone, PartialEq, Eq)]
pub struct TurnCredentials {
    pub username: String,
    pub password: String,
}

impl std::fmt::Debug for TurnCredentials {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnCredentials").field("username", &"<hidden>").field("password", &"<hidden>").finish()
    }
}

impl TurnCredentials {
    /// Reads the credentials file.
    ///
    /// # Errors
    /// The file cannot be read (`TURN_CREDENTIALS_UNREADABLE`), or is not a JSON object with a
    /// non-empty `username` and `password` (`TURN_CREDENTIALS_INVALID`; the message never quotes
    /// the file).
    pub fn load(path: &Path) -> Result<TurnCredentials, Failure> {
        let text = std::fs::read_to_string(path).map_err(|e| {
            Failure::invalid_config("TURN_CREDENTIALS_UNREADABLE", format!("cannot read the TURN credentials file {}: {e}", path.display()))
        })?;
        TurnCredentials::parse(&text).map_err(|why| {
            Failure::invalid_config("TURN_CREDENTIALS_INVALID", format!("the TURN credentials file {}: {why}", path.display()))
        })
    }

    /// Parses the file's text. The error names what is missing, never a value.
    ///
    /// # Errors
    /// Not JSON, or no non-empty `username` and `password` strings.
    pub fn parse(text: &str) -> Result<TurnCredentials, String> {
        let value: Value = serde_json::from_str(text).map_err(|_| "not a JSON object".to_owned())?;
        let field = |name: &str| {
            value
                .get(name)
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(str::to_owned)
                .ok_or_else(|| format!("no \"{name}\" in it"))
        };
        Ok(TurnCredentials { username: field("username")?, password: field("password")? })
    }
}

/// What carries a peer's side of the session to the relay. Between the relay and the other peer it
/// is UDP either way.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum RelayTransport {
    #[default]
    Udp,
    /// For a relay, or a network on the way to it, that takes no UDP.
    Tcp,
}

/// Where the relay is and how to sign in to it.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub server: SocketAddr,
    pub transport: RelayTransport,
    pub credentials: TurnCredentials,
}

/// A packet path through a TURN allocation: the only ICE candidate is the relayed address, so
/// every datagram goes through the relay.
pub struct TurnPath {
    socket: Arc<TurnSocket>,
    heard: Arc<Heard>,
}

/// When a datagram from the far side last came through the relay.
struct Heard {
    since: Instant,
    /// Milliseconds after `since`.
    last_ms: AtomicU64,
}

impl Heard {
    fn new() -> Arc<Heard> {
        Arc::new(Heard { since: Instant::now(), last_ms: AtomicU64::new(0) })
    }

    fn touch(&self) {
        let ms = u64::try_from(self.since.elapsed().as_millis()).unwrap_or(u64::MAX);
        self.last_ms.store(ms, Ordering::Relaxed);
    }

    fn quiet(&self) -> Duration {
        self.since.elapsed().saturating_sub(Duration::from_millis(self.last_ms.load(Ordering::Relaxed)))
    }
}

/// How a session through the relay is doing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Link {
    /// Not connected yet.
    Connecting,
    /// Connected, and the far side was heard within [`LOST_AFTER`].
    Up,
    /// Connected once, then nothing from the far side for [`LOST_AFTER`] (the network or the relay
    /// went away, or the session ended).
    Lost,
}

fn link(connected: bool, seen: &AtomicBool, heard: &Heard, lost_after: Duration) -> Link {
    if connected {
        seen.store(true, Ordering::Relaxed);
    }
    if !seen.load(Ordering::Relaxed) {
        Link::Connecting
    } else if heard.quiet() >= lost_after {
        Link::Lost
    } else {
        Link::Up
    }
}

/// The most addresses of one SDP that are asked for ahead: each can take the relay's whole time
/// limit, and an SDP may name any number.
const PERMITTED: usize = 8;

impl TurnPath {
    /// Allocates a relayed address on `relay`. A local UDP socket is on the default route (on
    /// 127.0.0.1 for a relay on this computer, as in tests).
    ///
    /// # Errors
    /// No socket, or the relay refused or did not answer.
    pub fn allocate(relay: &RelayConfig) -> Result<TurnPath, TurnError> {
        let c = &relay.credentials;
        if relay.transport == RelayTransport::Tcp {
            let socket = TurnSocket::allocate_tcp(relay.server, c.username.clone(), c.password.clone(), RELAY_TIMEOUT)?;
            return Ok(TurnPath { socket: Arc::new(socket), heard: Heard::new() });
        }
        let host = if relay.server.ip().is_loopback() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            skydive_rtc::stun::default_route_addr().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        };
        let local = UdpSocket::bind(SocketAddr::new(host, 0))?;
        let socket = TurnSocket::allocate(local, relay.server, c.username.clone(), c.password.clone(), RELAY_TIMEOUT)?;
        Ok(TurnPath { socket: Arc::new(socket), heard: Heard::new() })
    }

    /// The relayed address peers send to.
    #[must_use]
    pub fn relayed_addr(&self) -> SocketAddr {
        self.socket.relayed_addr()
    }

    /// Installs a permission for the addresses the far side's SDP offers, so its first checks are
    /// not dropped by the relay. Best effort: a refused one, or one past [`PERMITTED`], is left to
    /// the first send.
    pub fn permit(&self, remote_sdp: &str) {
        for ip in candidate_ips(remote_sdp).into_iter().take(PERMITTED) {
            if let Err(e) = self.socket.add_peer(ip) {
                tracing::debug!("relay: no permission for a far candidate yet: {e}");
            }
        }
    }

    fn handle(&self) -> TurnPath {
        TurnPath { socket: Arc::clone(&self.socket), heard: Arc::clone(&self.heard) }
    }
}

impl PacketPath for TurnPath {
    fn candidates(&self) -> Vec<Candidate> {
        match Candidate::relayed(self.socket.relayed_addr(), self.socket.local_addr(), "udp") {
            Ok(c) => vec![c],
            Err(e) => {
                tracing::warn!("relay: no relayed candidate: {e}");
                Vec::new()
            }
        }
    }

    fn send(&mut self, _from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        match self.socket.send_to(data, to) {
            Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {
                self.socket.add_peer(to.ip()).map_err(io::Error::other)?;
                self.socket.send_to(data, to)
            }
            other => other,
        }
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        let got = self.socket.recv_from(buf, timeout)?;
        if got.is_some() {
            self.heard.touch();
        }
        Ok(got.map(|(n, peer)| (peer, self.socket.relayed_addr(), n)))
    }
}

/// The addresses of the `a=candidate` lines of an SDP.
fn candidate_ips(sdp: &str) -> Vec<IpAddr> {
    let mut ips: Vec<IpAddr> = sdp
        .lines()
        .filter_map(|l| l.trim().strip_prefix("a=candidate:"))
        // foundation component transport priority address port typ ...
        .filter_map(|c| c.split_whitespace().nth(4)?.parse().ok())
        .collect();
    ips.sort_unstable();
    ips.dedup();
    ips
}

/// The offer as one line for the SSH pipe.
#[must_use]
pub fn offer_line(sdp: &str) -> String {
    json!({ "skydive": "offer", "v": LINE_VERSION, "sdp": sdp }).to_string()
}

/// The answer as one line for the SSH pipe. `hears_owner` says whether the far run hands the
/// owner's voice to its model, so `join` never says it does when it does not.
#[must_use]
pub fn answer_line(sdp: &str, hears_owner: bool) -> String {
    json!({ "skydive": "answer", "v": LINE_VERSION, "sdp": sdp, "hears_owner": hears_owner }).to_string()
}

/// What an answer line says.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Answer {
    pub sdp: String,
    /// Whether the far run's model hears the owner (`--hear` with `owner`, and a model).
    pub hears_owner: bool,
}

/// The SDP of an offer line.
///
/// # Errors
/// Not an offer line of this version; the message never quotes the line.
pub fn parse_offer(line: &str) -> Result<String, String> {
    parse_line(line, "offer")
}

/// An answer line; `None` for a line that is not one (the far side's log lines).
#[must_use]
pub fn parse_answer(line: &str) -> Option<Result<Answer, String>> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("skydive").and_then(Value::as_str) != Some("answer") {
        return None;
    }
    // Missing means no: `join` then says the model does not hear the owner.
    let hears_owner = value.get("hears_owner").and_then(Value::as_bool).unwrap_or(false);
    Some(parse_line(line, "answer").map(|sdp| Answer { sdp, hears_owner }))
}

/// The reason `answer`'s relay watch gives when the owner's side has been quiet for
/// [`LOST_AFTER`]: the saved session's end reason and the stopped line's.
pub const STOPPED_LOST: &str = "relay_lost";
/// The reason `answer`'s relay watch gives when media never connected within [`SWAP_TIMEOUT`].
pub const STOPPED_NOT_CONNECTED: &str = "relay_not_connected";

/// The last line `answer` writes when its relay watch stopped the run (`relay_lost`,
/// `relay_not_connected`), so `join` tells that reason even when the far run ends first.
#[must_use]
pub fn stopped_line(reason: &str) -> String {
    json!({ "skydive": "stopped", "v": LINE_VERSION, "reason": reason }).to_string()
}

/// The reason of a stopped line; `None` for any other line.
#[must_use]
pub fn parse_stopped(line: &str) -> Option<String> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    if value.get("skydive").and_then(Value::as_str) != Some("stopped") || value.get("v").and_then(Value::as_u64) != Some(LINE_VERSION) {
        return None;
    }
    value.get("reason").and_then(Value::as_str).map(str::to_owned)
}

fn parse_line(line: &str, kind: &str) -> Result<String, String> {
    let value: Value = serde_json::from_str(line.trim()).map_err(|_| format!("not an {kind} line"))?;
    if value.get("skydive").and_then(Value::as_str) != Some(kind) {
        return Err(format!("not an {kind} line"));
    }
    match value.get("v").and_then(Value::as_u64) {
        Some(LINE_VERSION) => {}
        Some(v) => return Err(format!("an {kind} line of format {v}; this version reads format {LINE_VERSION}")),
        None => return Err(format!("an {kind} line without a format")),
    }
    value
        .get("sdp")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_owned)
        .ok_or_else(|| format!("an {kind} line without SDP"))
}

/// Why the relayed session could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum RelayError {
    #[error("the TURN relay refused the credentials")]
    Refused,
    #[error("the TURN relay gave no allocation: {0}")]
    Unreachable(TurnError),
    #[error("{0}")]
    BadLine(String),
    #[error("{0}")]
    Rtc(RtcError),
}

impl From<TurnError> for RelayError {
    fn from(e: TurnError) -> Self {
        match e {
            TurnError::Unauthorized => RelayError::Refused,
            e => RelayError::Unreachable(e),
        }
    }
}

impl From<RtcError> for RelayError {
    fn from(e: RtcError) -> Self {
        RelayError::Rtc(e)
    }
}

impl From<RelayError> for Failure {
    fn from(e: RelayError) -> Self {
        let message = e.to_string();
        match e {
            RelayError::Refused => Failure::invalid_config("TURN_REFUSED", message),
            RelayError::Unreachable(_) => Failure::other("RELAY_UNREACHABLE", message),
            RelayError::BadLine(_) | RelayError::Rtc(RtcError::Sdp(_)) => Failure::other("RELAY_BAD_SDP", message),
            RelayError::Rtc(_) => Failure::other("RELAY_FAILED", message),
        }
    }
}

/// `join` got no answer line: the far side ended first (`code`, when known) or took too long.
#[must_use]
pub fn no_answer(code: Option<i32>) -> Failure {
    let why = match code {
        Some(c) => format!("the far side ended with exit code {c} before it answered (its lines are above)"),
        None => format!("no answer within {} s", SWAP_TIMEOUT.as_secs()),
    };
    Failure::other("RELAY_NO_ANSWER", format!("join: {why}"))
}

/// `answer` got no offer line on its standard input.
#[must_use]
pub fn no_offer(why: &str) -> Failure {
    Failure::other("RELAY_NO_OFFER", format!("answer: {why}"))
}

/// The SSH program could not be started.
#[must_use]
pub fn ssh_failed(program: &str, e: &io::Error) -> Failure {
    Failure::other("RELAY_SSH_FAILED", format!("join: cannot start {program}: {e}"))
}

/// The session connected, then the far side went quiet for [`LOST_AFTER`].
#[must_use]
pub fn lost() -> Failure {
    Failure::other(
        "RELAY_LOST",
        format!("nothing from the robot's run through the relay for {} s: the connection was lost", LOST_AFTER.as_secs()),
    )
}

/// The two sides swapped lines but media did not connect through the relay.
#[must_use]
pub fn not_connected() -> Failure {
    Failure::other("RELAY_NOT_CONNECTED", format!("no media through the relay within {} s", SWAP_TIMEOUT.as_secs()))
}

/// The robot's run on the far side ended with a failure after it answered.
#[must_use]
pub fn remote_failed(code: Option<i32>) -> Failure {
    let code = code.map_or_else(|| "no exit code (killed)".to_owned(), |c| format!("exit code {c}"));
    Failure::other("RELAY_REMOTE_FAILED", format!("the robot's run ended with {code} (its last lines are above)"))
}

/// `answer` or `join` without a relay.
#[must_use]
pub fn needs_relay(command: &str) -> Failure {
    Failure::usage(format!(
        "{command} needs a TURN relay: --turn <host:port, or turn:host:port?transport=tcp> and --turn-credentials <file> (or turn and turn_credentials in --config)"
    ))
}

/// The relay `--turn` names, and how to reach it: `host:port`, or a TURN address as a WebRTC server
/// list writes it (`turn:host:port?transport=tcp`; UDP without the `transport`). Resolved to an IPv4
/// address: the relayed session is IPv4 only for now.
///
/// # Errors
/// Neither form, or TLS (`turns:`), which is not spoken (a usage error: the flag is wrong); the name
/// does not resolve, or has no IPv4 address (`RELAY_UNREACHABLE`).
pub fn resolve(relay: &str) -> Result<(SocketAddr, RelayTransport), Failure> {
    use std::net::ToSocketAddrs as _;
    let wrong = || Failure::usage(format!("--turn {relay}: not host:port or turn:host:port?transport=tcp"));
    let (address, transport) = match relay.strip_prefix("turn:").map(|r| r.split_once('?').unwrap_or((r, "transport=udp"))) {
        None => (relay, RelayTransport::Udp),
        Some((address, "transport=udp")) => (address, RelayTransport::Udp),
        Some((address, "transport=tcp")) => (address, RelayTransport::Tcp),
        Some(_) => return Err(wrong()),
    };
    let port = address.rsplit_once(':').and_then(|(host, port)| (!host.is_empty()).then_some(port)?.parse::<u16>().ok());
    if port.is_none() || address.starts_with("turns:") {
        return Err(wrong());
    }
    let unreachable = |why: String| Failure::other("RELAY_UNREACHABLE", format!("--turn {relay}: {why}"));
    let mut addrs = address.to_socket_addrs().map_err(|e| unreachable(format!("cannot resolve it: {e}")))?;
    let server = addrs
        .find(SocketAddr::is_ipv4)
        .ok_or_else(|| unreachable("no IPv4 address (the relay is reached over IPv4 only for now)".into()))?;
    Ok((server, transport))
}

/// Whether `name` is a Docker container name (`[a-zA-Z0-9][a-zA-Z0-9_.-]*`).
#[must_use]
pub fn valid_container(name: &str) -> bool {
    let mut chars = name.chars();
    chars.next().is_some_and(|c| c.is_ascii_alphanumeric()) && chars.all(|c| c.is_ascii_alphanumeric() || "_.-".contains(c))
}

/// The options `join` gives an SSH program whose name ends in `ssh` (OpenSSH's): no prompt (key
/// authentication only, so a passphrase prompt cannot eat the swap's time or hang unseen), a
/// connect timeout, and keepalives so a dropped network ends the session within about 15 s.
/// Another program gets none.
#[must_use]
pub fn ssh_options(program: &str) -> Vec<&'static str> {
    let name = Path::new(program).file_stem().map_or_default(|s| s.to_string_lossy().to_ascii_lowercase());
    if name.ends_with("ssh") {
        vec!["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"]
    } else {
        Vec::new()
    }
}

/// The owner's side: offers, then receives the picture and sends this computer's voice.
pub struct Joiner {
    viewer: Viewer,
    path: TurnPath,
}

impl Joiner {
    /// Allocates on the relay and makes the offer line.
    ///
    /// # Errors
    /// The relay refused or did not answer, or no offer could be made.
    pub fn offer(relay: &RelayConfig) -> Result<(Joiner, String), RelayError> {
        let path = TurnPath::allocate(relay)?;
        let handle = path.handle();
        let (viewer, sdp) = Viewer::offer(Box::new(path), ViewerOptions { video: true, audio: true })?;
        Ok((Joiner { viewer, path: handle }, offer_line(&sdp)))
    }

    /// Applies the answer's SDP (from [`parse_answer`]) and starts the session.
    ///
    /// # Errors
    /// The SDP cannot be used.
    pub fn accept(self, answer_sdp: &str) -> Result<JoinSession, RelayError> {
        self.path.permit(answer_sdp);
        let session = self.viewer.accept(answer_sdp)?;
        Ok(JoinSession { session, sent: AtomicU64::new(0), seen: AtomicBool::new(false), path: self.path })
    }
}

/// The owner's connected (or connecting) session. Dropping it closes it.
pub struct JoinSession {
    session: ViewerSession,
    sent: AtomicU64,
    seen: AtomicBool,
    path: TurnPath,
}

impl JoinSession {
    /// The panel's pictures, newest first (see [`ViewerSession::frames`]); the first call takes them.
    pub fn frames(&self) -> Receiver<VideoFrame> {
        self.session.frames()
    }

    /// Sends 48 kHz mono samples of the owner's voice.
    pub fn send_audio(&self, pcm: &[i16]) {
        if self.session.connected() {
            self.sent.fetch_add(pcm.len() as u64, Ordering::Relaxed);
        }
        self.session.send_audio(pcm);
    }

    /// Samples of voice sent since media connected.
    #[must_use]
    pub fn samples_sent(&self) -> u64 {
        self.sent.load(Ordering::Relaxed)
    }

    /// Whether ICE and DTLS are up through the relay.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.session.connected()
    }

    /// How the session is doing ([`Link::Lost`] after [`LOST_AFTER`] without the far side).
    #[must_use]
    pub fn link(&self) -> Link {
        link(self.session.connected(), &self.seen, &self.path.heard, LOST_AFTER)
    }

    /// Whether the far side takes the voice this side sends.
    #[must_use]
    pub fn sends_audio(&self) -> bool {
        self.session.sends_audio()
    }
}

/// The robot's side: answers, then sends the panel and receives the owner's voice.
pub struct Answerer;

impl Answerer {
    /// Allocates on the relay and answers the offer's SDP (from [`parse_offer`]); returns the
    /// session and the answer line.
    ///
    /// # Errors
    /// The relay refused or did not answer, or the offer cannot be answered.
    pub fn answer(relay: &RelayConfig, offer_sdp: &str, hears_owner: bool) -> Result<(AnswerSession, String), RelayError> {
        let (session, sdp) = Answerer::answer_sdp(relay, offer_sdp)?;
        Ok((session, answer_line(&sdp, hears_owner)))
    }

    /// [`Answerer::answer`], giving the answer's SDP itself.
    ///
    /// # Errors
    /// The same.
    pub fn answer_sdp(relay: &RelayConfig, offer_sdp: &str) -> Result<(AnswerSession, String), RelayError> {
        let path = TurnPath::allocate(relay)?;
        path.permit(offer_sdp);
        let handle = path.handle();
        let (session, sdp) = Streamer::answer(Box::new(path), offer_sdp)?;
        let session = AnswerSession { session: Arc::new(session), voice: Mutex::new(None), seen: AtomicBool::new(false), path: handle };
        Ok((session, sdp))
    }
}

/// The robot's side of the session. Dropping it stops the voice pump and closes the session.
pub struct AnswerSession {
    session: Arc<StreamerSession>,
    voice: Mutex<Option<VoicePump>>,
    seen: AtomicBool,
    path: TurnPath,
}

impl AnswerSession {
    /// Sends a panel picture (RGBA); dropped before media connects.
    pub fn push_frame(&self, width: u32, height: u32, rgba: &[u8]) {
        self.session.push_frame(rgba, width, height);
    }

    /// Sends sound (48 kHz mono); dropped before media connects. Whether it went out: never to a far
    /// side that offered no audio.
    pub fn push_audio(&self, pcm: &[i16]) -> bool {
        self.session.push_audio(pcm)
    }

    /// Whether ICE and DTLS are up through the relay.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.session.connected()
    }

    /// How the session is doing ([`Link::Lost`] after [`LOST_AFTER`] without the far side).
    #[must_use]
    pub fn link(&self) -> Link {
        link(self.session.connected(), &self.seen, &self.path.heard, LOST_AFTER)
    }

    /// [`AnswerSession::link`], lost after `lost_after` without the far side instead (a test's
    /// shorter watch).
    #[must_use]
    pub fn link_after(&self, lost_after: Duration) -> Link {
        link(self.session.connected(), &self.seen, &self.path.heard, lost_after)
    }

    /// Hands the owner's voice (48 kHz mono) to `sink` from now on, on a thread of its own: in the
    /// run, the mixer's `owner` source. `first` runs once, when the first sound arrives. A second
    /// call does nothing.
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn voice_into(&self, sink: impl FnMut(&[i16]) + Send + 'static, first: impl FnOnce() + Send + 'static) -> io::Result<()> {
        let mut voice = self.voice.lock().unwrap_or_else(PoisonError::into_inner);
        if voice.is_none() {
            *voice = Some(VoicePump::start(self.session.audio(), sink, first)?);
        }
        Ok(())
    }

    /// Samples of the owner's voice handed to the mixer so far.
    #[must_use]
    pub fn samples_heard(&self) -> u64 {
        self.voice.lock().unwrap_or_else(PoisonError::into_inner).as_ref().map_or(0, |v| v.heard.load(Ordering::Relaxed))
    }
}

impl Drop for AnswerSession {
    fn drop(&mut self) {
        if let Some(mut voice) = self.voice.lock().unwrap_or_else(PoisonError::into_inner).take() {
            voice.stop();
        }
    }
}

/// Moves decoded voice into a mixer source (`skydive-relay-voice`).
struct VoicePump {
    heard: Arc<AtomicU64>,
    stop: Arc<std::sync::atomic::AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl VoicePump {
    fn start(
        audio: Receiver<AudioChunk>,
        mut sink: impl FnMut(&[i16]) + Send + 'static,
        first: impl FnOnce() + Send + 'static,
    ) -> io::Result<VoicePump> {
        let heard = Arc::new(AtomicU64::new(0));
        let stop = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let thread = std::thread::Builder::new().name("skydive-relay-voice".into()).spawn({
            let (heard, stop) = (Arc::clone(&heard), Arc::clone(&stop));
            move || {
                let mut first = Some(first);
                while !stop.load(Ordering::Relaxed) {
                    match audio.recv_timeout(Duration::from_millis(100)) {
                        Ok(chunk) if !chunk.pcm.is_empty() => {
                            sink(&chunk.pcm);
                            heard.fetch_add(chunk.pcm.len() as u64, Ordering::Relaxed);
                            if let Some(f) = first.take() {
                                f();
                            }
                        }
                        Ok(_) | Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        })?;
        Ok(VoicePump { heard, stop, thread: Some(thread) })
    }

    fn stop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

/// One word for a POSIX shell, single-quoted unless it is plain.
#[must_use]
pub fn shell_word(word: &str) -> String {
    let plain = !word.is_empty() && word.chars().all(|c| c.is_ascii_alphanumeric() || "-_./:=@,+".contains(c));
    if plain { word.to_owned() } else { format!("'{}'", word.replace('\'', r"'\''")) }
}

/// The command `join` asks SSH to run on the VM: `docker exec -i <container> skydive-roborock
/// <args> answer`, each word quoted for the VM's shell. `args` are the far run's own flags
/// (`--config /config/robot.toml`, ...): they go before `answer`, where the run reads them.
#[must_use]
pub fn remote_command(container: &str, args: &[String]) -> String {
    let words = ["docker", "exec", "-i", container, "skydive-roborock"].into_iter().map(str::to_owned).chain(args.iter().cloned());
    words.chain(std::iter::once("answer".to_owned())).map(|w| shell_word(&w)).collect::<Vec<_>>().join(" ")
}

#[cfg(test)]
mod tests {
    use std::time::Instant;

    use skydive_turn::fake::FakeTurnServer;

    use super::*;
    use crate::exit;
    use crate::mixer::Mixer;

    const USER: &str = "relay-user-SECRETUSER";
    const PASS: &str = "relay-pass-SECRETPASS";
    const DEADLINE: Duration = Duration::from_secs(30);
    const W: u32 = 320;
    const H: u32 = 240;

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !done() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(10));
        }
    }

    fn relay(fake: &FakeTurnServer) -> RelayConfig {
        RelayConfig {
            server: fake.addr(),
            transport: RelayTransport::Udp,
            credentials: TurnCredentials { username: USER.into(), password: PASS.into() },
        }
    }

    fn tone(start: usize) -> Vec<i16> {
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        (start..start + 960).map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0) as i16).collect()
    }

    #[allow(clippy::cast_possible_truncation)]
    fn picture(n: u32) -> Vec<u8> {
        (0..W * H).flat_map(|i| [((i + n * 7) % 251) as u8, ((i / W) % 256) as u8, 90, 255]).collect()
    }

    #[test]
    fn the_joiner_sees_the_panel_and_the_owner_source_hears_the_joiner_through_the_relay() {
        let fake = FakeTurnServer::spawn(USER, PASS);
        sees_and_hears(relay(&fake), fake);
    }

    #[test]
    fn a_session_runs_through_a_relay_that_only_takes_tcp() {
        let fake = FakeTurnServer::spawn_tcp(USER, PASS);
        sees_and_hears(RelayConfig { transport: RelayTransport::Tcp, ..relay(&fake) }, fake);
    }

    fn sees_and_hears(relay: RelayConfig, fake: FakeTurnServer) {
        let (joiner, offer) = Joiner::offer(&relay).unwrap_or_else(|e| unreachable!("offer: {e}"));
        assert!(!offer.contains('\n') && !offer.contains(PASS) && !offer.contains(USER), "one line, no credentials: {offer}");
        let offer_sdp = parse_offer(&offer).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(offer_sdp.contains("typ relay") && !offer_sdp.contains("typ host"), "only the relayed address is offered");

        let (answerer, answer) = Answerer::answer(&relay, &offer_sdp, true).unwrap_or_else(|e| unreachable!("answer: {e}"));
        assert!(!answer.contains('\n') && !answer.contains(PASS) && !answer.contains(USER));
        let answer = parse_answer(&answer).unwrap_or_else(|| unreachable!("an answer line")).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(answer.hears_owner);
        let answer_sdp = answer.sdp;
        assert!(answer_sdp.contains("typ relay") && !answer_sdp.contains("typ host"));

        // The owner's voice goes into the mixer's `owner` source, as in the run.
        let mixed = Arc::new(AtomicU64::new(0));
        let sink = Arc::clone(&mixed);
        let mixer = Mixer::new(move |b| {
            if b.iter().any(|s| s.unsigned_abs() > 1000) {
                sink.fetch_add(1, Ordering::Relaxed);
            }
        });
        let first = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let told = Arc::clone(&first);
        let owner = mixer.source("owner");
        answerer
            .voice_into(move |pcm| owner.push(pcm), move || told.store(true, Ordering::Relaxed))
            .unwrap_or_else(|e| unreachable!("{e}"));

        let session = joiner.accept(&answer_sdp).unwrap_or_else(|e| unreachable!("accept: {e}"));
        assert_eq!((session.link(), answerer.link()), (Link::Connecting, Link::Connecting));
        until("both sides to connect through the relay", || session.connected() && answerer.connected());
        assert!(session.sends_audio(), "the answer takes the owner's voice");
        let frames = session.frames();
        let mut got = 0;
        let mut n = 0u32;
        until("pictures at the joiner and voice in the owner source", || {
            answerer.push_frame(W, H, &picture(n));
            session.send_audio(&tone(n as usize * 960));
            n += 1;
            // A pacing rate for the test's own source, not a wait for state.
            std::thread::sleep(Duration::from_millis(20));
            while let Ok(f) = frames.try_recv() {
                assert_eq!((f.width, f.height), (W, H));
                got += 1;
            }
            mixer.mix_block();
            got >= 3 && mixed.load(Ordering::Relaxed) >= 5
        });
        assert!(first.load(Ordering::Relaxed), "the first sound was told");
        assert!(answerer.samples_heard() > 0 && session.samples_sent() > 0);
        let stats = fake.core().stats;
        assert!(stats.sends + stats.channel_datas > 0, "media went through the relay: {stats:?}");
        assert_eq!((session.link(), answerer.link()), (Link::Up, Link::Up));

        // The relay goes away: after LOST_AFTER without the far side, both sides call it lost.
        drop(fake);
        let gone = Instant::now();
        let deadline = Instant::now() + LOST_AFTER + DEADLINE;
        while (session.link(), answerer.link()) != (Link::Lost, Link::Lost) {
            assert!(Instant::now() < deadline, "the lost relay was never noticed");
            answerer.push_frame(W, H, &picture(n));
            std::thread::sleep(Duration::from_millis(20)); // the test source's pace
        }
        assert!(gone.elapsed() >= LOST_AFTER.saturating_sub(Duration::from_secs(1)), "not lost before LOST_AFTER");
        drop(session);
        drop(answerer);
    }

    #[test]
    fn wrong_credentials_are_refused_as_config() {
        let fake = FakeTurnServer::spawn(USER, PASS);
        let mut relay = relay(&fake);
        relay.credentials.password = "wrong".into();
        let e = Joiner::offer(&relay).err().unwrap_or_else(|| unreachable!("refused"));
        let f = Failure::from(e);
        assert_eq!((f.exit, f.reason()), (exit::INVALID_CONFIG, Some("TURN_REFUSED")));
        assert!(!f.to_string().contains("wrong"));
    }

    #[test]
    fn lines_round_trip_and_bad_ones_are_named_without_quoting_them() {
        let sdp = "v=0\r\no=- 1 1 IN IP4 0.0.0.0\r\na=candidate:1 1 udp 16777215 203.0.113.9 50000 typ relay\r\n";
        assert_eq!(parse_offer(&offer_line(sdp)).as_deref(), Ok(sdp));
        assert_eq!(parse_answer(&answer_line(sdp, true)), Some(Ok(Answer { sdp: sdp.to_owned(), hears_owner: true })));
        assert_eq!(parse_answer(&answer_line(sdp, false)), Some(Ok(Answer { sdp: sdp.to_owned(), hears_owner: false })));
        let older = json!({"skydive": "answer", "v": 1, "sdp": sdp}).to_string();
        assert_eq!(parse_answer(&older).and_then(Result::ok).map(|a| a.hears_owner), Some(false), "missing means no");
        assert_eq!(parse_answer("{\"t_ms\":1,\"event\":\"state\"}"), None, "a log line is not an answer");
        assert_eq!(parse_answer("warning: something"), None);
        assert!(parse_offer(&answer_line(sdp, true)).is_err(), "an answer is not an offer");
        let newer = json!({"skydive": "offer", "v": 2, "sdp": "SECRETSDP"}).to_string();
        assert!(parse_offer(&newer).is_err_and(|e| e.contains("format 2") && !e.contains("SECRETSDP")));
        assert!(parse_offer("SECRETSDP garbage").is_err_and(|e| !e.contains("SECRETSDP")));
        assert_eq!(parse_stopped(&stopped_line("relay_lost")).as_deref(), Some("relay_lost"));
        assert_eq!(parse_stopped(&answer_line(sdp, true)), None, "an answer is not a stop");
        assert_eq!(parse_stopped("{\"skydive\":\"stopped\",\"v\":2,\"reason\":\"relay_lost\"}"), None, "another format");
        assert_eq!(parse_answer(&stopped_line("relay_lost")), None, "a stop is not an answer");
        assert_eq!(candidate_ips(sdp), ["203.0.113.9".parse::<IpAddr>().unwrap_or_else(|e| unreachable!("{e}"))]);
    }

    #[test]
    fn credentials_come_from_a_file_and_never_show() {
        let c = TurnCredentials::parse(r#"{"username": "u-SECRET", "password": "p-SECRET"}"#).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((c.username.as_str(), c.password.as_str()), ("u-SECRET", "p-SECRET"));
        assert!(!format!("{c:?}").contains("SECRET"));
        for bad in ["", "{}", r#"{"username": "u"}"#, r#"{"username": "", "password": "p-SECRET"}"#, "u-SECRET:p-SECRET"] {
            assert!(TurnCredentials::parse(bad).is_err_and(|e| !e.contains("SECRET")), "{bad}");
        }
        let f = TurnCredentials::load(Path::new("no/such/turn.json")).unwrap_err();
        assert_eq!((f.exit, f.reason()), (exit::INVALID_CONFIG, Some("TURN_CREDENTIALS_UNREADABLE")));
    }

    #[test]
    fn the_remote_command_is_quoted_for_the_vm_shell() {
        let args = ["--config".to_owned(), "/config/robot.toml".to_owned(), "--instructions".to_owned(), "find the cat's toy".to_owned()];
        assert_eq!(
            remote_command("robot-kitchen", &args),
            r"docker exec -i robot-kitchen skydive-roborock --config /config/robot.toml --instructions 'find the cat'\''s toy' answer"
        );
        assert_eq!(shell_word(""), "''");
        assert_eq!(shell_word("a;rm -rf /"), "'a;rm -rf /'");
    }

    #[test]
    fn container_names_ssh_options_and_relay_addresses_are_checked() {
        for good in ["skydive-roborock", "robot_kitchen.1", "R2"] {
            assert!(valid_container(good), "{good}");
        }
        for bad in ["", "-it", ".x", "a b", "a;b", "robot/kitchen", "émile"] {
            assert!(!valid_container(bad), "{bad}");
        }
        let keepalive = ["-o", "BatchMode=yes", "-o", "ConnectTimeout=15", "-o", "ServerAliveInterval=5", "-o", "ServerAliveCountMax=3"];
        for ssh in ["ssh", "/usr/bin/ssh", r"C:\Windows\System32\OpenSSH\ssh.exe", "portos-fake-ssh"] {
            assert_eq!(ssh_options(ssh), keepalive, "{ssh}");
        }
        assert!(ssh_options("plink").is_empty() && ssh_options("my-tunnel").is_empty());
        let local: SocketAddr = "127.0.0.1:3478".parse().unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(resolve("127.0.0.1:3478").map_err(|f| f.to_string()), Ok((local, RelayTransport::Udp)));
        for (address, transport) in [
            ("turn:127.0.0.1:3478", RelayTransport::Udp),
            ("turn:127.0.0.1:3478?transport=udp", RelayTransport::Udp),
            ("turn:127.0.0.1:3478?transport=tcp", RelayTransport::Tcp),
        ] {
            assert_eq!(resolve(address).map_err(|f| f.to_string()), Ok((local, transport)), "{address}");
        }
        let not_tls = "turns:127.0.0.1:443?transport=tcp";
        for bad in
            ["relay.example.net", ":3478", "relay:port", "relay:70000", "turn:127.0.0.1:1?transport=sctp", not_tls, "turns:relay:443"]
        {
            let f = resolve(bad).unwrap_err();
            assert_eq!(f.exit, exit::USAGE, "{bad}: {f}");
        }
        // No name lookup here (no network in tests): an IPv6 literal resolves without one.
        let f = resolve("[::1]:3478").unwrap_err();
        assert_eq!((f.exit, f.reason()), (exit::FAILURE, Some("RELAY_UNREACHABLE")), "IPv6 only is not reached: {f}");
    }
}
