//! Serves the stream over HTTP on the local network, to one address only.

use std::io::{BufRead as _, BufReader, Read as _, Write as _};
use std::net::{IpAddr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use super::hls::Hls;

const TIMEOUT: Duration = Duration::from_secs(10);
const MAX_HEAD: u64 = 16 * 1024;
const MAX_CLIENTS: usize = 16;

struct Shared {
    hls: Arc<Mutex<Hls>>,
    /// The one address that is answered.
    to: IpAddr,
    /// What every path begins with: a secret, so that the address alone is not enough.
    prefix: String,
    stop: AtomicBool,
    clients: AtomicUsize,
    sent: AtomicU64,
}

/// The server. Dropping it stops it.
pub struct Server {
    shared: Arc<Shared>,
    address: SocketAddr,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start(host: IpAddr, port: u16, to: IpAddr, hls: Arc<Mutex<Hls>>) -> std::io::Result<Server> {
        let listener = TcpListener::bind((host, port))?;
        let address = listener.local_addr()?;
        let prefix = format!("/{}/", uuid::Uuid::new_v4().simple());
        let shared =
            Arc::new(Shared { hls, to, prefix, stop: AtomicBool::new(false), clients: AtomicUsize::new(0), sent: AtomicU64::new(0) });
        let accepting = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name("stream-serve".into()).spawn(move || accept(&listener, &accepting))?;
        Ok(Server { shared, address, thread: Some(thread) })
    }

    pub fn url(&self) -> String {
        format!("http://{}{}live.m3u8", self.address, self.shared.prefix)
    }

    /// Segments sent so far.
    pub fn sent(&self) -> u64 {
        self.shared.sent.load(Ordering::Relaxed)
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Wakes the thread that waits for a connection.
        let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn accept(listener: &TcpListener, shared: &Arc<Shared>) {
    for stream in listener.incoming() {
        if shared.stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(stream) = stream else {
            // Such as too many open files: not a wait for state, only not a busy loop.
            std::thread::sleep(Duration::from_millis(50));
            continue;
        };
        if stream.peer_addr().map(|a| a.ip().to_canonical()).ok() != Some(shared.to) {
            continue;
        }
        if shared.clients.fetch_add(1, Ordering::AcqRel) >= MAX_CLIENTS {
            shared.clients.fetch_sub(1, Ordering::AcqRel);
            continue;
        }
        let serving = Arc::clone(shared);
        let started = std::thread::Builder::new().name("stream-client".into()).spawn(move || {
            if let Err(e) = answer(&stream, &serving) {
                tracing::debug!(error = %e, "a player's request ended early");
            }
            serving.clients.fetch_sub(1, Ordering::AcqRel);
        });
        if started.is_err() {
            shared.clients.fetch_sub(1, Ordering::AcqRel);
        }
    }
}

/// Answers one request and closes the connection.
fn answer(mut stream: &TcpStream, shared: &Shared) -> std::io::Result<()> {
    stream.set_read_timeout(Some(TIMEOUT))?;
    stream.set_write_timeout(Some(TIMEOUT))?;
    let mut head = BufReader::new(stream).take(MAX_HEAD);
    let mut request = String::new();
    head.read_line(&mut request)?;
    let mut line = String::new();
    while head.read_line(&mut line)? > 2 {
        line.clear();
    }
    let mut words = request.split_whitespace();
    let (method, path) = (words.next().unwrap_or(""), words.next().unwrap_or(""));
    let (status, kind, body) = match method {
        "OPTIONS" => ("204 No Content", "text/plain", Arc::default()),
        "GET" | "HEAD" => match find(path, shared) {
            Some((kind, body)) => ("200 OK", kind, body),
            None => ("404 Not Found", "text/plain", Arc::default()),
        },
        _ => ("405 Method Not Allowed", "text/plain", Arc::default()),
    };
    // The player is a page of Google's, so it needs leave to read this (CORS).
    write!(
        stream,
        "HTTP/1.1 {status}\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nCache-Control: no-store\r\n\
         Access-Control-Allow-Origin: *\r\nAccess-Control-Allow-Headers: *\r\nAccess-Control-Allow-Private-Network: true\r\nConnection: close\r\n\r\n",
        body.len()
    )?;
    if method == "GET" {
        stream.write_all(&body)?;
        if kind == SEGMENT {
            shared.sent.fetch_add(1, Ordering::Relaxed);
        }
    }
    stream.flush()
}

const SEGMENT: &str = "video/mp2t";

fn find(path: &str, shared: &Shared) -> Option<(&'static str, Arc<Vec<u8>>)> {
    let name = path.strip_prefix(&shared.prefix)?;
    let hls = shared.hls.lock().unwrap_or_else(PoisonError::into_inner);
    if name == "live.m3u8" {
        return Some(("application/vnd.apple.mpegurl", Arc::new(hls.playlist()?.into_bytes())));
    }
    Some((SEGMENT, hls.segment(name.strip_suffix(".ts")?.parse().ok()?)?))
}
