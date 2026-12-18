//! The Wifedive plugin in a [`TestHome`], calling the fake Skydive server with the fake sign-in,
//! and a tap on the call's signalling (feature `skydive`). Test fixtures only: never shipped.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, Shutdown, SocketAddr, TcpListener, TcpStream};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;

use crate::{FAKE_ACCOUNT_ID, FAKE_TOKEN, TestHome, write_fake_codex_auth};

/// The plugin's release version, as `crates/portos-skydive/plugin/plugin.toml` says.
pub const WIFEDIVE_VERSION: &str = "0.1.0";
/// The instance [`TestHome::install_wifedive`] writes.
pub const WIFEDIVE_INSTANCE: &str = "wifedive";
/// The `analytics_endpoint` every test instance gets: loopback, where nothing listens, so a worker
/// built with the GA4 ids still never sends a test's usage statistics to Google.
pub const NO_ANALYTICS_ENDPOINT: &str = "http://127.0.0.1:9";

impl TestHome {
    /// Installs the Wifedive plugin with `worker` (the built `portos-skydive-worker`) and writes
    /// the `wifedive` instance, the primary display granted: its calls go to the server at `endpoint` (loopback) and sign in
    /// with a file holding the fake server's made-up token and account, named by `auth_file`. A
    /// debug build of the worker takes those as fake credentials, the only kind a loopback server
    /// may get; a release build refuses them there (`ENDPOINT_REFUSED`).
    #[allow(clippy::must_use_candidate)] // builder-style; the return is optional
    pub fn install_wifedive(&self, worker: &Path, endpoint: &str) -> &Self {
        let auth = self.wifedive_auth_file();
        write_fake_codex_auth(&auth).unwrap_or_else(|e| fail(&e));
        self.install_wifedive_release(worker, endpoint, Some(&auth))
    }

    /// As [`Self::install_wifedive`], but with no `auth_file`: the fake sign-in is
    /// `auth.json` in the returned folder, for the daemon's `CODEX_HOME`, which the runtime turns
    /// into the worker's `auth_file`.
    #[must_use]
    pub fn install_wifedive_with_codex_home(&self, worker: &Path, endpoint: &str) -> PathBuf {
        let codex_home = self.path().with_file_name("codex-home");
        std::fs::create_dir_all(&codex_home).unwrap_or_else(|e| fail(&e));
        write_fake_codex_auth(&codex_home.join("auth.json")).unwrap_or_else(|e| fail(&e));
        self.install_wifedive_release(worker, endpoint, None);
        codex_home
    }

    fn install_wifedive_release(&self, worker: &Path, endpoint: &str, auth_file: Option<&Path>) -> &Self {
        let src = Path::new(env!("CARGO_MANIFEST_DIR")).join("../portos-skydive/plugin");
        let dir = self.home.plugin_dir("wifedive", WIFEDIVE_VERSION);
        std::fs::create_dir_all(dir.join("bin")).unwrap_or_else(|e| fail(&e));
        for f in ["plugin.toml", "config.schema.json"] {
            std::fs::copy(src.join(f), dir.join(f)).unwrap_or_else(|e| fail(&e));
        }
        let exe = format!("portos-skydive-worker{}", std::env::consts::EXE_SUFFIX);
        std::fs::copy(worker, dir.join("bin").join(exe)).unwrap_or_else(|e| fail(&e));
        let quote = |s: &str| toml::Value::String(s.to_owned()).to_string();
        let mut body = format!(
            "schema_version = 1\n[instance]\nid = \"{WIFEDIVE_INSTANCE}\"\nplugin = \"wifedive\"\nversion = \"{WIFEDIVE_VERSION}\"\n[config]\nendpoint = {}\nanalytics_endpoint = {}\ndisplay = \"primary\"\n",
            quote(endpoint),
            quote(NO_ANALYTICS_ENDPOINT),
        );
        if let Some(auth) = auth_file {
            body += &["auth_file = ", &quote(&auth.to_string_lossy()), "\n"].concat();
        }
        std::fs::write(self.home.instances_dir().join(format!("{WIFEDIVE_INSTANCE}.toml")), body).unwrap_or_else(|e| fail(&e));
        self
    }

    /// The fake sign-in file [`Self::install_wifedive`] writes, beside the home.
    #[must_use]
    pub fn wifedive_auth_file(&self) -> PathBuf {
        self.path().with_file_name("wifedive-auth.json")
    }
}

/// A loopback relay in front of a fake server's signalling endpoint that keeps a copy of every
/// byte both ways, so a test learns the offer's and the answer's ICE credentials and can make
/// sure no log line carries them. Dropped, it closes its connections and joins its threads.
pub struct SignallingTap {
    endpoint: String,
    addr: SocketAddr,
    bytes: Arc<Capture>,
    stop: Arc<AtomicBool>,
    links: Arc<Mutex<Links>>,
    accept: Option<JoinHandle<()>>,
}

/// What the accept loop shares with the tap: the copied bytes, the stop flag and the links.
type Shared = (Arc<Capture>, Arc<AtomicBool>, Arc<Mutex<Links>>);

#[derive(Default)]
struct Capture {
    request: Mutex<Vec<u8>>,
    response: Mutex<Vec<u8>>,
}

/// The relayed connections: their sockets (to close them) and copying threads (to join them).
#[derive(Default)]
struct Links {
    sockets: Vec<TcpStream>,
    threads: Vec<JoinHandle<()>>,
}

impl SignallingTap {
    /// Relays to `upstream` (`http://<loopback address>/<path>`, as `FakeSkydive::endpoint`).
    #[must_use]
    pub fn start(upstream: &str) -> SignallingTap {
        let rest = upstream.strip_prefix("http://").unwrap_or_else(|| fail(&"the upstream is not http://"));
        let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
        let target: SocketAddr = authority.parse().unwrap_or_else(|e| fail(&e));
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap_or_else(|e| fail(&e));
        let addr = listener.local_addr().unwrap_or_else(|e| fail(&e));
        let (bytes, stop, links) = (Arc::default(), Arc::new(AtomicBool::new(false)), Arc::default());
        let shared = (Arc::clone(&bytes), Arc::clone(&stop), Arc::clone(&links));
        let accept = std::thread::spawn(move || relay_all(&listener, target, &shared));
        SignallingTap { endpoint: format!("http://{addr}/{path}"), addr, bytes, stop, links, accept: Some(accept) }
    }

    /// The URL to give the client instead of the fake server's.
    #[must_use]
    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    /// Whether the worker included the fixture authorization and account headers.
    #[must_use]
    pub fn used_fake_credentials(&self) -> bool {
        let seen = self.bytes.request.lock().unwrap_or_else(PoisonError::into_inner);
        let text = String::from_utf8_lossy(&seen);
        let head = text.split("\r\n\r\n").next().unwrap_or_default();
        let has = |name: &str, value: &str| {
            head.lines().filter_map(|line| line.split_once(':')).any(|(key, text)| key.eq_ignore_ascii_case(name) && text.trim() == value)
        };
        has("authorization", &format!("Bearer {FAKE_TOKEN}")) && has("chatgpt-account-id", FAKE_ACCOUNT_ID)
    }

    /// The `ice-ufrag` and `ice-pwd` values of every SDP relayed so far, offers and answers.
    ///
    /// # Panics
    /// If `require_both` is set and either direction lacks a username fragment or password.
    #[must_use]
    pub fn ice_credentials(&self, require_both: bool) -> Vec<String> {
        let mut values = Vec::new();
        for (direction, bytes) in [("offer", &self.bytes.request), ("answer", &self.bytes.response)] {
            let seen = bytes.lock().unwrap_or_else(PoisonError::into_inner);
            let text = String::from_utf8_lossy(&seen);
            for key in ["a=ice-ufrag:", "a=ice-pwd:"] {
                let before = values.len();
                values.extend(ice_values(&text, key).map(str::to_owned));
                assert!(!require_both || values.len() > before, "the relay did not capture {key} in the {direction}");
            }
        }
        values
    }
}

fn ice_values<'a>(text: &'a str, key: &str) -> impl Iterator<Item = &'a str> {
    text.match_indices(key)
        .filter_map(move |(at, _)| text[at + key.len()..].split(['\\', '\r', '\n', '"']).next())
        .filter(|value| !value.is_empty())
}

fn relay_all(listener: &TcpListener, target: SocketAddr, (bytes, stop, links): &Shared) {
    for client in listener.incoming() {
        if stop.load(Ordering::Acquire) {
            return;
        }
        let Ok(client) = client else { continue };
        let Ok(server) = TcpStream::connect(target) else { continue };
        let mut links = links.lock().unwrap_or_else(PoisonError::into_inner);
        for (from, to, request) in [(&client, &server, true), (&server, &client, false)] {
            let (Ok(from), Ok(to)) = (from.try_clone(), to.try_clone()) else { continue };
            let bytes = Arc::clone(bytes);
            links.threads.push(std::thread::spawn(move || {
                let direction = if request { &bytes.request } else { &bytes.response };
                copy(from, to, direction);
            }));
        }
        links.sockets.extend([client, server]);
    }
}

/// Copies `from` to `to`, keeping a copy, until `from` ends; then ends `to`'s writing side.
fn copy(mut from: TcpStream, mut to: TcpStream, bytes: &Mutex<Vec<u8>>) {
    let mut buf = [0u8; 8192];
    while let Ok(n) = from.read(&mut buf) {
        if n == 0 {
            break;
        }
        bytes.lock().unwrap_or_else(PoisonError::into_inner).extend_from_slice(&buf[..n]);
        if to.write_all(&buf[..n]).is_err() {
            break;
        }
    }
    let _ = to.shutdown(Shutdown::Write);
}

impl Drop for SignallingTap {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wakes the accept loop, which then sees `stop`.
        let _ = TcpStream::connect(self.addr);
        if let Some(accept) = self.accept.take() {
            let _ = accept.join();
        }
        let links = std::mem::take(&mut *self.links.lock().unwrap_or_else(PoisonError::into_inner));
        for socket in &links.sockets {
            let _ = socket.shutdown(Shutdown::Both);
        }
        for thread in links.threads {
            let _ = thread.join();
        }
    }
}

#[allow(clippy::panic)]
fn fail(e: &dyn std::fmt::Display) -> ! {
    panic!("test fixture setup failed: {e}")
}
