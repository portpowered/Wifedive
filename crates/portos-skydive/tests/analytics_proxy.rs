//! W21 Analytics (plan §9.4): a test endpoint is never reached through a proxy, whatever loopback
//! address the config accepted (`127.0.0.2` except on macOS, which lacks that alias by default). The
//! proxy is set in the environment of a child copy of this test (setting it here would change the
//! environment of every test in this process); the child posts once, and this one checks the fake
//! endpoint took the request and the fake proxy saw no connection.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{Ipv4Addr, TcpListener};
use std::process::Command;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::{Duration, Instant};

use portos_skydive::analytics::post::{Destination, Http, Outcome, Post, Stop};
use portos_testkit::FakeGa;
use serde_json::json;

const CHILD: &str = "PORTOS_ANALYTICS_PROXY_CHILD";
const NAME: &str = "a_test_endpoint_is_never_reached_through_a_proxy";

/// A listener that only counts connections, for the proxy; stops and joins when dropped.
struct Proxy {
    port: u16,
    seen: Arc<AtomicUsize>,
    stop: Arc<AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

impl Proxy {
    fn start() -> Self {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let (seen, stop) = (Arc::new(AtomicUsize::new(0)), Arc::new(AtomicBool::new(false)));
        let (s, t) = (Arc::clone(&seen), Arc::clone(&stop));
        let thread = std::thread::spawn(move || {
            while !t.load(Ordering::Acquire) {
                match listener.accept() {
                    Ok(_) => drop(s.fetch_add(1, Ordering::AcqRel)),
                    Err(_) => std::thread::park_timeout(Duration::from_millis(10)),
                }
            }
        });
        Self { port, seen, stop, thread: Some(thread) }
    }
}

impl Drop for Proxy {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.thread().unpark();
            let _ = t.join();
        }
    }
}

#[test]
fn a_test_endpoint_is_never_reached_through_a_proxy() {
    if let Ok(endpoint) = std::env::var(CHILD) {
        let mut http = Http::new(&Destination::test(&endpoint)).unwrap();
        let (woken, never) = (tokio::sync::Notify::new(), || false);
        let events = [json!({"name": "wd_feature", "params": {"name": "screen"}})];
        let sent =
            http.post("0f0f0f0f-0000-4000-8000-000000000000", &events, Instant::now() + Duration::from_secs(5), &Stop::new(&woken, &never));
        assert_eq!(sent, Outcome::Taken);
        return;
    }
    let fake = FakeGa::start_on(if cfg!(target_os = "macos") { Ipv4Addr::LOCALHOST } else { Ipv4Addr::new(127, 0, 0, 2) }).unwrap();
    let proxy = Proxy::start();
    let at = format!("http://127.0.0.1:{}", proxy.port);
    let mut child = Command::new(std::env::current_exe().unwrap());
    child.args(["--exact", NAME, "--nocapture", "--test-threads", "1"]).env(CHILD, fake.endpoint());
    for var in ["HTTP_PROXY", "http_proxy", "HTTPS_PROXY", "https_proxy", "ALL_PROXY", "all_proxy"] {
        child.env(var, &at);
    }
    let out = child.env_remove("NO_PROXY").env_remove("no_proxy").output().unwrap();
    let said = format!("{}{}", String::from_utf8_lossy(&out.stdout), String::from_utf8_lossy(&out.stderr));
    assert!(out.status.success(), "{said}");
    assert!(said.contains("1 passed"), "the child ran the post: {said}");
    assert_eq!(proxy.seen.load(Ordering::Acquire), 0, "the proxy was used");
    assert_eq!(fake.requests().len(), 1, "the endpoint took the request directly");
}
