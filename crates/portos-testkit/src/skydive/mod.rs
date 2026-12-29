//! A fake Skydive server on loopback, for every Skydive test that must run
//! offline: [`FakeSkydive`] answers `POST /realtime/sd`, runs a str0m
//! answerer (ICE-lite, DTLS client, like the real server) and plays a
//! [`Script`] over the data channel. [`Peer`] and [`FakeServer`] are the
//! lower-level pieces (a canned HTTP reply per request, a peer that echoes)
//! the transport crate's own tests use.
//!
//! Nothing listens on a fixed port and nothing leaves 127.0.0.1. Dropping a
//! [`FakeSkydive`] stops and joins its threads.

#![allow(clippy::unwrap_used, clippy::expect_used)]

mod history;
mod http;
mod nal;
mod peer;
mod steps;

/// The revision of a first-run snapshot (`portos_skydive_transport::profile::FIRST_RUN_REVISION`; the testkit does not depend on that crate).
const FIRST_RUN_REVISION: u64 = 0;

use std::net::{Ipv4Addr, SocketAddr};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;
use std::time::Duration;

use serde_json::{Value, json};

pub use http::{FakeServer, Reply, Request};
pub use nal::{nal_types, stime_ntp_ms};
pub use peer::{AudioOut, AudioSeen, BinaryOut, Peer, PeerScript, Seen, TextOut, VideoSeen};

use steps::{DEFAULT_AWAIT, Driver};

/// The member `received()` adds to every client message: milliseconds
/// since the call started, when the fake read it.
pub const STAMP_KEY: &str = "_recv_ms";
/// The account id test credentials carry (`FakeCredentials::dummy`).
pub use crate::FAKE_ACCOUNT_ID;
pub use crate::FAKE_SESSION_ID;
/// The token test credentials carry (`FakeCredentials::dummy`).
pub use crate::FAKE_TOKEN;
/// Every fake secret, for scans of logs and output for leaks (I13).
pub const FAKE_SECRETS: [&str; 3] = [FAKE_SESSION_ID, FAKE_ACCOUNT_ID, FAKE_TOKEN];

/// Bounded gzip decoder supplied by the caller for [`Step::AwaitHistory`].
pub type InflatePage = fn(&[u8], usize) -> std::io::Result<Vec<u8>>;

/// One step of a [`Script`], played in order.
#[derive(Debug, Clone)]
pub enum Step {
    /// `session.created`, once the channel is open and video flows (the
    /// real server's gate); it echoes the history the client offered.
    SessionCreated,
    /// `session.created` as soon as the channel is open, video or not: for a whole program whose
    /// first picture a loaded machine can make later than the client waits for the session.
    SessionCreatedBeforeVideo,
    /// Send this message.
    Send(Value),
    /// Send an inline memory update with its first task linked to the latest
    /// typed submission. Use after awaiting the client's text.
    SendForSubmission(Value),
    /// Send this `computer.commands` batch once a video frame with an STIME has arrived, every
    /// update stamped as the real server stamps it: `input_video_capture_ntp_ms` is the STIME of
    /// a recent frame (the client judges freshness by it). Only a frame that arrived after
    /// `session.created` went and after the last `AwaitClient` was met counts: the real server's
    /// model acts on what it saw after the client spoke, never on the frame that opened the
    /// session, which the client captured before its session was open (and so dropped the mark
    /// of). On loopback the fake answers within a millisecond, so without this that first frame
    /// could be the newest. The frame is the newest one a later frame has followed
    /// ([`Seen::settled_stime`]): the real server answers long after a frame's mark reached the
    /// client's loop, while the fake could answer before the newest frame's mark had.
    SendFresh(Value),
    /// Send this `computer.commands` batch stamped with the newest STIME as the last
    /// `AwaitClient` was met: a frame from before the client's last message (a real server may
    /// act on what its model saw before the client spoke). It must be newer than the frame that
    /// opened the session, whose mark the client dropped; if no frame came in between the script
    /// stops with an error.
    SendStampedBeforeClient(Value),
    /// Wait for a client message whose `type` is `type_`. If none arrives
    /// within `timeout` the script stops and [`FakeSkydive::script_error`]
    /// says why.
    AwaitClient { type_: String, timeout: Duration },
    /// Check a binary page-zero response against the opening offer before proceeding.
    /// Supply a bounded gzip decoder so the fixture needs no codec dependency.
    AwaitHistory { inflate: InflatePage },
    /// Send `session.closed`.
    Close,
    /// Send `session.closed` with this reason.
    CloseFor(&'static str),
    /// Refuse the client's saved history as the live server refuses a fresh install's items: ask
    /// for page 0 at the offered revision, and once a history frame has come back, send `error`
    /// (`protocol_error`, "Invalid session stream.") and `session.closed` (`protocol_error`). If no
    /// frame comes the script stops with an error.
    RefuseHistory,
    /// As [`Step::RefuseHistory`], but once a history frame has come back the server only sends
    /// `session.closed` with a reason too long to keep, so the client sees a server close with no
    /// code: a close that is not a refusal.
    CloseAfterHistory,
}

/// What the fake server does after the call is up.
#[derive(Debug, Clone, Default)]
pub struct Script {
    pub steps: Vec<Step>,
    /// Answer every `input.text.append` with `input.accepted`.
    pub accept_text: bool,
}

impl Script {
    /// `session.created`, then every typed text is acknowledged as
    /// `input.accepted` with the text's event id.
    #[must_use]
    pub fn input_text() -> Script {
        Script { steps: vec![Step::SessionCreated], accept_text: true }
    }

    /// `session.created`; on the typed text a `memory.update` (the real server's body, its lists
    /// named `tasks`, `items` and `files`), a
    /// `computer.commands` batch with one `press "a"` stamped with the
    /// newest frame's STIME ([`Step::SendFresh`]), a second `memory.update`
    /// (on the first's revision), then it waits for the client's results.
    #[must_use]
    pub fn press_a() -> Script {
        Self::press_a_with(Step::SendFresh)
    }

    /// [`Self::press_a`] with the batch sent as it is, with no capture time
    /// ([`Step::Send`]): a client must refuse it as `stale_context` and
    /// press nothing (no timestamp is never fresh).
    #[must_use]
    pub fn press_a_unstamped() -> Script {
        Self::press_a_with(Step::Send)
    }

    /// [`Self::press_a`] with the batch stamped with a frame from before the client's text
    /// ([`Step::SendStampedBeforeClient`]): still fresh, so a client must press `a`. The text must
    /// go once a frame newer than the one `session.created` went on has arrived.
    #[must_use]
    pub fn press_a_stamped_before_text() -> Script {
        Self::press_a_with(Step::SendStampedBeforeClient)
    }

    fn press_a_with(send: fn(Value) -> Step) -> Script {
        let memory = |id: &str, base: u64| {
            json!({"type": "memory.update", "event_id": format!("event_{id}"),
                "update": {"update_id": id, "base_revision": base, "next_task_id": 1, "tasks": [], "delete_task_ids": [],
                    "items": [], "files": [], "delete_file_ids": []}})
        };
        let commands = json!({"type": "computer.commands", "event_id": "event_commands", "batch_seq": 1, "updates": [
            {"op": "ready", "command_id": "cmd_press_a", "command": {"type": "computer.press", "character": "a"}}]});
        Script {
            steps: vec![
                Step::SessionCreated,
                await_client("input.text.append"),
                Step::Send(memory("upd_before", FIRST_RUN_REVISION)),
                send(commands),
                Step::Send(memory("upd_after", FIRST_RUN_REVISION + 1)),
                await_client("computer.command.results"),
            ],
            accept_text: false,
        }
    }
}

fn await_client(type_: &str) -> Step {
    Step::AwaitClient { type_: type_.to_owned(), timeout: DEFAULT_AWAIT }
}

/// The fake Skydive server. One session per supplied script.
pub struct FakeSkydive {
    endpoint: String,
    seen: Arc<Mutex<Seen>>,
    requests: Arc<Mutex<Vec<Value>>>,
    pushed: Arc<Mutex<Vec<String>>>,
    audio_out: AudioOut,
    binary_out: BinaryOut,
    offers: Arc<AtomicUsize>,
    stop: Option<tokio::sync::oneshot::Sender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl FakeSkydive {
    /// Binds a loopback port and serves `script`.
    #[must_use]
    pub fn start(script: Script) -> FakeSkydive {
        Self::start_sessions([script])
    }

    /// Runs consecutive calls on one endpoint, with a fresh script and peer for each offer.
    #[must_use]
    pub fn start_sessions(scripts: impl IntoIterator<Item = Script>) -> FakeSkydive {
        let scripts: Vec<_> = scripts.into_iter().collect();
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        listener.set_nonblocking(true).unwrap();
        let addr = listener.local_addr().unwrap();
        let seen = Arc::new(Mutex::new(Seen::default()));
        let requests = Arc::new(Mutex::new(Vec::new()));
        let pushed = Arc::new(Mutex::new(Vec::new()));
        let audio_out = AudioOut::default();
        let binary_out = BinaryOut::default();
        let offers = Arc::new(AtomicUsize::new(0));
        let (stop, stopped) = tokio::sync::oneshot::channel();
        let shared = Shared {
            seen: Arc::clone(&seen),
            requests: Arc::clone(&requests),
            pushed: Arc::clone(&pushed),
            audio_out: Arc::clone(&audio_out),
            offers: Arc::clone(&offers),
            binary_out: binary_out.clone(),
        };
        let thread = std::thread::spawn(move || serve(listener, scripts, shared, stopped));
        FakeSkydive {
            endpoint: endpoint_url(addr),
            seen,
            requests,
            pushed,
            audio_out,
            binary_out,
            offers,
            stop: Some(stop),
            thread: Some(thread),
        }
    }

    /// The offered snapshot, history and optional `instant_connect` flag from accepted POSTs, in order.
    #[must_use]
    pub fn offered_memory(&self, index: usize) -> Option<Value> {
        self.requests.lock().unwrap().get(index).cloned()
    }

    /// The signalling URL to give the client as `Profile::endpoint`.
    #[must_use]
    pub fn endpoint(&self) -> String {
        self.endpoint.clone()
    }

    /// What the client sent over the data channel, parsed, each with a
    /// [`STAMP_KEY`] member: milliseconds since the call started.
    #[must_use]
    pub fn received(&self) -> Vec<Value> {
        let seen = self.seen.lock().unwrap();
        seen.texts
            .iter()
            .zip(&seen.text_at)
            .map(|(text, at)| {
                let mut value = serde_json::from_str(text).unwrap_or_else(|_| json!({"raw": text}));
                if let Some(object) = value.as_object_mut() {
                    object.insert(STAMP_KEY.into(), json!(u64::try_from(at.as_millis()).unwrap_or(u64::MAX)));
                }
                value
            })
            .collect()
    }

    /// Sends `message` to the client as soon as the channel is open.
    pub fn push(&self, message: Value) {
        self.pushed.lock().unwrap().push(message.to_string());
    }

    /// Queues binary data-channel frames for the client.
    pub fn send_binary(&self, frames: impl IntoIterator<Item = Vec<u8>>) {
        self.binary_out.lock().unwrap().extend(frames);
    }

    /// Queues Opus packets for the client: sent in order once the call is
    /// up, one every 20 ms, RTP times 960 apart.
    pub fn send_audio(&self, packets: impl IntoIterator<Item = Vec<u8>>) {
        self.audio_out.lock().unwrap().extend(packets);
    }

    /// The audio packets received so far (sequence number, RTP time, arrival).
    #[must_use]
    pub fn audio(&self) -> Vec<AudioSeen> {
        self.seen.lock().unwrap().audio.clone()
    }

    /// The video frames received so far.
    #[must_use]
    pub fn video_frames(&self) -> Vec<VideoSeen> {
        self.seen.lock().unwrap().frames.clone()
    }

    /// Everything the peer saw (a copy).
    #[must_use]
    pub fn seen(&self) -> Seen {
        self.seen.lock().unwrap().clone()
    }

    /// How many offers (`POST`s) arrived, the refused second ones included.
    #[must_use]
    pub fn offers(&self) -> usize {
        self.offers.load(Ordering::SeqCst)
    }

    /// Whether every step of the script has been played.
    #[must_use]
    pub fn script_finished(&self) -> bool {
        self.seen.lock().unwrap().script_finished
    }

    /// Why the script stopped early, if it did.
    #[must_use]
    pub fn script_error(&self) -> Option<String> {
        self.seen.lock().unwrap().script_error.clone()
    }

    /// Stops the server and joins its threads.
    pub fn shutdown(self) {}
}

impl Drop for FakeSkydive {
    fn drop(&mut self) {
        if let Some(stop) = self.stop.take() {
            let _ = stop.send(());
        }
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn endpoint_url(addr: SocketAddr) -> String {
    format!("http://{addr}/realtime/sd")
}

/// What the server thread shares with the [`FakeSkydive`].
struct Shared {
    seen: Arc<Mutex<Seen>>,
    requests: Arc<Mutex<Vec<Value>>>,
    pushed: Arc<Mutex<Vec<String>>>,
    audio_out: AudioOut,
    binary_out: BinaryOut,
    offers: Arc<AtomicUsize>,
}

/// The server thread: its own runtime, so `start` works inside or outside
/// one. The peers it starts are dropped (and joined) when it ends.
fn serve(listener: std::net::TcpListener, scripts: Vec<Script>, shared: Shared, mut stopped: tokio::sync::oneshot::Receiver<()>) {
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    runtime.block_on(async move {
        let listener = tokio::net::TcpListener::from_std(listener).unwrap();
        let mut scripts = scripts.into_iter();
        let mut peer = None;
        loop {
            let mut stream = tokio::select! {
                _ = &mut stopped => break,
                accepted = listener.accept() => match accepted {
                    Ok((stream, _)) => stream,
                    Err(_) => break,
                },
            };
            let request = tokio::select! {
                _ = &mut stopped => break,
                request = http::read_request(&mut stream) => request,
            };
            let Some(request) = request else {
                http::respond(&mut stream, 400, r#"{"error":{"code":"bad_request"}}"#).await;
                continue;
            };
            shared.offers.fetch_add(1, Ordering::SeqCst);
            let Some(script) = scripts.next() else {
                http::respond(&mut stream, 409, r#"{"error":{"code":"session_exists"}}"#).await;
                continue;
            };
            let (next, body) = open_peer(peer.take(), &request, script, &shared).await;
            peer = Some(next);
            http::respond(&mut stream, 201, &body).await;
        }
        // Dropping a peer joins its thread; do it off the runtime.
        let _ = tokio::task::spawn_blocking(move || drop(peer)).await;
    });
}

async fn open_peer(previous: Option<Peer>, request: &Request, script: Script, shared: &Shared) -> (Peer, String) {
    let (offer, mut session, instant) = http::parse_offer(request);
    let history = session["history"].take();
    let snapshot = session["state_snapshot"].take();
    let revision = snapshot["revision"].as_u64().unwrap_or(FIRST_RUN_REVISION);
    let mut request = json!({"history": history, "state_snapshot": snapshot});
    if let Some(instant) = instant {
        request["instant_connect"] = json!(instant);
    }
    shared.requests.lock().unwrap().push(request);
    let seen = Arc::clone(&shared.seen);
    let peer_script = PeerScript {
        pushed: Arc::clone(&shared.pushed),
        audio_out: Arc::clone(&shared.audio_out),
        binary_out: shared.binary_out.clone(),
        driver: Some(Driver::new(script, history, revision, &snapshot)),
        ..PeerScript::default()
    };
    let peer = tokio::task::spawn_blocking(move || {
        if let Some(previous) = previous {
            drop(previous);
            *seen.lock().unwrap() = Seen::default();
        }
        Peer::answer_into(&offer, peer_script, seen)
    })
    .await
    .unwrap();
    let body = json!({"session": {"id": FAKE_SESSION_ID}, "transport": {"sdp": peer.answer}}).to_string();
    (peer, body)
}
