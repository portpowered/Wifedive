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
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};
use skydive_rtc::{AudioChunk, PacketPath, RtcError, Streamer, StreamerSession, VideoFrame, Viewer, ViewerOptions, ViewerSession};
use skydive_turn::{TurnError, TurnSocket};
use str0m::Candidate;

use crate::exit::Failure;

/// How long the relay has to grant an allocation or a permission.
pub const RELAY_TIMEOUT: Duration = Duration::from_secs(5);
/// How long each side waits for the other's line, and for media to connect after the swap.
pub const SWAP_TIMEOUT: Duration = Duration::from_secs(30);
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

/// Where the relay is and how to sign in to it.
#[derive(Debug, Clone)]
pub struct RelayConfig {
    pub server: SocketAddr,
    pub credentials: TurnCredentials,
}

/// A packet path through a TURN allocation: the only ICE candidate is the relayed address, so
/// every datagram goes through the relay.
pub struct TurnPath {
    socket: Arc<TurnSocket>,
}

impl TurnPath {
    /// Allocates a relayed address on `relay`. The local socket is on the default route (on
    /// 127.0.0.1 for a relay on this computer, as in tests).
    ///
    /// # Errors
    /// No socket, or the relay refused or did not answer.
    pub fn allocate(relay: &RelayConfig) -> Result<TurnPath, TurnError> {
        let host = if relay.server.ip().is_loopback() {
            IpAddr::V4(Ipv4Addr::LOCALHOST)
        } else {
            skydive_rtc::stun::default_route_addr().unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED))
        };
        let local = UdpSocket::bind(SocketAddr::new(host, 0))?;
        let c = &relay.credentials;
        let socket = TurnSocket::allocate(local, relay.server, c.username.clone(), c.password.clone(), RELAY_TIMEOUT)?;
        Ok(TurnPath { socket: Arc::new(socket) })
    }

    /// The relayed address peers send to.
    #[must_use]
    pub fn relayed_addr(&self) -> SocketAddr {
        self.socket.relayed_addr()
    }

    /// Installs a permission for every address the far side's SDP offers, so its first checks are
    /// not dropped by the relay. Best effort: a refused one is left to the first send.
    pub fn permit(&self, remote_sdp: &str) {
        for ip in candidate_ips(remote_sdp) {
            if let Err(e) = self.socket.add_peer(ip) {
                tracing::debug!("relay: no permission for a far candidate yet: {e}");
            }
        }
    }

    fn handle(&self) -> TurnPath {
        TurnPath { socket: Arc::clone(&self.socket) }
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
        Ok(self.socket.recv_from(buf, timeout)?.map(|(n, peer)| (peer, self.socket.relayed_addr(), n)))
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

/// The answer as one line for the SSH pipe.
#[must_use]
pub fn answer_line(sdp: &str) -> String {
    json!({ "skydive": "answer", "v": LINE_VERSION, "sdp": sdp }).to_string()
}

/// The SDP of an offer line.
///
/// # Errors
/// Not an offer line of this version; the message never quotes the line.
pub fn parse_offer(line: &str) -> Result<String, String> {
    parse_line(line, "offer")
}

/// The SDP of an answer line; `None` for a line that is not one (the far side's log lines).
#[must_use]
pub fn parse_answer(line: &str) -> Option<Result<String, String>> {
    let value: Value = serde_json::from_str(line.trim()).ok()?;
    (value.get("skydive").and_then(Value::as_str) == Some("answer")).then(|| parse_line(line, "answer"))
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
        "{command} needs a TURN relay: --turn <host:port> and --turn-credentials <file> (or turn and turn_credentials in --config)"
    ))
}

/// The relay `--turn` names, resolved to an IPv4 address.
///
/// # Errors
/// It cannot be resolved (a usage error: the flag is wrong).
pub fn resolve(relay: &str) -> Result<SocketAddr, Failure> {
    use std::net::ToSocketAddrs as _;
    let refused = |why: String| Failure::usage(format!("--turn {relay}: {why}"));
    relay.to_socket_addrs().map_err(|e| refused(e.to_string()))?.find(SocketAddr::is_ipv4).ok_or_else(|| refused("no IPv4 address".into()))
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
        Ok(JoinSession { session, sent: AtomicU64::new(0), _path: self.path })
    }
}

/// The owner's connected (or connecting) session. Dropping it closes it.
pub struct JoinSession {
    session: ViewerSession,
    sent: AtomicU64,
    _path: TurnPath,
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
    pub fn answer(relay: &RelayConfig, offer_sdp: &str) -> Result<(AnswerSession, String), RelayError> {
        let path = TurnPath::allocate(relay)?;
        path.permit(offer_sdp);
        let handle = path.handle();
        let (session, sdp) = Streamer::answer(Box::new(path), offer_sdp)?;
        Ok((AnswerSession { session: Arc::new(session), voice: Mutex::new(None), _path: handle }, answer_line(&sdp)))
    }
}

/// The robot's side of the session. Dropping it stops the voice pump and closes the session.
pub struct AnswerSession {
    session: Arc<StreamerSession>,
    voice: Mutex<Option<VoicePump>>,
    _path: TurnPath,
}

impl AnswerSession {
    /// Sends a panel picture (RGBA); dropped before media connects.
    pub fn push_frame(&self, width: u32, height: u32, rgba: &[u8]) {
        self.session.push_frame(rgba, width, height);
    }

    /// Whether ICE and DTLS are up through the relay.
    #[must_use]
    pub fn connected(&self) -> bool {
        self.session.connected()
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
        RelayConfig { server: fake.addr(), credentials: TurnCredentials { username: USER.into(), password: PASS.into() } }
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
        let relay = relay(&fake);
        let (joiner, offer) = Joiner::offer(&relay).unwrap_or_else(|e| unreachable!("offer: {e}"));
        assert!(!offer.contains('\n') && !offer.contains(PASS) && !offer.contains(USER), "one line, no credentials: {offer}");
        let offer_sdp = parse_offer(&offer).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(offer_sdp.contains("typ relay") && !offer_sdp.contains("typ host"), "only the relayed address is offered");

        let (answerer, answer) = Answerer::answer(&relay, &offer_sdp).unwrap_or_else(|e| unreachable!("answer: {e}"));
        assert!(!answer.contains('\n') && !answer.contains(PASS) && !answer.contains(USER));
        let answer_sdp = parse_answer(&answer).unwrap_or_else(|| unreachable!("an answer line")).unwrap_or_else(|e| unreachable!("{e}"));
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
        assert_eq!(parse_answer(&answer_line(sdp)), Some(Ok(sdp.to_owned())));
        assert_eq!(parse_answer("{\"t_ms\":1,\"event\":\"state\"}"), None, "a log line is not an answer");
        assert_eq!(parse_answer("warning: something"), None);
        assert!(parse_offer(&answer_line(sdp)).is_err(), "an answer is not an offer");
        let newer = json!({"skydive": "offer", "v": 2, "sdp": "SECRETSDP"}).to_string();
        assert!(parse_offer(&newer).is_err_and(|e| e.contains("format 2") && !e.contains("SECRETSDP")));
        assert!(parse_offer("SECRETSDP garbage").is_err_and(|e| !e.contains("SECRETSDP")));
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
}
