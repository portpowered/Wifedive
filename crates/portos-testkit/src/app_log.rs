//! A page server on loopback that keeps what the page posts to `/log`: the golden apps' own log
//! (wire Task 21, the G3 piano gate). `GET /` serves one page; `POST /log` takes a JSON object.
//!
//! It binds `127.0.0.1` on a port the OS picks. Each connection gets one answer and is closed
//! (`Connection: close`), on its own thread, so a browser's idle preconnected socket never holds
//! up a request; a connection that sends nothing ends at [`READ_TIMEOUT`]. Dropping the server
//! stops it and joins every thread it started.
//!
//! [`app_log_metrics`] is the `app_log` part of the golden recordings' metrics, for
//! the log this server kept.

use std::io::{self, Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use serde_json::{Map, Value, json};

/// How long a connection may take to send its request.
pub const READ_TIMEOUT: Duration = Duration::from_secs(2);
/// The largest request head and body taken.
const MAX_HEAD: usize = 16 * 1024;
const MAX_BODY: usize = 64 * 1024;

#[derive(Default)]
struct State {
    stop: AtomicBool,
    page_gets: AtomicU64,
    log: Mutex<Vec<Value>>,
    conns: Mutex<Vec<JoinHandle<()>>>,
}

/// The server. See the module docs.
pub struct AppLogServer {
    addr: SocketAddr,
    url: String,
    state: Arc<State>,
    accept: Option<JoinHandle<()>>,
}

impl AppLogServer {
    /// Serves `page` at `/` on `127.0.0.1`, a port the OS picks.
    ///
    /// # Errors
    /// The socket or the thread could not be made.
    pub fn start(page: impl Into<Arc<[u8]>>) -> io::Result<Self> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = listener.local_addr()?;
        let state = Arc::new(State::default());
        let st = Arc::clone(&state);
        let page = page.into();
        let accept = thread::Builder::new().name("app-log-accept".into()).spawn(move || accept(&listener, &st, &page))?;
        Ok(Self { addr, url: format!("http://{addr}/"), state, accept: Some(accept) })
    }

    /// The page's address, `http://127.0.0.1:<port>/`.
    #[must_use]
    pub fn url(&self) -> &str {
        &self.url
    }

    #[must_use]
    pub const fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// How many times the page was served.
    #[must_use]
    pub fn page_served(&self) -> u64 {
        self.state.page_gets.load(Ordering::Acquire)
    }

    /// Every object the page posted to `/log`, in order.
    #[must_use]
    pub fn log(&self) -> Vec<Value> {
        self.state.log.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }
}

impl Drop for AppLogServer {
    fn drop(&mut self) {
        self.state.stop.store(true, Ordering::Release);
        // Wakes the accept: it sees `stop` and ends.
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

fn accept(listener: &TcpListener, state: &Arc<State>, page: &Arc<[u8]>) {
    for conn in listener.incoming() {
        if state.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = conn else { continue };
        let st = Arc::clone(state);
        let page = Arc::clone(page);
        let spawned = thread::Builder::new().name("app-log-conn".into()).spawn(move || serve(stream, &st, &page));
        let mut conns = state.conns.lock().unwrap_or_else(PoisonError::into_inner);
        // Joins the finished ones as it goes, so the list stays short.
        let (done, running): (Vec<_>, Vec<_>) = std::mem::take(&mut *conns).into_iter().partition(JoinHandle::is_finished);
        *conns = running;
        conns.extend(spawned);
        drop(conns);
        for d in done {
            let _ = d.join();
        }
    }
}

/// One request: its method, path (without the query), query and body.
pub(crate) struct Request {
    pub method: String,
    pub path: String,
    pub query: String,
    pub body: Vec<u8>,
    pub head: String,
}

pub(crate) fn header<'a>(head: &'a str, name: &str) -> Option<&'a str> {
    head.lines().filter_map(|l| l.split_once(':')).find(|(k, _)| k.trim().eq_ignore_ascii_case(name)).map(|(_, v)| v.trim())
}

/// Reads one HTTP/1.1 request from `stream` (`None`: malformed, too large, or nothing came in
/// [`READ_TIMEOUT`]).
pub(crate) fn read_request(stream: &mut TcpStream) -> Option<Request> {
    stream.set_read_timeout(Some(READ_TIMEOUT)).ok()?;
    let mut buf = Vec::new();
    let mut chunk = [0u8; 4096];
    let head_end = loop {
        if let Some(i) = buf.windows(4).position(|w| w == b"\r\n\r\n") {
            break i + 4;
        }
        if buf.len() > MAX_HEAD {
            return None;
        }
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        buf.extend_from_slice(&chunk[..n]);
    };
    let head = String::from_utf8_lossy(&buf[..head_end]).into_owned();
    let mut first = head.lines().next()?.split(' ');
    let (method, target) = (first.next()?.to_owned(), first.next()?);
    let (path, query) = target.split_once('?').map_or((target, ""), |(p, q)| (p, q));
    let (path, query) = (path.to_owned(), query.to_owned());
    let length = header(&head, "content-length").and_then(|v| v.parse::<usize>().ok()).unwrap_or(0);
    if length > MAX_BODY {
        return None;
    }
    let mut body = buf[head_end..].to_vec();
    while body.len() < length {
        let n = stream.read(&mut chunk).ok().filter(|n| *n > 0)?;
        body.extend_from_slice(&chunk[..n]);
    }
    body.truncate(length);
    Some(Request { method, path, query, body, head })
}

fn serve(mut stream: TcpStream, state: &State, page: &[u8]) {
    let Some(req) = read_request(&mut stream) else { return };
    let (status, kind, body): (&str, &str, &[u8]) = match (req.method.as_str(), req.path.as_str()) {
        ("GET", "/") => {
            state.page_gets.fetch_add(1, Ordering::AcqRel);
            ("200 OK", "text/html; charset=utf-8", page)
        }
        ("POST", "/log") => match serde_json::from_slice::<Value>(&req.body) {
            Ok(v @ Value::Object(_)) => {
                state.log.lock().unwrap_or_else(PoisonError::into_inner).push(v);
                ("200 OK", "application/json", b"{\"ok\":true}")
            }
            _ => ("400 Bad Request", "text/plain", b"not a JSON object"),
        },
        _ => ("404 Not Found", "text/plain", b"not found"),
    };
    let head = format!(
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\nConnection: close\r\n\r\n",
        body.len()
    );
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body)).and_then(|()| stream.flush());
}

/// The reference's `app_log_metrics` for the piano's fields: `events`, `event_counts`
/// (`"<app>:<event>"`), `piano_notes` and `piano_distinct_notes` (sorted, empty ones left out),
/// over the objects the page posted (the reference's rows are `{"data": <posted>}`).
#[must_use]
pub fn app_log_metrics(rows: &[Value]) -> Value {
    let mut counts: Map<String, Value> = Map::new();
    let mut notes: Vec<Option<String>> = Vec::new();
    for r in rows {
        let field = |k: &str| r.get(k).and_then(Value::as_str).unwrap_or("?").to_owned();
        let (app, ev) = (field("app"), field("event"));
        let n = counts.get(&format!("{app}:{ev}")).and_then(Value::as_u64).unwrap_or(0);
        counts.insert(format!("{app}:{ev}"), json!(n + 1));
        if app == "piano" && ev == "note" {
            notes.push(r.get("note").and_then(Value::as_str).map(str::to_owned));
        }
    }
    let mut distinct: Vec<String> = notes.iter().flatten().filter(|n| !n.is_empty()).cloned().collect();
    distinct.sort();
    distinct.dedup();
    json!({"events": rows.len(), "event_counts": counts, "piano_notes": notes.len(), "piano_distinct_notes": distinct})
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const PAGE: &[u8] = b"<!doctype html><title>t</title>";

    fn request(addr: SocketAddr, text: &str) -> String {
        let mut s = TcpStream::connect(addr).unwrap();
        s.write_all(text.as_bytes()).unwrap();
        let mut out = String::new();
        s.read_to_string(&mut out).unwrap();
        out
    }

    fn post(addr: SocketAddr, path: &str, body: &str) -> String {
        request(
            addr,
            &format!("POST {path} HTTP/1.1\r\nHost: x\r\nContent-Type: application/json\r\nContent-Length: {}\r\n\r\n{body}", body.len()),
        )
    }

    #[test]
    fn it_serves_the_page_and_keeps_what_is_posted_to_log() {
        let server = AppLogServer::start(PAGE.to_vec()).unwrap();
        let addr = server.addr();
        assert_eq!(addr.ip(), Ipv4Addr::LOCALHOST);
        assert_ne!(addr.port(), 0);
        assert_eq!(server.url(), format!("http://127.0.0.1:{}/", addr.port()));
        let page = request(addr, "GET /?run=1 HTTP/1.1\r\nHost: x\r\n\r\n");
        assert!(page.starts_with("HTTP/1.1 200 OK") && page.ends_with("<!doctype html><title>t</title>"), "{page}");
        assert_eq!(server.page_served(), 1);
        assert!(post(addr, "/log", r#"{"app":"piano","event":"note","note":"C"}"#).starts_with("HTTP/1.1 200"));
        assert!(post(addr, "/log", "[1]").starts_with("HTTP/1.1 400"), "only objects");
        assert!(post(addr, "/log", "{nope").starts_with("HTTP/1.1 400"));
        assert!(request(addr, "GET /favicon.ico HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 404"));
        assert_eq!(server.log(), [json!({"app": "piano", "event": "note", "note": "C"})]);
        drop(server); // stops and joins every thread it started
    }

    /// A browser opens sockets it sends nothing on; another request is answered meanwhile.
    #[test]
    fn an_idle_connection_does_not_hold_up_a_request() {
        let server = AppLogServer::start(PAGE).unwrap();
        let idle = TcpStream::connect(server.addr()).unwrap();
        let started = std::time::Instant::now();
        assert!(request(server.addr(), "GET / HTTP/1.1\r\n\r\n").starts_with("HTTP/1.1 200"));
        assert!(started.elapsed() < READ_TIMEOUT, "answered before the idle socket timed out");
        drop(idle);
    }

    #[test]
    fn the_metrics_count_notes_as_the_reference_does() {
        let rows = [
            json!({"app": "piano", "event": "note", "note": "E", "key": "d"}),
            json!({"app": "piano", "event": "note", "note": "C"}),
            json!({"app": "piano", "event": "note", "note": "E"}),
            json!({"app": "piano", "event": "note"}),
            json!({"event": "other"}),
        ];
        let m = app_log_metrics(&rows);
        assert_eq!(m["events"], 5);
        assert_eq!(m["piano_notes"], 4, "a note without its name still counts");
        assert_eq!(m["piano_distinct_notes"], json!(["C", "E"]));
        assert_eq!(m["event_counts"], json!({"piano:note": 4, "?:other": 1}));
        assert_eq!(app_log_metrics(&[])["piano_notes"], 0);
    }
}
