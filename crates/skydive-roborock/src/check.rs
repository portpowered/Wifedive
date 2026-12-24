//! `skydive-roborock check`: everything a run needs, in order, without moving the robot or
//! opening a call (rung 2 of the cloud VM's validation ladder).
//!
//! 1. **Port OS sign-in**: the injected token file (and how long its token has left) or this
//!    computer's link.
//! 2. **ChatGPT sign-in**: Codex's `auth.json`, and how long its access token has left (read from
//!    its `exp`, locally, not verified).
//! 3. **Robot endpoint**: Port OS reads the endpoint's remote-control bounds (a read; nothing goes to
//!    the robot). Skipped without `--endpoint`.
//! 4. **chatgpt.com**: a TCP connection to `chatgpt.com:443`.
//! 5. **STUN**: a public address for the camera socket.
//! 6. **TURN relay**: the relay answers an allocation (it asks for credentials, which proves it is a
//!    relay; none are sent). Skipped without `--turn`.
//!
//! Each prints its round trip. The first that fails stops the rest (they are listed as not run),
//! and its typed error decides the exit code: an expired token is not signed in, never a loop.

use std::fmt::Write as _;
use std::io::{self, Read as _, Write as _};
use std::net::{SocketAddr, TcpStream, ToSocketAddrs, UdpSocket};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use portos_cloud::controller::ControllerError;
use portos_cloud::{FileGrantStore, GrantStore as _, TokenSource};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};

use crate::exit::{self, Failure};
use crate::portos::RemoteControl;
use crate::relay::RelayTransport;

/// How long one network rung may take.
pub const RUNG_TIMEOUT: Duration = Duration::from_secs(5);
/// Where the model's service is.
pub const CHATGPT: &str = "chatgpt.com:443";

/// How one rung went.
#[derive(Debug, Clone, PartialEq)]
pub enum Outcome {
    Ok(String),
    Skipped(String),
    Failed(Failure),
}

/// One rung: its name, how it went and its round trip.
#[derive(Debug, Clone, PartialEq)]
pub struct Rung {
    pub name: &'static str,
    pub outcome: Outcome,
    pub ms: Option<u64>,
}

impl Rung {
    /// `Port OS sign-in   ok     token file, 1 h 52 min left`.
    #[must_use]
    pub fn line(&self) -> String {
        let (state, detail) = match &self.outcome {
            Outcome::Ok(d) => ("ok", d.clone()),
            Outcome::Skipped(d) => ("skip", d.clone()),
            Outcome::Failed(f) => ("FAILED", f.to_string()),
        };
        let ms = self.ms.map_or_else(String::new, |ms| format!("{ms} ms  "));
        format!("{:<18} {state:<6} {ms}{detail}", self.name)
    }

    /// The rung as JSON fields (no `msg` with an ID: the details name none).
    #[must_use]
    pub fn json(&self) -> Value {
        let (state, detail, error) = match &self.outcome {
            Outcome::Ok(d) => ("ok", d.clone(), Value::Null),
            Outcome::Skipped(d) => ("skip", d.clone(), Value::Null),
            Outcome::Failed(f) => ("failed", f.to_string(), f.json()["error"].clone()),
        };
        json!({"rung": self.name, "state": state, "ms": self.ms, "msg": detail, "error": error})
    }
}

/// Where the Port OS sign-in comes from.
#[derive(Debug, Clone)]
pub enum PortOsSignIn {
    /// `--portos-token-file`: an injected access token, never refreshed.
    TokenFile(PathBuf),
    /// This computer's link, in this Port OS home.
    Link(portos_config::Home),
}

/// Reads the robot's endpoint (its remote-control bounds) once.
pub type EndpointRead<'a> = Box<dyn FnOnce() -> Result<Option<RemoteControl>, Failure> + 'a>;

/// What `check` checks.
pub struct Plan<'a> {
    pub portos: PortOsSignIn,
    /// Codex's `auth.json`, as [`codex_auth_path`] finds it.
    pub chatgpt_auth: Option<PathBuf>,
    /// Reads the endpoint's remote control (after the sign-in passed); `None` without `--endpoint`.
    pub endpoint: Option<EndpointRead<'a>>,
    /// `host:port` of the model's service ([`CHATGPT`]).
    pub chatgpt: String,
    pub stun: Vec<String>,
    pub turn: Option<String>,
    /// Now, in Unix seconds (for the tokens' time left).
    pub now: u64,
}

/// Runs the rungs in order, telling `emit` each as it finishes.
///
/// # Errors
/// The first rung that failed.
pub fn run(plan: Plan<'_>, mut emit: impl FnMut(&Rung)) -> Result<(), Failure> {
    type Step<'p> = (&'static str, Box<dyn FnOnce() -> Outcome + 'p>);
    let Plan { portos, chatgpt_auth, endpoint, chatgpt, stun, turn, now } = plan;
    let steps: Vec<Step<'_>> = vec![
        ("Port OS sign-in", Box::new(move || portos_sign_in(&portos, now))),
        ("ChatGPT sign-in", Box::new(move || chatgpt_sign_in(chatgpt_auth.as_deref(), now))),
        (
            "robot endpoint",
            Box::new(move || match endpoint {
                None => Outcome::Skipped("no --endpoint".into()),
                Some(read) => match read() {
                    Ok(Some(rc)) => Outcome::Ok(describe(&rc)),
                    Ok(None) => Outcome::Failed(Failure::robot_unavailable("the endpoint has no remote control")),
                    Err(f) => Outcome::Failed(f),
                },
            }),
        ),
        ("chatgpt.com", Box::new(move || tcp(&chatgpt))),
        ("STUN", Box::new(move || stun_rung(&stun))),
        (
            "TURN relay",
            Box::new(move || match turn {
                None => Outcome::Skipped("no relay configured (--turn)".into()),
                Some(relay) => turn_rung(&relay),
            }),
        ),
    ];
    let mut failed: Option<Failure> = None;
    for (name, step) in steps {
        if failed.is_some() {
            emit(&Rung { name, outcome: Outcome::Skipped("not run: an earlier check failed".into()), ms: None });
            continue;
        }
        let started = Instant::now();
        let outcome = step();
        let ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX);
        let timed = matches!(name, "robot endpoint" | "chatgpt.com" | "STUN" | "TURN relay") && !matches!(outcome, Outcome::Skipped(_));
        let rung = Rung { name, outcome, ms: timed.then_some(ms) };
        emit(&rung);
        if let Outcome::Failed(f) = rung.outcome {
            failed = Some(f);
        }
    }
    failed.map_or(Ok(()), Err)
}

/// `1 h 52 min left`, `40 s left`.
#[must_use]
pub fn time_left(exp: u64, now: u64) -> String {
    let left = exp.saturating_sub(now);
    match left {
        0..60 => format!("{left} s left"),
        60..3600 => format!("{} min left", left / 60),
        _ => format!("{} h {} min left", left / 3600, left % 3600 / 60),
    }
}

/// The injected token's failure as the CLI's: `TOKEN_EXPIRED` is not signed in, as is a token file
/// that cannot be read.
#[must_use]
pub fn token_failure(e: &RpcError) -> Failure {
    let reason = e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str).unwrap_or("");
    match reason {
        "TOKEN_EXPIRED" => Failure::from(ControllerError::TokenExpired),
        _ => Failure::new(exit::NOT_SIGNED_IN, error_codes::NOT_FOUND, "NOT_LINKED", e.message.clone()),
    }
}

fn portos_sign_in(sign_in: &PortOsSignIn, now: u64) -> Outcome {
    match sign_in {
        PortOsSignIn::TokenFile(path) => {
            let source = TokenSource::file(path);
            match source.access_token() {
                Ok(_) => Outcome::Ok(source.expires_at().map_or_else(
                    || "token file (its token names no expiry)".to_owned(),
                    |exp| format!("token file, {}", time_left(exp, now)),
                )),
                Err(e) => Outcome::Failed(token_failure(&e)),
            }
        }
        PortOsSignIn::Link(home) => match FileGrantStore::new(home).load() {
            Ok(Some(_)) => Outcome::Ok("this computer's link".into()),
            Ok(None) => Outcome::Failed(Failure::from(ControllerError::NotLinked)),
            Err(e) => Outcome::Failed(Failure::new(
                exit::NOT_SIGNED_IN,
                error_codes::NOT_FOUND,
                "NOT_LINKED",
                format!("the stored link cannot be read: {}", e.message),
            )),
        },
    }
}

/// Codex's `auth.json`: `flag` when given, else `$CODEX_HOME/auth.json`, else `~/.codex/auth.json`.
#[must_use]
pub fn codex_auth_path(flag: Option<&Path>) -> Option<PathBuf> {
    if let Some(p) = flag {
        return Some(p.to_path_buf());
    }
    if let Some(home) = std::env::var_os("CODEX_HOME").filter(|v| !v.is_empty()) {
        return Some(PathBuf::from(home).join("auth.json"));
    }
    dirs::home_dir().map(|h| h.join(".codex").join("auth.json"))
}

/// The ChatGPT sign-in in a Codex `auth.json`: its access token (top level, as the injected file has
/// it, or under `tokens`, as Codex writes it), its account and its `exp`.
#[derive(Clone, PartialEq, Eq)]
pub struct ChatGptSignIn {
    pub access_token: String,
    pub account_id: Option<String>,
    pub exp: Option<u64>,
}

impl std::fmt::Debug for ChatGptSignIn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("ChatGptSignIn").field("exp", &self.exp).finish_non_exhaustive()
    }
}

/// Reads the sign-in at `path`.
///
/// # Errors
/// No file, or no access token in it (`CHATGPT_NOT_SIGNED_IN`).
pub fn read_chatgpt(path: &Path) -> Result<ChatGptSignIn, Failure> {
    let missing = |why: String| Failure::chatgpt_not_signed_in("CHATGPT_NOT_SIGNED_IN", why);
    let text = std::fs::read_to_string(path).map_err(|e| missing(format!("no ChatGPT sign-in at {}: {e}", path.display())))?;
    let v: Value = serde_json::from_str(&text).map_err(|_| missing(format!("{} is not a Codex auth.json", path.display())))?;
    let field = |key: &str| v[key].as_str().or_else(|| v["tokens"][key].as_str()).filter(|s| !s.is_empty()).map(str::to_owned);
    let access_token = field("access_token").ok_or_else(|| missing(format!("{} holds no ChatGPT access token", path.display())))?;
    let exp = jwt_exp(&access_token);
    Ok(ChatGptSignIn { account_id: field("account_id"), exp, access_token })
}

impl ChatGptSignIn {
    /// Refuses a token whose `exp` has passed or is within the margin the Port OS token gets
    /// (`portos_cloud::EXPIRY_MARGIN_SECS`).
    ///
    /// # Errors
    /// `CHATGPT_TOKEN_EXPIRED`.
    pub fn valid_at(&self, now: u64) -> Result<(), Failure> {
        match self.exp {
            Some(exp) if exp <= now + portos_cloud::EXPIRY_MARGIN_SECS => Err(Failure::chatgpt_not_signed_in(
                "CHATGPT_TOKEN_EXPIRED",
                "the ChatGPT sign-in has expired; inject a fresh one (scripts/skydive-signin.py)",
            )),
            _ => Ok(()),
        }
    }
}

fn chatgpt_sign_in(path: Option<&Path>, now: u64) -> Outcome {
    let Some(path) = path else {
        return Outcome::Failed(Failure::chatgpt_not_signed_in(
            "CHATGPT_NOT_SIGNED_IN",
            "no Codex auth.json: set CODEX_HOME or --codex-auth",
        ));
    };
    match read_chatgpt(path).and_then(|s| s.valid_at(now).map(|()| s)) {
        Ok(s) => Outcome::Ok(
            s.exp.map_or_else(|| "access token (it names no expiry)".to_owned(), |exp| format!("access token, {}", time_left(exp, now))),
        ),
        Err(f) => Outcome::Failed(f),
    }
}

/// A JWT's `exp`, read without checking its signature.
#[must_use]
pub fn jwt_exp(token: &str) -> Option<u64> {
    use base64::Engine as _;
    let payload = token.split('.').nth(1)?;
    let bytes = base64::engine::general_purpose::URL_SAFE_NO_PAD.decode(payload.trim_end_matches('=')).ok()?;
    serde_json::from_slice::<Value>(&bytes).ok()?["exp"].as_u64()
}

fn describe(rc: &RemoteControl) -> String {
    let b = &rc.bounds;
    let mut s = format!(
        "bounds {}..{} m/s, {}..{} rad/s, {}..{} ms in steps of {} ms",
        b.min_velocity, b.max_velocity, b.min_omega, b.max_omega, b.min_duration_ms, b.max_duration_ms, b.duration_increment_ms
    );
    match rc.move_batch {
        Some(m) => {
            let _ = write!(s, "; move-batch up to {} moves, {} ms", m.max_moves, m.max_ms);
        }
        None => s.push_str("; no move-batch"),
    }
    s
}

fn resolve(addr: &str) -> io::Result<Vec<SocketAddr>> {
    Ok(addr.to_socket_addrs()?.filter(SocketAddr::is_ipv4).collect())
}

fn tcp(addr: &str) -> Outcome {
    let unreachable = |why: String| Outcome::Failed(Failure::other("CHATGPT_UNREACHABLE", format!("cannot reach {addr}: {why}")));
    let addrs = match resolve(addr) {
        Ok(a) if !a.is_empty() => a,
        Ok(_) => return unreachable("no IPv4 address".into()),
        Err(e) => return unreachable(e.to_string()),
    };
    let mut last = String::new();
    for a in addrs {
        match TcpStream::connect_timeout(&a, RUNG_TIMEOUT) {
            Ok(_) => return Outcome::Ok("TCP connect".into()),
            Err(e) => last = e.to_string(),
        }
    }
    unreachable(last)
}

fn stun_rung(servers: &[String]) -> Outcome {
    let failed = |why: String| Outcome::Failed(Failure::other("STUN_NO_ANSWER", why));
    let socket = match UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(s) => s,
        Err(e) => return failed(format!("no UDP socket: {e}")),
    };
    for server in servers {
        for addr in resolve(server).unwrap_or_default() {
            if let Ok(Some(_)) = skydive_rtc::stun::query(&socket, addr, RUNG_TIMEOUT) {
                return Outcome::Ok("public address found".into());
            }
        }
    }
    failed(format!("no public address from {}", servers.join(", ")))
}

/// STUN's magic cookie (RFC 5389).
const MAGIC_COOKIE: u32 = 0x2112_A442;
/// A TURN Allocate request, and its success and error responses (RFC 5766).
const ALLOCATE: u16 = 0x0003;
const ALLOCATE_SUCCESS: u16 = 0x0103;
const ALLOCATE_ERROR: u16 = 0x0113;
/// REQUESTED-TRANSPORT, UDP.
const REQUESTED_TRANSPORT: u16 = 0x0019;

/// An Allocate request without credentials: a relay answers it with 401 and a nonce.
#[must_use]
pub fn allocate_request(id: &[u8; 12]) -> Vec<u8> {
    let mut out = Vec::with_capacity(28);
    out.extend_from_slice(&ALLOCATE.to_be_bytes());
    out.extend_from_slice(&8u16.to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(id);
    out.extend_from_slice(&REQUESTED_TRANSPORT.to_be_bytes());
    out.extend_from_slice(&4u16.to_be_bytes());
    out.extend_from_slice(&[17, 0, 0, 0]);
    out
}

/// ERROR-CODE (RFC 5389).
const ERROR_CODE: u16 = 0x0009;

/// How a relay answered an Allocate request.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AllocateAnswer {
    /// A relay was allocated (it took the request without credentials).
    Allocated,
    /// Refused, with its ERROR-CODE when it named one (401: it asks for credentials).
    Refused(Option<u16>),
}

/// How `data` answers the Allocate request `id`; `None` when it is not an answer to it.
#[must_use]
pub fn allocate_answer(data: &[u8], id: &[u8; 12]) -> Option<AllocateAnswer> {
    let kind = u16::from_be_bytes([*data.first()?, *data.get(1)?]);
    let cookie = u32::from_be_bytes(data.get(4..8)?.try_into().ok()?);
    if cookie != MAGIC_COOKIE || data.get(8..20)? != id {
        return None;
    }
    match kind {
        ALLOCATE_SUCCESS => Some(AllocateAnswer::Allocated),
        ALLOCATE_ERROR => Some(AllocateAnswer::Refused(error_code(data))),
        _ => None,
    }
}

/// The ERROR-CODE attribute's code (class * 100 + number), if the message carries one.
fn error_code(data: &[u8]) -> Option<u16> {
    let length = usize::from(u16::from_be_bytes(data.get(2..4)?.try_into().ok()?));
    let mut attrs = data.get(20..20 + length)?;
    while attrs.len() >= 4 {
        let kind = u16::from_be_bytes([attrs[0], attrs[1]]);
        let len = usize::from(u16::from_be_bytes([attrs[2], attrs[3]]));
        let value = attrs.get(4..4 + len)?;
        if kind == ERROR_CODE {
            let (class, number) = (value.get(2)? & 0x07, *value.get(3)?);
            return Some(u16::from(class) * 100 + u16::from(number));
        }
        attrs = attrs.get(4 + len.div_ceil(4) * 4..).unwrap_or_default();
    }
    None
}

/// What the TURN rung prints for an answer.
fn describe_answer(answer: AllocateAnswer) -> String {
    match answer {
        AllocateAnswer::Allocated => "relay allocated".into(),
        AllocateAnswer::Refused(Some(401)) => "relay answered (asks for credentials)".into(),
        AllocateAnswer::Refused(Some(code)) => format!("relay answered with {code}"),
        AllocateAnswer::Refused(None) => "relay answered with an error and no code".into(),
    }
}

fn turn_rung(relay: &str) -> Outcome {
    let failed = |why: String| Outcome::Failed(Failure::other("TURN_NO_ANSWER", format!("the TURN relay {relay}: {why}")));
    let server = match crate::relay::resolve(relay) {
        Ok((server, RelayTransport::Udp)) => server,
        Ok((server, RelayTransport::Tcp)) => return turn_over_tcp(server).unwrap_or_else(|e| failed(e.to_string())),
        Err(e) => return Outcome::Failed(e),
    };
    let socket = match UdpSocket::bind(("0.0.0.0", 0)) {
        Ok(s) => s,
        Err(e) => return failed(format!("no UDP socket: {e}")),
    };
    let id = skydive_rtc::stun::transaction_id();
    let request = allocate_request(&id);
    let deadline = Instant::now() + RUNG_TIMEOUT;
    let mut buf = [0u8; 1500];
    while Instant::now() < deadline {
        let _ = socket.send_to(&request, server);
        let resend = (Instant::now() + Duration::from_millis(250)).min(deadline);
        while let Some(wait) = Some(resend.saturating_duration_since(Instant::now())).filter(|w| !w.is_zero()) {
            if socket.set_read_timeout(Some(wait)).is_err() {
                break;
            }
            if let Ok((n, from)) = socket.recv_from(&mut buf)
                && from == server
                && let Some(answer) = buf.get(..n).and_then(|d| allocate_answer(d, &id))
            {
                return Outcome::Ok(describe_answer(answer));
            }
        }
    }
    failed("no answer".into())
}

/// [`turn_rung`] for a relay reached over TCP.
fn turn_over_tcp(server: SocketAddr) -> io::Result<Outcome> {
    let mut stream = TcpStream::connect_timeout(&server, RUNG_TIMEOUT)?;
    stream.set_read_timeout(Some(RUNG_TIMEOUT))?;
    let id = skydive_rtc::stun::transaction_id();
    stream.write_all(&allocate_request(&id))?;
    let mut answer = vec![0u8; 20];
    stream.read_exact(&mut answer)?;
    let more = usize::from(u16::from_be_bytes([answer[2], answer[3]]));
    answer.resize(20 + more, 0);
    stream.read_exact(&mut answer[20..])?;
    match allocate_answer(&answer, &id) {
        Some(answer) => Ok(Outcome::Ok(describe_answer(answer))),
        None => Err(io::Error::new(io::ErrorKind::InvalidData, "what answered is not a TURN relay")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn time_left_reads_like_people_say_it() {
        assert_eq!(time_left(100, 60), "40 s left");
        assert_eq!(time_left(1000, 100), "15 min left");
        assert_eq!(time_left(10_000, 100), "2 h 45 min left");
        assert_eq!(time_left(5, 10), "0 s left");
    }

    /// An Allocate error response carrying ERROR-CODE `class`/`number`, after a SOFTWARE attribute
    /// of odd length (padded), so the walk must skip it.
    fn error_answer(id: &[u8; 12], class: u8, number: u8) -> Vec<u8> {
        let mut attrs = vec![0x80, 0x22, 0, 3, b'r', b'l', b'y', 0];
        attrs.extend_from_slice(&[0, 9, 0, 4, 0, 0, class, number]);
        let mut out = ALLOCATE_ERROR.to_be_bytes().to_vec();
        out.extend_from_slice(&u16::try_from(attrs.len()).unwrap_or_default().to_be_bytes());
        out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
        out.extend_from_slice(id);
        out.extend_from_slice(&attrs);
        out
    }

    #[test]
    fn only_a_401_asks_for_credentials() {
        let id = [3u8; 12];
        let say =
            |class, number| describe_answer(allocate_answer(&error_answer(&id, class, number), &id).unwrap_or(AllocateAnswer::Allocated));
        assert_eq!(say(4, 1), "relay answered (asks for credentials)");
        assert_eq!(say(4, 38), "relay answered with 438");
        assert_eq!(say(4, 37), "relay answered with 437");
    }

    #[test]
    fn a_chatgpt_token_inside_the_margin_is_expired() {
        let sign_in = |exp| ChatGptSignIn { access_token: "t".into(), account_id: None, exp: Some(exp) };
        assert!(sign_in(1000 + portos_cloud::EXPIRY_MARGIN_SECS).valid_at(1000).is_err());
        assert!(sign_in(1001 + portos_cloud::EXPIRY_MARGIN_SECS).valid_at(1000).is_ok());
    }

    #[test]
    fn the_turn_rung_reaches_a_relay_over_udp_and_over_tcp() {
        use skydive_turn::fake::FakeTurnServer;
        let say = |relay: &str| match turn_rung(relay) {
            Outcome::Ok(what) => what,
            Outcome::Failed(f) => format!("failed: {}", f.reason().unwrap_or_default()),
            Outcome::Skipped(_) => "skipped".into(),
        };
        let (udp, tcp) = (FakeTurnServer::spawn("u", "p"), FakeTurnServer::spawn_tcp("u", "p"));
        assert_eq!(say(&udp.addr().to_string()), "relay answered (asks for credentials)");
        assert_eq!(say(&format!("turn:{}?transport=tcp", tcp.addr())), "relay answered (asks for credentials)");
        let closed = tcp.addr();
        drop(tcp);
        assert_eq!(say(&format!("turn:{closed}?transport=tcp")), "failed: TURN_NO_ANSWER");
        assert_eq!(say("[::1]:3478"), "failed: RELAY_UNREACHABLE", "no IPv4 address");
        assert_eq!(say("relay"), "failed: USAGE");
    }

    #[test]
    fn an_allocate_answer_must_match_its_request() {
        let id = [7u8; 12];
        let req = allocate_request(&id);
        assert_eq!(req.len(), 28);
        let mut refused = req.clone();
        refused[0..2].copy_from_slice(&ALLOCATE_ERROR.to_be_bytes());
        assert_eq!(allocate_answer(&refused, &id), Some(AllocateAnswer::Refused(None)), "REQUESTED-TRANSPORT is no ERROR-CODE");
        assert_eq!(allocate_answer(&error_answer(&id, 4, 1), &id), Some(AllocateAnswer::Refused(Some(401))));
        let mut ok = req.clone();
        ok[0..2].copy_from_slice(&ALLOCATE_SUCCESS.to_be_bytes());
        assert_eq!(allocate_answer(&ok, &id), Some(AllocateAnswer::Allocated));
        assert_eq!(allocate_answer(&refused, &[8u8; 12]), None, "another request's answer");
        assert_eq!(allocate_answer(&req, &id), None, "the request itself");
        assert_eq!(allocate_answer(&[1, 2], &id), None);
    }
}
