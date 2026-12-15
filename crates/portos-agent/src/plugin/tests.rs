use std::path::PathBuf;
use std::time::Duration;

use portos_testkit::workspace_bin;
use serde_json::{Value, json};

use super::*;

struct Fixture {
    _dir: tempfile::TempDir,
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
    };
    let droid = Droid::start(settings(), paths, None).await.unwrap();
    Fixture { _dir: dir, droid }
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
    let f = Fixture { _dir: dir, droid };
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
        use tokio::io::AsyncWriteExt;
        let rest = url.strip_prefix("http://").unwrap();
        let (host, query) = rest.split_once('/').unwrap();
        let token = query.split_once("t=").unwrap().1;
        let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
        stream.write_all(format!("GET /v1/events?t={token} HTTP/1.1\r\nHost: {host}\r\n\r\n").as_bytes()).await.unwrap();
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

#[test]
fn a_window_that_cannot_open_is_a_typed_error_and_none_is_not_opened() {
    let dir = tempfile::tempdir().unwrap();
    let program = dir.path().join("no-such-window");
    let mut none = Window {
        program: program.clone(),
        url: "http://127.0.0.1:1/".into(),
        data: dir.path().join("webview"),
        wanted: false,
        camera: false,
        call_wav: None,
        child: None,
    };
    none.open().unwrap();
    assert!(!none.running());
    let mut window = Window {
        program,
        url: "http://127.0.0.1:1/".into(),
        data: dir.path().join("webview"),
        wanted: true,
        camera: false,
        call_wav: None,
        child: None,
    };
    let e = window.open().unwrap_err();
    assert_eq!(reason(&e), Some("AVATAR_WINDOW_FAILED"));
    assert_eq!(e.kind(), Some("UNAVAILABLE"));
    window.close();
}

#[test]
fn the_window_is_given_its_webview_data_folder() {
    let data = Path::new("/h/instances/agent/data");
    assert_eq!(webview_data_dir(data), data.join("webview"));
    let args = |camera| {
        let c = window_command(Path::new("portos-avatar"), "http://127.0.0.1:1/?t=x", &webview_data_dir(data), camera, None);
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>()
    };
    let folder = webview_data_dir(data).display().to_string();
    assert_eq!(args(false), ["http://127.0.0.1:1/?t=x", "--data", folder.as_str(), "--exit-with-stdin"]);
    assert_eq!(args(true), ["http://127.0.0.1:1/?t=x", "--data", folder.as_str(), "--exit-with-stdin", "--camera"]);
    let c = window_command(Path::new("portos-avatar"), "http://x/", &webview_data_dir(data), false, Some(Path::new("/t/say.wav")));
    let args: Vec<_> = c.get_args().map(|a| a.to_string_lossy().into_owned()).collect();
    assert_eq!(args[args.len() - 2..], ["--call-wav", "/t/say.wav"]);
}

/// The window a droid opens keeps its webview data under the instance's
/// data folder, and nothing is written beside its executable (which is in
/// the installed plugin release): the fake window writes where `WebView2`
/// would, `<exe>.WebView2` without `--data`.
#[tokio::test]
async fn the_window_writes_its_webview_data_under_the_instance_not_beside_itself() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("home").join("instances").join("agent").join("data");
    let bin = dir.path().join("release").join("bin");
    std::fs::create_dir_all(data.join("codex")).unwrap();
    std::fs::create_dir_all(&bin).unwrap();
    let window = bin.join(exe("portos-avatar"));
    std::fs::copy(workspace_bin("portos-fake-window"), &window).unwrap();
    let paths = Paths {
        codex_home: data.join("codex"),
        codex: dir.path().join("no-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: window,
        avatar_data: webview_data_dir(&data),
        character: Ok(None),
    };
    let settings = Settings::from_config(&json!({"avatar": "window", "wake_engine": "off", "session_idle_seconds": 5})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    // The fake writes its record and exits.
    window_exited(&droid).await;
    let record = webview_data_dir(&data).join("args.json");
    let args: Vec<String> = serde_json::from_str(&std::fs::read_to_string(&record).unwrap()).unwrap();
    let folder = webview_data_dir(&data).display().to_string();
    assert_eq!(args, [droid.url().unwrap(), "--data", folder.as_str(), "--exit-with-stdin"]);
    let beside: Vec<String> = std::fs::read_dir(&bin).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    assert_eq!(beside, [exe("portos-avatar")], "only the window executable is in its folder");
}

/// Waits until the droid's window process has exited.
async fn window_exited(droid: &Droid) {
    let deadline = std::time::Instant::now() + Duration::from_secs(10);
    while lock_window(&droid.window).running() {
        assert!(std::time::Instant::now() < deadline, "the window did not exit");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The user closing the window (its close button ends the process cleanly,
/// as the fake window does at once): the droid keeps running, does not
/// open the window again by itself, and `show-avatar` (the tray's Open
/// droid) opens it again.
#[tokio::test]
async fn a_closed_window_stays_closed_until_show_avatar() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("home").join("instances").join("agent").join("data");
    std::fs::create_dir_all(data.join("codex")).unwrap();
    let paths = Paths {
        codex_home: data.join("codex"),
        codex: workspace_bin("portos-fake-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: workspace_bin("portos-fake-window"),
        avatar_data: webview_data_dir(&data),
        character: Ok(None),
    };
    let settings = Settings::from_config(&json!({"avatar": "window", "wake_engine": "off", "session_idle_seconds": 5})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    let record = webview_data_dir(&data).join("args.json");
    window_exited(&droid).await;
    assert!(record.is_file(), "the window opened at start");
    std::fs::remove_file(&record).unwrap();
    // Codex starting and the droid going idle come after the window closed:
    // the droid works on without it, and has not opened it again.
    until(&droid, "idle", |s| s.state == "idle").await;
    assert!(!record.exists(), "the droid opened the closed window by itself");
    assert_eq!(droid.status().problem, None);
    droid.handle().show_avatar().await.unwrap();
    window_exited(&droid).await;
    assert!(record.is_file(), "show-avatar opened the window again");
}

/// `voice = "realtime"` refused by the stock Codex: the page's call fails
/// with what to do, the droid's status says so, and the doctor's evidence
/// is kept.
#[tokio::test]
async fn the_stock_codex_refusing_the_realtime_voice_is_reported_and_kept() {
    use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
    let dir = tempfile::tempdir().unwrap();
    let codex_home = dir.path().join("codex");
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::write(codex_home.join("fake-stock"), "").unwrap();
    let codex = workspace_bin("portos-fake-codex");
    let paths = Paths {
        codex_home,
        codex: codex.clone(),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
    };
    let settings =
        Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "session_idle_seconds": 30, "voice": "realtime"})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    until(&droid, "idle", |s| s.state == "idle").await;
    droid.handle().start_session(None, Origin::PortOs).await.unwrap();

    let url = droid.url().unwrap().to_owned();
    let (host, token) = url.trim_start_matches("http://").split_once("/?t=").unwrap();
    let offer = b"v=0 offer";
    let mut stream = tokio::net::TcpStream::connect(host).await.unwrap();
    let head = format!("POST /v1/call?t={token} HTTP/1.1\r\nHost: {host}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n", offer.len());
    stream.write_all(head.as_bytes()).await.unwrap();
    stream.write_all(offer).await.unwrap();
    let mut reply = String::new();
    tokio::time::timeout(Duration::from_secs(10), stream.read_to_string(&mut reply)).await.unwrap().unwrap();
    assert!(reply.starts_with("HTTP/1.1 502") && reply.contains("voice = \"live\""), "{reply}");

    let s = until(&droid, "the problem", |s| s.problem.as_deref().is_some_and(|p| p.contains("patched Codex"))).await;
    assert!(s.problem.unwrap().contains("AVAS"));
    let evidence = std::fs::read_to_string(dir.path().join(crate::doctor::REALTIME_EVIDENCE)).unwrap();
    let evidence: crate::doctor::RealtimeEvidence = serde_json::from_str(&evidence).unwrap();
    assert_eq!((evidence.codex, evidence.works), (codex, false));
    assert!(evidence.refusal.unwrap().contains("AVAS"));
}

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
    };
    let settings =
        Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "session_idle_seconds": 30, "voice": voice})).unwrap();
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

/// Another agent's session on GPT-Live with the droid asleep: the session
/// a click on Talk opens, with Talk's sound. The brain answers the text
/// first; then the page makes its call, and once the page says it is up,
/// the text and the answer go into it (`appendText`, `appendSpeech`), and
/// GPT-Live speaks the answer at once. (Given in the call's `initialItems`,
/// GPT-Live took some 17 seconds to say it.) No caption: the call says it.
#[tokio::test]
async fn live_start_session_answers_then_the_call_it_opens_says_the_answer() {
    let (dir, droid) = live_droid(&[]).await;
    let mut events = Events::open(droid.url().unwrap()).await;
    let (session, state) = droid.handle().start_session(Some("your build passed".into()), Origin::PortOs).await.unwrap();
    assert_eq!(state, "thinking", "the brain answers first");
    let frame = events.next_where(|v| v["wake"].is_number()).await;
    assert_eq!((&frame["wake"], &frame["session"]), (&json!(1), &json!(session)), "{frame}");
    let s = until(&droid, "the session to listen for its call", |s| s.state == "listening").await;
    assert_eq!((s.session.as_deref(), s.caption), (Some(session.as_str()), None));
    // The page's call, as for a click.
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
    let start = jsonl(&dir, "realtime.jsonl", 1).await.remove(0);
    assert!(!start["initialItems"].to_string().contains("your build passed"), "not in the call's start: {start}");
    assert!(!dir.path().join("codex").join("appended.jsonl").exists(), "nothing goes in before the call is up");
    let reply = page_post(&droid, "/v1/call-up", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let appended = jsonl(&dir, "appended.jsonl", 2).await;
    assert_eq!(
        appended,
        [
            json!({"method": "thread/realtime/appendText", "thread": "thread-1", "role": "user", "text": "your build passed"}),
            json!({"method": "thread/realtime/appendSpeech", "thread": "thread-1", "role": null, "text": "You said: your build passed"}),
        ]
    );
    // Said once: the call coming up again adds nothing.
    let reply = page_post(&droid, "/v1/call-up", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let calls = std::fs::read_to_string(dir.path().join("codex").join("calls.log")).unwrap();
    assert_eq!(calls.lines().count(), 1, "one call: {calls}");
    assert_eq!(jsonl(&dir, "appended.jsonl", 2).await.len(), 2);
}

/// Another agent's text with a GPT-Live call up: no second call; the
/// brain answers, and the text and the answer go into that call
/// (`appendText` as the user's, then `appendSpeech`, which the voice says).
#[tokio::test]
async fn live_start_session_in_a_call_that_is_up_says_the_answer_in_it() {
    let (dir, droid) = live_droid(&[]).await;
    let session = click_and_call(&droid).await;
    let (joined, state) = droid.handle().start_session(Some("your build passed".into()), Origin::PortOs).await.unwrap();
    assert_eq!((joined.as_str(), state.as_str()), (session.as_str(), "thinking"));
    let appended = jsonl(&dir, "appended.jsonl", 2).await;
    assert_eq!(
        appended,
        [
            json!({"method": "thread/realtime/appendText", "thread": "thread-1", "role": "user", "text": "your build passed"}),
            json!({"method": "thread/realtime/appendSpeech", "thread": "thread-1", "role": null, "text": "You said: your build passed"}),
        ]
    );
    let s = until(&droid, "listening", |s| s.state == "listening").await;
    assert_eq!((s.session.as_deref(), s.caption), (Some(session.as_str()), None));
    let calls = std::fs::read_to_string(dir.path().join("codex").join("calls.log")).unwrap();
    assert_eq!(calls.lines().count(), 1, "no second call: {calls}");
}

/// A second text while the brain answers the first is busy, as before.
#[tokio::test]
async fn live_start_session_while_the_brain_answers_is_busy() {
    let (_dir, droid) = live_droid(&[]).await;
    let h = droid.handle();
    let (_, state) = h.start_session(Some("hold on".into()), Origin::PortOs).await.unwrap();
    assert_eq!(state, "thinking");
    let e = h.start_session(Some("again".into()), Origin::PortOs).await.unwrap_err();
    assert_eq!(reason(&e), Some("AGENT_BUSY"));
}

/// Another agent's session on the Realtime API: the session listens at
/// once, for its call, and the text is in every frame until the page says
/// it sent it into the call; another text meanwhile is busy. A session
/// already open is joined, not replaced.
#[tokio::test]
async fn realtime_start_session_hands_the_text_to_the_page_for_its_call() {
    let (_dir, droid) = droid_on("realtime", &[], Deadlines::default()).await;
    let mut events = Events::open(droid.url().unwrap()).await;
    let h = droid.handle();
    let (session, state) = h.start_session(Some("your build passed".into()), Origin::PortOs).await.unwrap();
    assert_eq!(state, "listening");
    let frame = events.next_where(|v| v["call_text"].is_object()).await;
    assert_eq!(frame["call_text"], json!({"id": 1, "text": "your build passed"}));
    assert_eq!((&frame["session"], &frame["wake"]), (&json!(session), &json!(1)));
    let e = h.start_session(Some("again".into()), Origin::PortOs).await.unwrap_err();
    assert_eq!(reason(&e), Some("AGENT_BUSY"));
    assert!(page_post(&droid, "/v1/call-text", b"x").await.starts_with("HTTP/1.1 400"));
    assert!(page_post(&droid, "/v1/call-text", b"1").await.starts_with("HTTP/1.1 204"));
    events.next_where(|v| v["call_text"].is_null()).await;
    let (joined, state) = h.start_session(Some("and the tests".into()), Origin::PortOs).await.unwrap();
    assert_eq!((joined.as_str(), state.as_str()), (session.as_str(), "listening"));
    let frame = events.next_where(|v| v["call_text"].is_object()).await;
    assert_eq!(frame["call_text"], json!({"id": 2, "text": "and the tests"}));
    assert!(frame["wake"].is_null(), "a session already open makes no sound: {frame}");
    // The session ends: its text goes with it.
    h.end_session(&session).await.unwrap();
    let frame = events.next_where(|v| v["state"] == "idle").await;
    assert!(frame["call_text"].is_null(), "{frame}");
}

/// Codex loses the call on its side (its realtime connection is reset)
/// and cannot save the call's history, so that thread takes no more calls
/// (as on the user's machine): the session ends, and the next click starts
/// a new session whose call is answered, on a new thread. Before, every
/// later call went to the old thread and failed, until a restart.
#[tokio::test]
async fn a_call_codex_drops_does_not_stop_the_next_click() {
    let (dir, droid) = live_droid(&[("fake-call-drop-ms", "300"), ("fake-call-drop-recovery", "")]).await;
    let first = click_and_call(&droid).await;
    let s = until(&droid, "the dropped call to end the session", |s| s.session.is_none()).await;
    assert_eq!(s.state, "idle");
    let second = click_and_call(&droid).await;
    assert_ne!(first, second);
    let calls = std::fs::read_to_string(dir.path().join("codex").join("calls.log")).unwrap();
    assert_eq!(calls.lines().filter(|l| l.starts_with("v3")).count(), 2, "{calls}");
    let threads = std::fs::read_to_string(dir.path().join("codex").join("threads.log")).unwrap_or_default();
    assert_eq!(threads.lines().count(), 2, "a new thread for the second call: {threads}");
}

/// A click on a droid whose Codex has wedged (it does not answer
/// `thread/start`, as on the user's machine after hours under load): the
/// page's call is answered all the same, by a fresh Codex the droid starts
/// while the page waits, and the droid stays well. Before, the call failed
/// after 30 seconds, and so did every click after it.
#[tokio::test]
async fn a_click_on_a_wedged_codex_is_answered_by_a_fresh_one() {
    let deadlines = Deadlines { thread_start: Duration::from_secs(2), ..Deadlines::default() };
    let (dir, droid) = live_droid_with(&[("fake-hang-thread-start", "1")], deadlines).await;
    click_and_call(&droid).await;
    let s = droid.status();
    assert_eq!((s.state.as_str(), s.problem), ("listening", None));
    let hung = std::fs::read_to_string(dir.path().join("codex").join("hung.log")).unwrap();
    let calls = std::fs::read_to_string(dir.path().join("codex").join("calls.log")).unwrap();
    assert_eq!((hung.lines().count(), calls.lines().count()), (1, 1), "{hung}{calls}");
}

/// A second call in the same session (the window reloaded mid-call):
/// Codex closes the first call on that thread as the new one starts, and
/// that close is not the new call's end. Before, it ended the session
/// while the new call was being set up.
#[tokio::test]
async fn closing_the_call_a_new_one_replaces_keeps_the_session() {
    let (_dir, droid) = live_droid(&[]).await;
    let session = click_and_call(&droid).await;
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
    // The close was read before the answer; a wake after both is served
    // in order, so the session is still there for it to find.
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let s = droid.status();
    assert_eq!((s.state.as_str(), s.session.as_deref()), ("listening", Some(session.as_str())));
}

/// A click the droid cannot serve is answered with why, not a quiet 204.
#[tokio::test]
async fn a_wake_before_codex_is_ready_says_why() {
    let dir = tempfile::tempdir().unwrap();
    let paths = Paths {
        codex_home: dir.path().join("codex"),
        codex: dir.path().join("no-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
    };
    let settings = Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "voice": "live"})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    until(&droid, "the missing Codex", |s| s.state == "error").await;
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 409"), "{reply}");
    assert!(reply.ends_with("Codex isn't ready"), "{reply}");
    assert_eq!(droid.status().session, None);
}

/// A droid whose `portos` is in `bin`, with the given `portos-tray` (a
/// copy of the fake) beside it or none.
async fn droid_beside_tray(with_tray: bool) -> (tempfile::TempDir, PathBuf, Droid) {
    let dir = tempfile::tempdir().unwrap();
    let (bin, home) = (dir.path().join("bin"), dir.path().join("home"));
    std::fs::create_dir_all(&bin).unwrap();
    std::fs::create_dir_all(&home).unwrap();
    std::fs::create_dir_all(dir.path().join("codex")).unwrap();
    if with_tray {
        std::fs::copy(workspace_bin("portos-fake-tray"), bin.join(exe("portos-tray"))).unwrap();
    }
    let paths = Paths {
        codex_home: dir.path().join("codex"),
        codex: dir.path().join("no-codex"),
        portos: bin.join(exe("portos")),
        portos_home: home.clone(),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
    };
    let settings = Settings::from_config(&json!({"avatar": "none", "wake_engine": "off"})).unwrap();
    let droid = Droid::start(settings, paths, None).await.unwrap();
    (dir, home, droid)
}

/// The response's status line and body.
fn status_and_body(reply: &str) -> (&str, &str) {
    let (head, body) = reply.split_once("\r\n\r\n").unwrap();
    (head.lines().next().unwrap(), body)
}

/// The window's menu (`/v1/tray`) runs the `portos-tray` beside `portos`
/// for the droid's home: Choose agent, Settings and Setup only when a tray runs,
/// Start at sign-in whenever the tray can, and a tray that fails says why.
#[tokio::test]
async fn the_window_menu_runs_the_tray_beside_portos() {
    let (_dir, home, droid) = droid_beside_tray(true).await;
    let reply = page_request(&droid, "GET", "/v1/tray", b"").await;
    let (line, body) = status_and_body(&reply);
    assert!(line.starts_with("HTTP/1.1 200"), "{reply}");
    let want = json!({"available": true, "running": false, "startAtSignIn": false, "reason": crate::tray::NOT_RUNNING});
    assert_eq!(serde_json::from_str::<Value>(body).unwrap(), want);

    // No tray runs: Choose agent and Settings say so, and start none.
    for action in ["choose-agent", "settings"] {
        let reply = page_post(&droid, "/v1/tray", action.as_bytes()).await;
        assert!(reply.starts_with("HTTP/1.1 409") && reply.ends_with(crate::tray::NOT_RUNNING), "{action}: {reply}");
    }
    // Start at sign-in needs no running tray.
    let reply = page_post(&droid, "/v1/tray", b"start-at-sign-in on").await;
    let (line, body) = status_and_body(&reply);
    assert!(line.starts_with("HTTP/1.1 200"), "{reply}");
    assert_eq!(serde_json::from_str::<Value>(body).unwrap()["startAtSignIn"], json!(true), "{reply}");

    std::fs::write(home.join("fake-tray-running"), "").unwrap();
    for action in ["choose-agent", "settings", "setup", "start-at-sign-in off"] {
        let reply = page_post(&droid, "/v1/tray", action.as_bytes()).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{action}: {reply}");
    }
    let log = std::fs::read_to_string(home.join("fake-tray.log")).unwrap();
    let acted: Vec<&str> = log.lines().filter(|l| *l != "--status").collect();
    assert_eq!(acted, ["--start-at-sign-in on", "--choose-agent", "--settings", "--setup", "--start-at-sign-in off"]);

    std::fs::write(home.join("fake-tray-fail"), "").unwrap();
    let reply = page_post(&droid, "/v1/tray", b"setup").await;
    assert!(reply.starts_with("HTTP/1.1 409") && reply.ends_with("The Port OS tray failed: the running tray did not answer"), "{reply}");
    let reply = page_post(&droid, "/v1/tray", b"quit").await;
    assert!(reply.starts_with("HTTP/1.1 400"), "{reply}");
}

/// With no `portos-tray` beside `portos` (Linux, a developer build), the
/// menu says the tray isn't installed.
#[tokio::test]
async fn the_window_menu_without_a_tray_says_it_is_not_installed() {
    let (_dir, _home, droid) = droid_beside_tray(false).await;
    let reply = page_request(&droid, "GET", "/v1/tray", b"").await;
    let (_, body) = status_and_body(&reply);
    let want = json!({"available": false, "running": false, "startAtSignIn": null, "reason": crate::tray::NOT_INSTALLED});
    assert_eq!(serde_json::from_str::<Value>(body).unwrap(), want);
    for action in ["settings", "setup"] {
        let reply = page_post(&droid, "/v1/tray", action.as_bytes()).await;
        assert!(reply.starts_with("HTTP/1.1 409") && reply.ends_with(crate::tray::NOT_INSTALLED), "{action}: {reply}");
    }
}

/// A character pack the droid does not load (from a folder Port OS did not
/// put it in, or one that does not check out): the droid runs on with the
/// model or its eyes, its status says why, and the page gets no pack.
#[tokio::test]
async fn a_pack_it_does_not_load_is_a_problem_not_a_failure() {
    let dir = tempfile::tempdir().unwrap();
    let data = dir.path().join("data");
    let outside = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/character");
    let character = crate::character::resolve(Some(&outside), None, &data);
    assert!(character.is_err());
    let paths = Paths {
        codex_home: data.join("codex"),
        codex: workspace_bin("portos-fake-codex"),
        portos: dir.path().join("portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: webview_data_dir(&data),
        character,
    };
    std::fs::create_dir_all(data.join("codex")).unwrap();
    let droid = Droid::start(settings(), paths, None).await.unwrap();
    let s = until(&droid, "idle", |s| s.state == "idle").await;
    assert!(s.problem.unwrap_or_default().contains("--trust"));
}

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
    let (dir, droid) = starting_droid(&[("fake-hang-initialize", "1")], starting(Duration::from_secs(8))).await;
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
    // (taskkill takes a second or two on Windows).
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

/// A Codex that stops answering once it has started, when a fresh one does
/// not start in time either (on the user's machine under heavy load: the
/// call's `thread/start` went unanswered, the restart did not initialize
/// within 20 s, and the droid stayed degraded until it was restarted by
/// hand): the droid starts Codex again by itself and is ready once it is.
#[tokio::test]
async fn a_codex_that_stops_after_it_started_is_started_again() {
    let deadlines = Deadlines { thread_start: Duration::from_millis(500), ..starting(Duration::from_secs(8)) };
    let (dir, droid) = starting_droid(&[], deadlines).await;
    let home = dir.path().join("codex");
    eventually("Codex to start", || crate::codex::tests::requests(&home).iter().any(|(_, m)| m == "account/read").then_some(())).await;
    until(&droid, "the droid to be ready", |s| s.state == "idle").await;
    std::fs::write(home.join("fake-hang-thread-start"), "1").unwrap();
    std::fs::write(home.join("fake-hang-initialize"), "1").unwrap();

    let e = droid.handle().start_session(Some("hello".into()), Origin::User).await;
    let s = until_within(&droid, Duration::from_secs(30), "Codex started again", |s| s.state == "idle").await;
    assert_eq!(s.problem, None, "healthy again after {e:?}");
    let requests = crate::codex::tests::requests(&home);
    let started = requests.iter().filter(|(_, m)| m == "initialize").count();
    assert_eq!(started, 3, "the first Codex, the restart that hung, and the one started again: {requests:?}");
    for (pid, child) in crate::codex::tests::hung(&home, 2).await {
        crate::codex::tests::gone(pid, "a Codex given up on").await;
        crate::codex::tests::gone(child, "its child").await;
    }
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
}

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
    assert_eq!(shown, json!({"live": ["juniper", "himari", "miko", "hanul", "haetsal"], "realtime": ["marin", "cedar"]}));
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
