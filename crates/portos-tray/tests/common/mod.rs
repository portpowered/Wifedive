//! What the tray's page tests share: the page's server on a loopback port, answering each
//! connection on a thread of its own with the test's stand-in for the tray ([`Respond`]), and
//! [`answer`], which serves one request of the page as the tray's window does. The Wifedive steps'
//! drivers are in [`wifedive`].

#![allow(dead_code, clippy::unwrap_used, clippy::expect_used, clippy::panic)] // each test binary uses its part

pub mod wifedive;

use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;

use portos_tray::agents::Agents;
use portos_tray::page;
use portos_tray::settings::grok;
use serde_json::Value;

/// This synchronous window fixture stays open through verification and commit.
pub fn grok_key(
    cli: &portos_tray::portos::Cli,
    home: &portos_config::Home,
    key: &grok::Private,
    access: Option<portos_voice::grok::Access>,
) -> Value {
    let setup = access.is_none();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    match runtime.block_on(grok::verify_key(home, key, access)) {
        Ok(checked) => checked.commit(cli, setup),
        Err(state) => state,
    }
}

/// A test's stand-in for the tray: answers one connection of the page's.
pub trait Respond: Send + Sync + 'static {
    fn respond(&self, stream: TcpStream);
}

/// The page's server, on a loopback port; stops (and joins its threads) when dropped.
pub struct Server {
    pub port: u16,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Server {
    pub fn start<T: Respond>(tray: Arc<T>) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let stop = Arc::new(AtomicBool::new(false));
        let stopping = stop.clone();
        let thread = std::thread::spawn(move || {
            let mut served = Vec::new();
            for stream in listener.incoming() {
                if stopping.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(stream) = stream else { continue };
                let tray = tray.clone();
                served.push(std::thread::spawn(move || tray.respond(stream)));
            }
            for s in served {
                let _ = s.join();
            }
        });
        Self { port, stop, thread: Some(thread) }
    }
}

impl Drop for Server {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(("127.0.0.1", self.port));
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// Answers one request of the page: a `POST /ipc` body goes to `command` (the window's
/// `window.ipc`), and anything else is the page's own file, as the tray serves it.
pub fn answer(mut stream: TcpStream, agents: &Agents, command: impl FnOnce(&str) -> Value) {
    let mut reader = BufReader::new(stream.try_clone().unwrap());
    let mut line = String::new();
    if reader.read_line(&mut line).unwrap_or(0) == 0 {
        return;
    }
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next().unwrap_or("").to_owned(), parts.next().unwrap_or("/").to_owned());
    let mut length = 0;
    loop {
        let mut header = String::new();
        if reader.read_line(&mut header).unwrap_or(0) == 0 || header.trim().is_empty() {
            break;
        }
        if let Some((name, value)) = header.split_once(':')
            && name.eq_ignore_ascii_case("content-length")
        {
            length = value.trim().parse().unwrap_or(0);
        }
    }
    let mut body = vec![0; length];
    reader.read_exact(&mut body).unwrap();
    let path = target.split('?').next().unwrap_or("/");
    let (status, kind, bytes): (u16, &str, Vec<u8>) = if method == "POST" && path == "/ipc" {
        (200, "application/json", command(&String::from_utf8_lossy(&body)).to_string().into_bytes())
    } else {
        let file = page::serve(path, agents);
        (file.status, file.kind, file.body.into_owned())
    };
    let head = format!("HTTP/1.1 {status} X\r\nContent-Type: {kind}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", bytes.len());
    let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(&bytes));
}
