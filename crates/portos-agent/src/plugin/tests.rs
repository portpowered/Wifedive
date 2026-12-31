use std::path::PathBuf;
use std::time::Duration;

use portos_testkit::workspace_bin;
use serde_json::{Value, json};

use super::*;

struct Fixture {
    dir: tempfile::TempDir,
    droid: Droid,
}

fn settings() -> Settings {
    Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "session_idle_seconds": 5})).unwrap()
}

async fn droid_with(codex: PathBuf, signed_out: bool) -> Fixture {
    droid_with_files(codex, if signed_out { &["fake-signed-out"] } else { &[] }).await
}

/// A droid whose Codex home starts with the given (empty) marker files.
async fn droid_with_files(codex: PathBuf, files: &[&str]) -> Fixture {
    let dir = tempfile::tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    for file in files {
        std::fs::write(codex_home.join(file), "").unwrap();
    }
    let paths = Paths {
        codex_home,
        codex,
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
        own_codex_home: None,
    };
    let droid = Droid::start(settings(), paths, None).await.unwrap();
    Fixture { dir, droid }
}

async fn droid() -> Fixture {
    droid_with(workspace_bin("portos-fake-codex"), false).await
}

/// Waits until the droid's status passes `pred`, or fails after 10 s.
async fn until(droid: &Droid, what: &str, pred: impl Fn(&Status) -> bool) -> Status {
    until_within(droid, Duration::from_secs(10), what, pred).await
}

/// [`until`], failing after `within`.
async fn until_within(droid: &Droid, within: Duration, what: &str, pred: impl Fn(&Status) -> bool) -> Status {
    let mut w = droid.watch();
    let wait = async {
        loop {
            if pred(&w.borrow_and_update()) {
                return w.borrow().clone();
            }
            assert!(w.changed().await.is_ok(), "the droid stopped");
        }
    };
    tokio::time::timeout(within, wait).await.unwrap_or_else(|_| panic!("timed out waiting for {what}; status: {:?}", droid.status()))
}

fn reason(e: &RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str)
}

#[tokio::test]
async fn start_without_codex_reports_error() {
    let dir = tempfile::tempdir().unwrap();
    let f = droid_with(dir.path().join("no-codex"), false).await;
    let s = until(&f.droid, "error", |s| s.state == "error").await;
    assert!(s.problem.unwrap_or_default().contains("no-codex"));
    // The page's error card gets the code with the caption.
    let frame = Events::open(f.droid.url().unwrap()).await.first;
    assert_eq!((&frame["state"], &frame["reason"]), (&json!("error"), &json!("CODEX_NOT_FOUND")), "{frame}");
    assert!(frame["caption"].as_str().unwrap().starts_with("Codex is not available: "), "{frame}");
    let e = f.droid.handle().start_session(Some("hi".into()), Origin::PortOs).await.unwrap_err();
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(reason(&e), Some("AGENT_NOT_READY"));
}

/// `voice = "off"`: another agent's text is a turn whose reply is shown.
#[tokio::test]
async fn start_session_with_text_on_voice_off_publishes_reply_caption() {
    let (dir, droid) = droid_on("off", &[], Deadlines::default()).await;
    let f = Fixture { dir, droid };
    let (session, state) = f.droid.handle().start_session(Some("hello droid".into()), Origin::PortOs).await.unwrap();
    assert_eq!(state, "thinking");
    let s = until(&f.droid, "reply", |s| s.caption.as_deref() == Some("You said: hello droid")).await;
    assert_eq!(s.session.as_deref(), Some(session.as_str()));
    assert_eq!(s.origin.as_deref(), Some("port-os"));
    assert_eq!(s.state, "speaking");
}

#[tokio::test]
async fn end_session_returns_to_idle() {
    let f = droid().await;
    until(&f.droid, "idle", |s| s.state == "idle").await;
    let h = f.droid.handle();
    let (session, state) = h.start_session(None, Origin::PortOs).await.unwrap();
    assert_eq!(state, "listening");
    let e = h.end_session("s-999").await.unwrap_err();
    assert_eq!(e.code, error_codes::NOT_FOUND);
    h.end_session(&session).await.unwrap();
    let s = until(&f.droid, "idle", |s| s.state == "idle").await;
    assert_eq!(s.session, None);
}

#[tokio::test]
async fn signed_out_codex_shows_a_device_code_then_idles() {
    let f = droid_with(workspace_bin("portos-fake-codex"), true).await;
    // The fake completes the sign-in at once; the code may or may not be seen.
    let s = until(&f.droid, "idle", |s| s.state == "idle").await;
    assert_eq!(s.login, None);
}

#[tokio::test]
async fn sign_in_completed_before_its_device_code_still_idles() {
    let f = droid_with_files(workspace_bin("portos-fake-codex"), &["fake-signed-out", "fake-login-early"]).await;
    let s = until(&f.droid, "idle", |s| s.state == "idle").await;
    assert_eq!(s.login, None);
    // It stays idle: a device code that arrives late is not shown.
    let mut w = f.droid.watch();
    let late = tokio::time::timeout(Duration::from_millis(500), async {
        loop {
            if w.borrow_and_update().state != "idle" {
                return;
            }
            if w.changed().await.is_err() {
                return;
            }
        }
    });
    assert!(late.await.is_err(), "left idle: {:?}", f.droid.status());
}

#[test]
fn portos_home_is_three_levels_up() {
    let data = Path::new("/h/instances/agent/data");
    assert_eq!(portos_home(data), Some(PathBuf::from("/h")));
}

#[test]
fn attributes_are_the_catalog_ones() {
    let s = Status { state: "idle".into(), ..Status::default() };
    assert_eq!(Value::Object(s.attributes()), json!({"state": "idle", "session-id": null, "origin": null}));
}

/// The avatar page's event stream (`/v1/events`), as the page reads it.
struct Events {
    stream: tokio::net::TcpStream,
    buf: String,
    /// The frame the page gets as it connects: the droid's state then.
    first: Value,
}

impl Events {
    /// Connects and waits for the first frame, so later frames are not missed.
    async fn open(url: &str) -> Events {
        Self::subscribe(url, "GET /v1/events").await
    }

    async fn subscribe(url: &str, request: &str) -> Events {
        use tokio::io::AsyncWriteExt;
        let rest = url.strip_prefix("http://").unwrap();
        let (host, query) = rest.split_once('/').unwrap();
        let token = query.split_once("t=").unwrap().1;
        let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
        stream.write_all(format!("{request}?t={token} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
        let mut events = Events { stream, buf: String::new(), first: Value::Null };
        events.first = events.next_where(|_| true).await;
        events
    }

    async fn next_where(&mut self, pred: impl Fn(&Value) -> bool) -> Value {
        use tokio::io::AsyncReadExt;
        let read = async {
            let mut chunk = [0u8; 4096];
            loop {
                while let Some(end) = self.buf.find('\n') {
                    let line: String = self.buf.drain(..=end).collect();
                    if let Some(v) = line.trim_end().strip_prefix("data: ").and_then(|d| serde_json::from_str::<Value>(d).ok())
                        && pred(&v)
                    {
                        return v;
                    }
                }
                let n = self.stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the event stream ended");
                self.buf.push_str(&String::from_utf8_lossy(&chunk[..n]));
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read).await.expect("no such frame")
    }
}

#[tokio::test]
async fn a_session_another_agent_starts_on_voice_off_comes_forward_and_shows_the_reply() {
    let (_dir, droid) = droid_on("off", &[], Deadlines::default()).await;
    let mut events = Events::open(droid.url().unwrap()).await;
    let h = droid.handle();
    h.start_session(Some("your code just finished".into()), Origin::PortOs).await.unwrap();
    let frame = events.next_where(|v| v["say"].is_object()).await;
    assert_eq!(frame["say"], json!({"id": 1, "text": "You said: your code just finished"}), "shown, never spoken by the page");
    assert_eq!(frame["state"], "speaking");
    // No voice, no call: no sound for a call either.
    assert!(frame["wake"].is_null() && frame["call_text"].is_null(), "{frame}");
    // Only that frame carries it: a page that connects later does not say
    // it again.
    let next = events.next_where(|_| true).await;
    assert!(next["say"].is_null(), "{next}");
}

#[tokio::test]
async fn a_session_the_user_started_is_not_said_over() {
    let f = droid().await;
    until(&f.droid, "idle", |s| s.state == "idle").await;
    let mut events = Events::open(f.droid.url().unwrap()).await;
    f.droid.handle().start_session(Some("hello".into()), Origin::User).await.unwrap();
    let frame = events.next_where(|v| v["state"] == "speaking").await;
    assert!(frame["say"].is_null(), "{frame}");
}

/// `show-avatar` (the tray's click): each one puts a new number in the next
/// frame only, which the page passes to its window as "show".
#[tokio::test]
async fn show_avatar_puts_a_show_signal_in_one_frame() {
    let f = droid().await;
    until(&f.droid, "idle", |s| s.state == "idle").await;
    let mut events = Events::open(f.droid.url().unwrap()).await;
    let h = f.droid.handle();
    h.show_avatar().await.unwrap();
    let frame = events.next_where(|v| v["show"].is_number()).await;
    assert_eq!(frame["show"], 1);
    assert_eq!(frame["state"], "idle", "showing changes nothing else");
    h.show_avatar().await.unwrap();
    assert_eq!(events.next_where(|v| v["show"].is_number()).await["show"], 2);
    let next = events.next_where(|_| true).await;
    assert!(next["show"].is_null(), "{next}");
    // With no window (`avatar = "none"`) closing is a no-op.
    h.close_avatar();
}

mod window;

/// Posts `body` to the avatar page's `path`, as the page does; the raw
/// response.
async fn page_post(droid: &Droid, path: &str, body: &[u8]) -> String {
    page_request(droid, "POST", path, body).await
}

/// Sends a `method` request with `body` to the avatar page's `path`; the
/// raw response.
async fn page_request(droid: &Droid, method: &str, path: &str, body: &[u8]) -> String {
    request_to(droid.url().unwrap(), method, path, body).await
}

/// Sends a `method` request with `body` to `path` of the avatar page at
/// `url`; the raw response.
async fn request_to(url: &str, method: &str, path: &str, body: &[u8]) -> String {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let (host, token) = url.trim_start_matches("http://").split_once("/?t=").unwrap();
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let head = format!("{method} {path}?t={token} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", body.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(body).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut reply)).await.unwrap().unwrap();
    reply
}

/// A droid on the fake Codex with `voice = "live"` whose Codex home has
/// `files` (name, contents).
async fn live_droid(files: &[(&str, &str)]) -> (tempfile::TempDir, Droid) {
    live_droid_with(files, Deadlines::default()).await
}

/// [`live_droid`] with these deadlines for Codex.
async fn live_droid_with(files: &[(&str, &str)], deadlines: Deadlines) -> (tempfile::TempDir, Droid) {
    droid_on("live", files, deadlines).await
}

/// An idle droid on the fake Codex with this `voice` whose Codex home has
/// `files` (name, contents).
async fn droid_on(voice: &str, files: &[(&str, &str)], deadlines: Deadlines) -> (tempfile::TempDir, Droid) {
    let settings = Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "voice": voice})).unwrap();
    configured_droid(settings, files, deadlines).await
}

async fn configured_droid(settings: Settings, files: &[(&str, &str)], deadlines: Deadlines) -> (tempfile::TempDir, Droid) {
    let dir = tempfile::tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    for (name, contents) in files {
        std::fs::write(codex_home.join(name), contents).unwrap();
    }
    // Made here, not by the fake `portos` when it first runs (in the background), so a test can
    // put the fake's answers in it at once.
    std::fs::create_dir_all(dir.path().join("home")).unwrap();
    let paths = Paths {
        codex_home,
        codex: workspace_bin("portos-fake-codex"),
        // wifedive's call link runs it (`call.rs`).
        portos: workspace_bin("portos-fake-portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
        own_codex_home: None,
    };
    let droid = Droid::start_with(settings, paths, None, deadlines).await.unwrap();
    until(&droid, "idle", |s| s.state == "idle").await;
    (dir, droid)
}

/// A click on the character, then the call the page makes for the session
/// it opens: the call is answered.
async fn click_and_call(droid: &Droid) -> String {
    let reply = page_post(droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let s = until(droid, "a session", |s| s.state == "listening" && s.session.is_some()).await;
    let reply = page_post(droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
    let reply = page_post(droid, "/v1/call-up", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    s.session.unwrap()
}

/// The lines of `file`, a JSON-lines file in the droid's Codex home, once
/// it has `n` of them.
async fn jsonl(dir: &tempfile::TempDir, file: &str, n: usize) -> Vec<Value> {
    let path = dir.path().join("codex").join(file);
    eventually(&format!("{n} lines in {file}"), || {
        let lines: Vec<Value> =
            std::fs::read_to_string(&path).unwrap_or_default().lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
        (lines.len() >= n).then_some(lines)
    })
    .await
}

mod usage;
mod voice;

/// A droid on the fake Codex (`voice = "live"`) whose Codex home has
/// `files`, not waited on: it may still be starting Codex.
async fn starting_droid(files: &[(&str, &str)], deadlines: Deadlines) -> (tempfile::TempDir, Droid) {
    let dir = tempfile::tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    for (name, contents) in files {
        std::fs::write(codex_home.join(name), contents).unwrap();
    }
    let paths = Paths {
        codex_home,
        codex: workspace_bin("portos-fake-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
        own_codex_home: None,
    };
    let settings =
        Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "session_idle_seconds": 30, "voice": "live"})).unwrap();
    let droid = Droid::start_with(settings, paths, None, deadlines).await.unwrap();
    (dir, droid)
}

/// Short deadlines for a Codex that does not start: `initialize` within
/// 250, 500, then 750 ms, started again after 100, 200, 500 ms, then
/// every 3 s.
fn starting(click: Duration) -> Deadlines {
    Deadlines {
        initialize: Duration::from_millis(250),
        start_retry: Duration::from_millis(100),
        starting_click: click,
        ..Deadlines::default()
    }
}

/// A Codex that does not answer `initialize` (as on the user's machine
/// under heavy load, which left the droid degraded until the instance was
/// restarted): the droid kills it, with what it started, and starts a
/// fresh one by itself. A click while it does waits, and goes through once
/// Codex is up.
#[tokio::test]
async fn a_codex_that_does_not_initialize_is_started_again_and_a_click_waits_for_it() {
    let deadlines = Deadlines { initialize: Duration::from_secs(3), ..starting(Duration::from_secs(15)) };
    let (dir, droid) = starting_droid(&[("fake-hang-initialize", "1")], deadlines).await;
    let s = droid.status();
    assert_eq!((s.state.as_str(), s.problem), ("setup", None), "the first start is not a problem");
    let url = droid.url().unwrap().to_owned();
    let click = tokio::spawn(async move { request_to(&url, "POST", "/v1/wake", b"").await });
    let s = until(&droid, "the second attempt", |s| s.caption.as_deref() == Some("Codex is starting (attempt 2)")).await;
    let problem = s.problem.unwrap();
    assert!(problem.starts_with("Codex is starting (attempt 2): codex did not answer initialize in time"), "{problem}");

    let reply = click.await.unwrap();
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let s = until(&droid, "the click's session", |s| s.state == "listening" && s.session.is_some()).await;
    assert_eq!(s.problem, None, "healthy again");
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");

    let home = dir.path().join("codex");
    let [(pid, child)] = crate::codex::tests::hung(&home, 1).await[..] else { panic!("one hung Codex") };
    crate::codex::tests::gone(pid, "the Codex that did not initialize").await;
    crate::codex::tests::gone(child, "its child").await;
}

/// A Codex slower to start than an attempt allows (on the user's machine,
/// after a restart, Codex answered `initialize` 10 to 14 seconds after it
/// was started, and the droid killed each one at 10 and started another
/// just as slow, for three minutes): each attempt waits longer than the
/// last, so a slow Codex still starts, on the second attempt here.
#[tokio::test]
async fn a_codex_slower_to_start_than_an_attempt_allows_starts_on_a_later_one() {
    // Every Codex answers `initialize` 1.5 s after it is asked; the first
    // attempt waits 1 s for it, the second 2 s.
    let deadlines = Deadlines { initialize: Duration::from_secs(1), ..starting(Duration::from_secs(1)) };
    let (dir, droid) = starting_droid(&[("fake-initialize-delay-ms", "1500")], deadlines).await;
    let s = until(&droid, "Codex to start", |s| s.state == "idle").await;
    assert_eq!(s.problem, None, "healthy");
    let requests = crate::codex::tests::requests(&dir.path().join("codex"));
    let started: Vec<u32> = requests.iter().filter(|(_, m)| m == "initialize").map(|(pid, _)| *pid).collect();
    assert_eq!(started.len(), 2, "{requests:?}");
    crate::codex::tests::gone(started[0], "the Codex given up on").await;
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    until(&droid, "the click's session", |s| s.state == "listening" && s.session.is_some()).await;
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
}

/// A Codex that never answers `initialize`: the droid keeps trying, 1, 2,
/// 5, then every 30 seconds (shorter here), says so in its status and
/// stays degraded; a click waits a while, then is refused with why. No
/// Codex it gave up on is left running.
#[tokio::test]
async fn a_codex_that_never_initializes_is_tried_again_and_a_click_is_refused_in_time() {
    let (dir, droid) = starting_droid(&[("fake-hang-initialize", "1000")], starting(Duration::from_secs(1))).await;
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 409") && reply.ends_with("Codex is still starting"), "{reply}");

    // Four attempts failed; the fifth waits 3 s, with no Codex running.
    // Each failed attempt waits longer and kills a Codex and its child
    // (ending what it started takes a moment).
    let fifth = |s: &Status| s.caption.as_deref() == Some("Codex is starting (attempt 5)");
    let s = until_within(&droid, Duration::from_secs(30), "the fifth attempt", fifth).await;
    assert_eq!(s.state, "setup");
    assert!(s.problem.unwrap().starts_with("Codex is starting (attempt 5): codex did not answer initialize in time"));
    let home = dir.path().join("codex");
    let hung = crate::codex::tests::hung(&home, 4).await;
    assert_eq!(hung.len(), 4, "{hung:?}");
    for (pid, child) in hung {
        crate::codex::tests::gone(pid, "a Codex that did not initialize").await;
        crate::codex::tests::gone(child, "its child").await;
    }
    let e = droid.handle().start_session(None, Origin::User).await.unwrap_err();
    assert_eq!(reason(&e), Some("AGENT_NOT_READY"));
}

mod restart;

/// Waits until `check` passes, or fails after 10 s.
async fn eventually<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        if let Some(v) = check() {
            return v;
        }
        assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// As Codex starts, the droid asks it for its voices and keeps them in its
/// data folder, where `portos agent settings` reads them for the settings
/// window: every voice Codex lists, the Japanese and Korean ones too.
/// `list-voices` asks again.
#[tokio::test]
async fn the_droid_keeps_the_voices_codex_lists_for_the_settings() {
    let listed = json!({"v2": ["marin", "cedar"], "v3": ["juniper", "himari", "miko", "hanul", "haetsal"]});
    let (dir, droid) = live_droid(&[("fake-voices", &listed.to_string())]).await;
    let kept = eventually("the voices kept", || voices::read(dir.path())).await;
    let (shown, from) = kept.view();
    assert_eq!(
        shown,
        json!({"live": ["juniper", "himari", "miko", "hanul", "haetsal"], "realtime": ["marin", "cedar"], "grok": portos_voice::grok::VOICES})
    );
    assert_eq!(from, "codex");

    // Codex lists another voice later: asked again, it is kept.
    let more = json!({"v2": ["marin"], "v3": ["juniper", "himari", "leher"]});
    std::fs::write(dir.path().join("codex").join("fake-voices"), more.to_string()).unwrap();
    let asked = droid.handle().list_voices().await.unwrap();
    assert_eq!(asked.live, ["juniper", "himari", "leher"]);
    assert_eq!(voices::read(dir.path()).unwrap().live, ["juniper", "himari", "leher"]);
}

/// A Codex that cannot list its voices (an older one): nothing is kept, the
/// settings offer the built-in ones, and `list-voices` says why.
#[tokio::test]
async fn without_codexs_voices_the_settings_offer_the_built_in_ones() {
    let (dir, droid) = live_droid(&[("fake-no-list-voices", "")]).await;
    let codex = dir.path().join("codex");
    eventually("the voices asked for", || crate::codex::tests::requests(&codex).iter().any(|(_, m)| m == voices::METHOD).then_some(()))
        .await;
    let e = droid.handle().list_voices().await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some("CODEX_REFUSED")));
    assert_eq!(voices::read(dir.path()), None);
    let fallback = voices::current(dir.path());
    assert_eq!(fallback, Catalogue::fallback());
    assert_eq!(fallback.view().1, "fallback");
}

/// A link failure shows for a while, then the droid is asleep again by
/// itself; other errors, and a failure not yet shown long enough, stay.
#[test]
fn a_wifedive_refusal_is_over_after_a_while_or_when_dismissed() {
    let t = Instant::now();
    let later = t + super::REFUSAL_SHOWN;
    let refusal = Some(crate::wifedive::REFUSED);
    assert!(!super::refusal_over(refusal, false, true, Some(t), t, false), "just shown");
    assert!(super::refusal_over(refusal, false, true, Some(t), later, false), "shown long enough");
    assert!(super::refusal_over(refusal, false, true, Some(t), t, true), "its card closed");
    assert!(super::refusal_over(Some(crate::wifedive::OUTCOME_UNKNOWN), false, true, Some(t), later, false), "any link failure");
    assert!(!super::refusal_over(Some(CODEX_EXITED), true, true, Some(t), later, true), "another error stays");
    assert!(!super::refusal_over(refusal, false, false, Some(t), later, true), "not in the error state");
    // With wifedive the call's own cards pass too, the reused ones included; with another voice those stay.
    assert!(super::refusal_over(Some(crate::wifedive::cards::CONNECTION_LOST), true, true, Some(t), later, false), "a call card");
    assert!(super::refusal_over(Some(crate::wifedive::cards::CALL_FAILED), true, true, Some(t), later, false), "reused, with wifedive");
    assert!(!super::refusal_over(Some(crate::wifedive::cards::CALL_FAILED), false, true, Some(t), later, true), "another voice: it stays");
}

/// Another agent's `start-session` on wifedive is a typed refusal,
/// before the droid is touched; the other voices still start sessions.
#[tokio::test]
async fn wifedive_start_session_is_a_typed_refusal() {
    let (_dir, droid) = droid_on("wifedive", &[], Deadlines::default()).await;
    let plugin = AgentPlugin::default();
    {
        let mut g = plugin.lock();
        g.settings = Some(Settings::from_config(&json!({"wake_engine": "off", "voice": "wifedive"})).unwrap());
        g.droid = Some(droid);
    }
    let params = DispatchParams {
        instance_id: "agent".into(),
        local_route_id: ROUTE_ID.into(),
        dispatch_id: "d1".into(),
        timeout_ms: 1000,
        message: Message {
            header: MessageHeader { namespace: ns(), name: "start-session".into(), version: "1.0".into() },
            body: json!({"initialText": "play C E G"}),
        },
    };
    let e = plugin.dispatch(params).await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some(crate::wifedive::NOT_AVAILABLE)));
    let status = plugin.status();
    assert_eq!((status.state.as_str(), status.session), ("idle", None));
}

/// The input line (wifedive).
mod line;

/// The wifedive call.
mod call;

mod stream;
