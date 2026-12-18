//! A fake GA4 Measurement Protocol endpoint on loopback, for Wifedive's usage statistics (W21,
//! Skydive Windows plan §9.4): tests point the plugin's `analytics_endpoint` at
//! [`FakeGa::endpoint`] and read back every request it took. No test reaches Google.
//!
//! `POST /mp/collect` and `POST /debug/mp/collect` take a JSON body and answer `204` (as Google
//! does), unless [`FakeGa::fail_next`] asked for failures, which answer `500`, [`FakeGa::hang`]
//! asked it to take requests and never answer (until the client closes the connection, which
//! [`FakeGa::closed`] counts, or the fake is dropped), or [`FakeGa::redirect_to`] asked it to answer
//! `307` to another address. Each connection gets
//! one answer and is closed, on its own thread; dropping the server stops it and joins every
//! thread it started.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant, SystemTime};

use serde_json::Value;

use crate::app_log::{header, read_request};

/// One request the fake took.
#[derive(Debug, Clone, PartialEq)]
pub struct GaRequest {
    /// `/mp/collect` or `/debug/mp/collect`.
    pub path: String,
    /// The query, `measurement_id=…&api_secret=…`.
    pub query: String,
    /// The JSON body: `{client_id, non_personalized_ads, events: [{name, params}]}`.
    pub body: Value,
    /// Whether it was answered `204` (false: one of the failures asked for).
    pub accepted: bool,
    /// The worker's request deadline on the shared wall clock, set only by test builds.
    pub deadline: Option<Duration>,
}

impl GaRequest {
    /// The body's events.
    #[must_use]
    pub fn events(&self) -> Vec<Value> {
        self.body["events"].as_array().cloned().unwrap_or_default()
    }
}

#[derive(Default)]
struct State {
    stop: AtomicBool,
    fail: AtomicU32,
    hang: AtomicBool,
    /// Hung connections the client closed.
    closed: AtomicUsize,
    /// How long each of them was held before the client closed it.
    held: Mutex<Vec<(Duration, Duration)>>,
    /// Where requests are redirected, if anywhere.
    redirect: Mutex<Option<String>>,
    requests: Mutex<Vec<GaRequest>>,
    conns: Mutex<Vec<JoinHandle<()>>>,
}

/// The fake. See the module docs.
pub struct FakeGa {
    addr: SocketAddr,
    state: Arc<State>,
    accept: Option<JoinHandle<()>>,
}

impl FakeGa {
    /// Listens on `127.0.0.1`, a port the OS picks.
    ///
    /// # Errors
    /// The socket or the thread could not be made.
    pub fn start() -> io::Result<Self> {
        Self::start_on(Ipv4Addr::LOCALHOST)
    }

    /// Listens on `ip` (a loopback address, such as `127.0.0.2`), a port the OS picks.
    ///
    /// # Errors
    /// The socket or the thread could not be made.
    pub fn start_on(ip: Ipv4Addr) -> io::Result<Self> {
        let listener = TcpListener::bind((ip, 0))?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State::default());
        let st = Arc::clone(&state);
        let accept = thread::Builder::new().name("fake-ga-accept".into()).spawn(move || accept(&listener, &st))?;
        Ok(Self { addr, state, accept: Some(accept) })
    }

    /// What `analytics_endpoint` takes: `http://127.0.0.1:<port>`.
    #[must_use]
    pub fn endpoint(&self) -> String {
        format!("http://{}", self.addr)
    }

    /// The next `n` requests are answered `500`.
    pub fn fail_next(&self, n: u32) {
        self.state.fail.store(n, Ordering::Release);
    }

    /// From now on each request is taken (and listed, not accepted) but never answered, until the
    /// fake is dropped: a server that hangs.
    pub fn hang(&self) {
        self.state.hang.store(true, Ordering::Release);
    }

    /// From now on each request is answered `307 Temporary Redirect` to `base` (another server's
    /// [`Self::endpoint`]), with the same path and query; it is listed, not accepted.
    pub fn redirect_to(&self, base: &str) {
        *self.state.redirect.lock().unwrap_or_else(PoisonError::into_inner) = Some(base.to_owned());
    }

    /// How many hung requests the client gave up on, closing the connection.
    #[must_use]
    pub fn closed(&self) -> usize {
        self.state.closed.load(Ordering::Acquire)
    }

    /// How long each hung request the client gave up on was held, from its arrival to the close.
    #[must_use]
    pub fn held_for(&self) -> Vec<Duration> {
        self.state.held.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(held, _)| *held).collect()
    }

    /// When each hung connection closed, on the same clock as [`GaRequest::deadline`].
    #[must_use]
    pub fn closed_at(&self) -> Vec<Duration> {
        self.state.held.lock().unwrap_or_else(PoisonError::into_inner).iter().map(|(_, closed)| *closed).collect()
    }

    /// Every request taken, in order.
    #[must_use]
    pub fn requests(&self) -> Vec<GaRequest> {
        self.state.requests.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    /// Every event of every accepted request, in order.
    #[must_use]
    pub fn events(&self) -> Vec<Value> {
        self.requests().iter().filter(|r| r.accepted).flat_map(GaRequest::events).collect()
    }

    /// Waits until `done` holds for the requests taken, at most `timeout`; the requests then.
    #[must_use]
    pub fn wait_for(&self, timeout: Duration, done: impl Fn(&[GaRequest]) -> bool) -> Option<Vec<GaRequest>> {
        let deadline = Instant::now() + timeout;
        loop {
            let requests = self.requests();
            if done(&requests) {
                return Some(requests);
            }
            if Instant::now() >= deadline {
                return None;
            }
            thread::yield_now();
            thread::park_timeout(Duration::from_millis(10));
        }
    }
}

impl Drop for FakeGa {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        let _ = TcpStream::connect(self.addr);
        if let Some(a) = self.accept.take() {
            let _ = a.join();
        }
        let conns = std::mem::take(&mut *self.state.conns.lock().unwrap_or_else(PoisonError::into_inner));
        for c in conns {
            let _ = c.join();
        }
    }
}

fn accept(listener: &TcpListener, state: &Arc<State>) {
    for conn in listener.incoming() {
        if state.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = conn else { continue };
        let st = Arc::clone(state);
        let spawned = thread::Builder::new().name("fake-ga-conn".into()).spawn(move || serve(stream, &st));
        let mut conns = state.conns.lock().unwrap_or_else(PoisonError::into_inner);
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *conns).into_iter().partition(JoinHandle::is_finished);
        *conns = running;
        conns.extend(spawned);
        drop(conns);
        for d in done {
            let _ = d.join();
        }
    }
}

fn serve(mut stream: TcpStream, state: &State) {
    let Some(req) = read_request(&mut stream) else { return };
    let collect = req.method == "POST" && (req.path == "/mp/collect" || req.path == "/debug/mp/collect");
    let status = match serde_json::from_slice::<Value>(&req.body) {
        Ok(body) if collect => {
            let hang = state.hang.load(Ordering::Acquire);
            let redirect = state.redirect.lock().unwrap_or_else(PoisonError::into_inner).clone();
            let location = redirect.map(|base| format!("{base}{}?{}", req.path, req.query));
            let failing =
                hang || location.is_some() || state.fail.try_update(Ordering::AcqRel, Ordering::Acquire, |n| n.checked_sub(1)).is_ok();
            let mut requests = state.requests.lock().unwrap_or_else(PoisonError::into_inner);
            let deadline = header(&req.head, "x-portos-test-deadline-ms").and_then(|value| value.parse().ok()).map(Duration::from_millis);
            requests.push(GaRequest { path: req.path, query: req.query, body, accepted: !failing, deadline });
            drop(requests);
            if hang {
                return wait_for_close(&mut stream, state);
            }
            if let Some(location) = location {
                let head =
                    format!("HTTP/1.1 307 Temporary Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
                let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.flush());
                return;
            }
            if failing { "500 Internal Server Error" } else { "204 No Content" }
        }
        _ if collect => "400 Bad Request",
        _ => "404 Not Found",
    };
    let head = format!("HTTP/1.1 {status}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.flush());
}

/// A hung request: reads until the client closes the connection (counted) or the fake stops.
fn wait_for_close(stream: &mut TcpStream, state: &State) {
    let arrived = Instant::now();
    let _ = stream.set_read_timeout(Some(Duration::from_millis(20)));
    let mut buf = [0u8; 256];
    while !state.stop.load(Ordering::Acquire) {
        match stream.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
    if !state.stop.load(Ordering::Acquire) {
        let closed = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
        state.held.lock().unwrap_or_else(PoisonError::into_inner).push((arrived.elapsed(), closed));
        state.closed.fetch_add(1, Ordering::AcqRel);
    }
}

/// The duration buckets §9.4 allows.
pub const DURATION_BUCKETS: [&str; 10] = ["none", "<1s", "1-3s", "3-10s", "10-30s", "30-60s", "1-3m", "3-10m", "10-30m", "30m+"];
/// The count buckets §9.4 allows.
pub const COUNT_BUCKETS: [&str; 8] = ["0", "1", "2-5", "6-10", "11-25", "26-50", "51-100", "101+"];
/// The tool families of `wd_tools`, in order.
pub const TOOL_FAMILIES: [&str; 11] =
    ["pointer", "keyboard", "text", "scroll", "drag", "ink", "inspect", "review", "spotlight", "sleep", "memory"];

/// What a parameter may hold.
#[derive(Clone, Copy)]
enum Allowed {
    Duration,
    Count,
    Labels(&'static [&'static str]),
    Step,
    Version,
    ErrorCode,
}

/// §9.4's event table, written out here from the plan (not from the plugin's code): each event's
/// own parameters, and whether each must be there.
fn table(name: &str) -> Option<Vec<(&'static str, Allowed, bool)>> {
    use Allowed::{Count, Duration, ErrorCode, Labels, Step, Version};
    Some(match name {
        "wd_install" => vec![],
        "wd_update" => vec![("from_version", Version, true)],
        "wd_setup_step" => {
            vec![("step", Step, true), ("outcome", Labels(&["done", "skipped", "failed", "quit"]), true), ("error_code", ErrorCode, false)]
        }
        "wd_setup_complete" => vec![("duration_bucket", Duration, true)],
        "wd_session_start" => {
            vec![("trigger", Labels(&["click", "talk", "wake_word", "hotkey", "cli"]), true), ("input", Labels(&["voice", "text"]), true)]
        }
        "wd_session_end" => vec![
            ("reason", Labels(&["user", "hangup", "server", "error"]), true),
            ("error_code", ErrorCode, false),
            ("duration_bucket", Duration, true),
            ("commands_bucket", Count, true),
            ("interrupts_bucket", Count, true),
            ("talk_to_listening_bucket", Duration, true),
            ("first_audio_bucket", Duration, true),
        ],
        "wd_tools" => TOOL_FAMILIES.iter().map(|t| (*t, Count, true)).collect(),
        "wd_error" => vec![("error_code", ErrorCode, true)],
        "wd_feature" => vec![("name", Labels(&["tasks_and_notes", "screen", "report_problem", "hotkey_on", "hotkey_off"]), true)],
        _ => return None,
    })
}

fn version(v: &str) -> bool {
    let parts: Vec<&str> = v.split('.').collect();
    parts.len() == 3 && parts.iter().all(|p| !p.is_empty() && p.bytes().all(|b| b.is_ascii_digit()))
}

fn allowed(a: Allowed, v: &Value) -> bool {
    match a {
        Allowed::Duration => v.as_str().is_some_and(|s| DURATION_BUCKETS.contains(&s)),
        Allowed::Count => v.as_str().is_some_and(|s| COUNT_BUCKETS.contains(&s)),
        Allowed::Labels(labels) => v.as_str().is_some_and(|s| labels.contains(&s)),
        Allowed::Step => v.as_u64().is_some_and(|n| (1..=7).contains(&n)),
        Allowed::Version => v.as_str().is_some_and(version),
        // A typed reason: capitals, digits and underscores, never free text.
        Allowed::ErrorCode => v.as_str().is_some_and(|s| {
            s.len() <= 40
                && s.bytes().next().is_some_and(|b| b.is_ascii_uppercase())
                && s.bytes().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || b == b'_')
        }),
    }
}

/// Checks one sent event (`{name, params}`) against §9.4's table: a declared name, the common
/// parameters (`app_version`, `os_build`, `arch`, `channel`), each own parameter declared and
/// present when required, and every value one the table allows (labels, buckets, a step 1–7, a
/// version, a typed error code).
///
/// # Errors
/// What is wrong, naming the event and the parameter.
pub fn check_event(event: &Value) -> Result<(), String> {
    let name = event["name"].as_str().ok_or_else(|| format!("no name: {event}"))?;
    let own = table(name).ok_or_else(|| format!("{name}: not an event of the table"))?;
    let params = event["params"].as_object().ok_or_else(|| format!("{name}: no params"))?;
    if event.as_object().is_some_and(|o| o.len() != 2) {
        return Err(format!("{name}: keys besides name and params"));
    }
    for (k, v) in params {
        let ok = match k.as_str() {
            "app_version" => v.as_str().is_some_and(version),
            "os_build" => v.as_str().is_some_and(|b| !b.is_empty() && b.bytes().all(|c| c.is_ascii_digit())),
            "arch" => v.as_str().is_some_and(|a| ["x86_64", "aarch64", "x86"].contains(&a)),
            "channel" => v.as_str().is_some_and(|c| ["release", "prerelease"].contains(&c)),
            _ => own.iter().find(|(p, _, _)| p == k).is_some_and(|(_, a, _)| allowed(*a, v)),
        };
        if !ok {
            return Err(format!("{name}: {k} = {v} is not declared"));
        }
    }
    for (p, _, required) in &own {
        if *required && !params.contains_key(*p) {
            return Err(format!("{name}: {p} is missing"));
        }
    }
    for p in ["app_version", "arch", "channel"] {
        if !params.contains_key(p) {
            return Err(format!("{name}: {p} is missing"));
        }
    }
    Ok(())
}

/// Checks a request: the body is `{client_id, non_personalized_ads: true, events}` with a random
/// (version 4 UUID) `client_id`, 1 to 25 events, each passing [`check_event`].
///
/// # Errors
/// What is wrong.
pub fn check_request(r: &GaRequest) -> Result<(), String> {
    let o = r.body.as_object().ok_or("the body is not an object")?;
    let mut keys: Vec<&str> = o.keys().map(String::as_str).collect();
    keys.sort_unstable();
    if keys != ["client_id", "events", "non_personalized_ads"] {
        return Err(format!("body keys {keys:?}"));
    }
    if r.body["non_personalized_ads"] != true {
        return Err("non_personalized_ads is not true".into());
    }
    if !r.body["client_id"].as_str().is_some_and(uuid_v4) {
        return Err(format!("client_id {} is not a random UUID", r.body["client_id"]));
    }
    let events = r.events();
    if events.is_empty() || events.len() > 25 {
        return Err(format!("{} events in one request", events.len()));
    }
    events.iter().try_for_each(check_event)
}

/// `xxxxxxxx-xxxx-4xxx-[89ab]xxx-xxxxxxxxxxxx`, lowercase hex.
#[must_use]
pub fn uuid_v4(s: &str) -> bool {
    let groups: Vec<&str> = s.split('-').collect();
    let hex = |g: &str| g.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b));
    groups.iter().map(|g| g.len()).eq([8, 4, 4, 4, 12])
        && groups.iter().all(|g| hex(g))
        && groups[2].starts_with('4')
        && groups[3].starts_with(['8', '9', 'a', 'b'])
}
