use std::path::{Path, PathBuf};

use portos_jsonrpc::error_codes;
use portos_testkit::workspace_bin;
use serde_json::json;
use tokio::sync::mpsc;

use super::*;
use crate::settings::Voice;

fn fake() -> PathBuf {
    workspace_bin("portos-fake-codex")
}

fn reason(e: &RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str)
}

#[tokio::test]
async fn start_without_codex_reports_error() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let Err(e) = CodexBrain::start(&home.path().join("no-codex"), home.path(), tx, None, None, None, false).await else {
        panic!("started")
    };
    assert_eq!(e.code, error_codes::UNAVAILABLE);
    assert_eq!(reason(&e), Some("CODEX_NOT_FOUND"));
}

#[tokio::test]
async fn turn_returns_the_final_message() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    assert!(brain.signed_in().await.unwrap());
    assert_eq!(brain.turn("hello there").await.unwrap(), "You said: hello there");
    assert_eq!(brain.turn("again").await.unwrap(), "You said: again");
    let log = std::fs::read_to_string(home.path().join("turns.log")).unwrap();
    assert_eq!(log.lines().collect::<Vec<_>>(), ["hello there", "again"]);
    brain.stop().await;
}

#[tokio::test]
async fn signed_out_codex_offers_a_device_code() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-signed-out"), "").unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    assert!(!brain.signed_in().await.unwrap());
    let login = brain.login().await.unwrap();
    assert_eq!(login, Login { url: "https://auth.example.test/device".into(), code: "FAKE-CODE".into() });
    let event = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap();
    assert_eq!(event, Some(BrainEvent::LoginCompleted { success: true }));
    assert!(brain.signed_in().await.unwrap());
    brain.stop().await;
}

#[tokio::test]
async fn call_returns_the_sdp_answer_and_close_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    brain.end_call().await;
    let event = next_event(&mut rx).await;
    assert!(matches!(event, Some(BrainEvent::CallClosed { .. })), "{event:?}");
    brain.stop().await;
}

#[tokio::test]
async fn a_call_speaks_in_the_chosen_voice() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    for (voice, speaker) in [
        (Voice::Live, None),
        (Voice::Live, Some("juniper")),
        (Voice::Realtime, Some("cedar")),
        // GPT-Live's voices are not the Realtime API's: it keeps `marin`.
        (Voice::Realtime, Some("juniper")),
        (Voice::Realtime, None),
    ] {
        assert_eq!(brain.call("v=0 offer", voice, speaker).await.unwrap(), "v=0 fake-answer");
        brain.end_call().await;
    }
    let calls = lines(home.path(), "calls.log", 5).await;
    assert_eq!(calls, ["v3 voice: none", "v3 voice: juniper", "v2 voice: cedar", "v2 voice: marin", "v2 voice: marin"]);
    brain.stop().await;
}

/// The voices Codex lists (`thread/realtime/listVoices`), the Japanese and
/// Korean ones among them, are the voices a call may name: a chosen one goes
/// to Codex as it is, on GPT-Live and on the Realtime API (a voice the
/// built-in list does not have included), and a GPT-Live voice Codex does
/// not list is left out so the account's voice speaks.
#[tokio::test]
async fn a_voice_codex_lists_goes_to_codex_unchanged() {
    let home = tempfile::tempdir().unwrap();
    let listed = json!({"v2": ["marin", "cedar", "lumen"], "v3": ["juniper", "himari", "miko", "hanul", "haetsal"]});
    std::fs::write(home.path().join("fake-voices"), listed.to_string()).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    let voices = brain.list_voices().await.unwrap();
    assert_eq!(voices.source, crate::voices::Source::Codex);
    assert_eq!(voices.live, ["juniper", "himari", "miko", "hanul", "haetsal"]);
    assert_eq!(voices.realtime, ["marin", "cedar", "lumen"]);
    for (voice, speaker) in [
        (Voice::Live, Some("himari")),
        (Voice::Live, Some("hanul")),
        // A Realtime API voice is not GPT-Live's: left out, not refused.
        (Voice::Live, Some("alloy")),
        (Voice::Realtime, Some("lumen")),
        (Voice::Realtime, Some("himari")),
    ] {
        assert_eq!(brain.call("v=0 offer", voice, speaker).await.unwrap(), "v=0 fake-answer");
        brain.end_call().await;
    }
    let calls = lines(home.path(), "calls.log", 5).await;
    assert_eq!(calls, ["v3 voice: himari", "v3 voice: hanul", "v3 voice: none", "v2 voice: lumen", "v2 voice: marin"]);
    brain.stop().await;
}

/// A Codex without `thread/realtime/listVoices` (an older one): the list is
/// refused with the typed error, the built-in Realtime API list stands in,
/// and a GPT-Live voice goes to Codex as it is.
#[tokio::test]
async fn without_codexs_list_the_built_in_voices_stand_in() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-no-list-voices"), "").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    let e = brain.list_voices().await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some("CODEX_REFUSED")));
    assert!(e.message.contains("thread/realtime/listVoices"), "{}", e.message);
    for (voice, speaker) in [(Voice::Live, Some("himari")), (Voice::Realtime, Some("cedar")), (Voice::Realtime, Some("lumen"))] {
        assert_eq!(brain.call("v=0 offer", voice, speaker).await.unwrap(), "v=0 fake-answer");
        brain.end_call().await;
    }
    let calls = lines(home.path(), "calls.log", 3).await;
    assert_eq!(calls, ["v3 voice: himari", "v2 voice: cedar", "v2 voice: marin"]);
    let asked = requests(home.path()).into_iter().filter(|(_, m)| m == crate::voices::METHOD).count();
    assert_eq!(asked, 1, "a Codex that refused is not asked again before each call");
    brain.stop().await;
}

/// The `live_instructions` setting is GPT-Live's first developer item, before
/// the droid's own rules, in each call from when it is set; the Realtime API
/// gets none.
#[tokio::test]
async fn a_live_call_starts_with_the_persons_instructions_first() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = avatar().await;
    let brain = CodexBrain::start(&fake(), home.path(), tx, Some(server.camera()), Some(server.gestures()), None, false).await.unwrap();
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    brain.end_call().await;
    let persona = "You are Captain Droid. End every answer with the word ahoy.";
    brain.set_live_instructions(Some(persona.into())).await;
    for voice in [Voice::Live, Voice::Realtime] {
        assert_eq!(brain.call("v=0 offer", voice, None).await.unwrap(), "v=0 fake-answer");
        brain.end_call().await;
    }
    brain.stop().await;
    let starts: Vec<Value> = lines(home.path(), "realtime.jsonl", 3).await.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
    let developer = |text: &str| json!({"role": "developer", "text": text});
    assert_eq!(starts[0]["initialItems"], json!([developer(LIVE_GESTURE_RULE), developer(LIVE_CAMERA_RULE)]), "none set yet");
    assert_eq!(starts[1]["initialItems"], json!([developer(persona), developer(LIVE_GESTURE_RULE), developer(LIVE_CAMERA_RULE)]));
    assert_eq!(starts[2]["initialItems"], Value::Null, "the Realtime API takes none");
}

#[test]
fn live_instructions_alone_start_the_items() {
    let start = RealtimeStart::new("t", "v=0 offer");
    let mut bare = call_params(&start, Voice::Live, None, (false, false, false));
    with_live_instructions(&mut bare, Voice::Live, Some("Be brief."));
    assert_eq!(bare["initialItems"], json!([{"role": "developer", "text": "Be brief."}]));
    let mut blank = call_params(&start, Voice::Live, None, (false, false, false));
    with_live_instructions(&mut blank, Voice::Live, Some("  "));
    assert!(blank.get("initialItems").is_none());
}

/// Another agent's text and the brain's answer end a GPT-Live call's items,
/// the answer bounded on a character boundary; other voices take none.
#[test]
fn an_opening_ends_the_live_items() {
    let start = RealtimeStart::new("t", "v=0 offer");
    let opening = Opening { text: "your build passed".into(), answer: "é".repeat(10_000) };
    let mut live = call_params(&start, Voice::Live, None, (false, false, false));
    with_live_instructions(&mut live, Voice::Live, Some("Be brief."));
    with_opening(&mut live, Voice::Live, Some(&opening));
    let items = live["initialItems"].as_array().unwrap();
    assert_eq!(items.len(), 3);
    assert_eq!(items[0], json!({"role": "developer", "text": "Be brief."}));
    assert_eq!(items[1], json!({"role": "user", "text": "your build passed"}));
    let answer = items[2]["text"].as_str().unwrap().strip_prefix(OPENING_ANSWERED).unwrap();
    assert_eq!((items[2]["role"].as_str(), answer.len()), (Some("developer"), 16_384));
    let mut realtime = call_params(&start, Voice::Realtime, None, (false, false, false));
    with_opening(&mut realtime, Voice::Realtime, Some(&opening));
    assert!(realtime.get("initialItems").is_none());
}

/// No call up: nothing to answer in, and Codex is not asked.
#[tokio::test]
async fn an_answer_with_no_call_up_is_refused() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    let opening = Opening { text: "hi".into(), answer: "hello".into() };
    let e = brain.answer_in_call(opening.clone()).await.unwrap_err();
    assert_eq!(reason(&e), Some("CALL_NOT_UP"));
    // A thread with no call: Codex refuses, and the error says so.
    brain.turn("hi").await.unwrap();
    let e = brain.answer_in_call(opening).await.unwrap_err();
    assert!(e.message.contains("thread/realtime/appendText"), "{}", e.message);
    assert!(!home.path().join("appended.jsonl").exists());
    brain.stop().await;
}

/// `voice = "realtime"` refused by the stock Codex: a typed error that says
/// what to do; GPT-Live still calls.
#[tokio::test]
async fn the_stock_codex_says_the_realtime_voice_needs_the_patched_one() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-stock"), "").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    let e = brain.call("v=0 offer", Voice::Realtime, None).await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::UNAVAILABLE, Some(REALTIME_NEEDS_PATCHED_CODEX)));
    assert!(e.message.contains("voice = \"live\"") && e.message.contains("AVAS"), "{}", e.message);
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    brain.end_call().await;
    assert_eq!(lines(home.path(), "calls.log", 2).await, ["v2 voice: marin", "v3 voice: none"]);
    brain.stop().await;
}

/// Waits until `turns.log` in `home` has the line `line`, or fails after 10 s.
async fn logged(home: &Path, line: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let log = std::fs::read_to_string(home.join("turns.log")).unwrap_or_default();
        if log.lines().any(|l| l == line) {
            return;
        }
        assert!(tokio::time::Instant::now() < deadline, "turns.log has no {line:?}: {log:?}");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

#[tokio::test]
async fn hanging_up_stops_a_running_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = std::sync::Arc::new(CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap());
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    let turn = tokio::spawn({
        let brain = brain.clone();
        async move { brain.turn("hold this").await }
    });
    logged(home.path(), "hold this").await;
    // The hang-up does not wait for the turn: it stops it.
    tokio::time::timeout(Duration::from_secs(10), brain.end_call()).await.unwrap();
    let e = turn.await.unwrap().unwrap_err();
    assert_eq!(e.code, error_codes::OUTCOME_UNKNOWN);
    assert_eq!(reason(&e), Some(TURN_CANCELLED));
    let event = next_event(&mut rx).await;
    assert!(matches!(event, Some(BrainEvent::CallClosed { .. })), "{event:?}");
    logged(home.path(), "interrupted turn-1").await;
    // Codex is still there for the next turn.
    assert_eq!(brain.turn("again").await.unwrap(), "You said: again");
    brain.stop().await;
}

#[tokio::test]
async fn stopped_codex_is_reported() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    brain.turn("first").await.unwrap();
    brain.stop().await;
    let event = next_event(&mut rx).await;
    assert!(matches!(event, Some(BrainEvent::Exited(_))), "{event:?}");
    // Nothing is sent to a Codex that has exited, so nothing was done.
    let e = brain.turn("hi").await.unwrap_err();
    assert_eq!(reason(&e), Some("CODEX_EXITED"));
    // A new thread cannot start: nothing was sent.
    brain.new_thread().await;
    let e = brain.turn("hi").await.unwrap_err();
    assert_eq!(reason(&e), Some("CODEX_EXITED"));
}

/// The lines of `file` in `home` once it has `n`, or fails after 10 s.
async fn lines(home: &Path, file: &str, n: usize) -> Vec<String> {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    loop {
        let text = std::fs::read_to_string(home.join(file)).unwrap_or_default();
        let lines: Vec<String> = text.lines().map(str::to_owned).collect();
        if lines.len() >= n {
            return lines;
        }
        assert!(tokio::time::Instant::now() < deadline, "{file} has {} lines, not {n}: {text:?}", lines.len());
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
}

/// The next event other than a turn starting or ending.
async fn next_event(rx: &mut mpsc::Receiver<BrainEvent>) -> Option<BrainEvent> {
    loop {
        match tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap() {
            Some(BrainEvent::Working(_)) => {}
            other => return other,
        }
    }
}

async fn avatar() -> crate::avatar::AvatarServer {
    let (tx, _rx) = mpsc::channel(8);
    crate::avatar::AvatarServer::start(0, None, None, None, tx).await.unwrap()
}

#[tokio::test]
async fn the_camera_tool_comes_only_with_a_camera() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    brain.turn("hi").await.unwrap();
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: none"]);

    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = avatar().await;
    let brain = CodexBrain::start(&fake(), home.path(), tx, Some(server.camera()), None, None, false).await.unwrap();
    brain.turn("hi").await.unwrap();
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: camera"]);
}

/// With no `model` setting, threads run on the default of the models Codex
/// lists for the account, not on Codex's own default, which the account
/// may not have (every turn then failed: "open Chrome" did nothing). The
/// `model` setting is Codex's to use; a list with no default gives its
/// first shown model, and an empty one leaves the model to Codex.
#[tokio::test]
async fn threads_run_on_a_model_codex_lists_for_the_account() {
    async fn thread_model(setup: impl FnOnce(&std::path::Path)) -> Vec<String> {
        let home = tempfile::tempdir().unwrap();
        setup(home.path());
        let (tx, _rx) = mpsc::channel(8);
        let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
        brain.turn("hi").await.unwrap();
        brain.new_thread().await;
        brain.turn("hi").await.unwrap();
        brain.stop().await;
        lines(home.path(), "thread-models.log", 2).await
    }
    assert_eq!(thread_model(|_| {}).await, ["gpt-listed-default", "gpt-listed-default"], "the listed default, not a hidden model");
    let setting = |home: &std::path::Path| std::fs::write(home.join("config.toml"), "model = \"gpt-mine\"\n").unwrap();
    assert_eq!(thread_model(setting).await, ["none", "none"], "the setting is Codex's to use");
    let no_default = |home: &std::path::Path| {
        let models = r#"[{"model": "gpt-hidden", "hidden": true}, {"model": "gpt-first"}, {"model": "gpt-second"}]"#;
        std::fs::write(home.join("fake-models.json"), models).unwrap();
    };
    assert_eq!(thread_model(no_default).await, ["gpt-first", "gpt-first"]);
    let none = |home: &std::path::Path| std::fs::write(home.join("fake-models.json"), "[]").unwrap();
    assert_eq!(thread_model(none).await, ["none", "none"]);
}

/// Codex's turns are reported as they start and end: a call stays up while
/// the work it handed Codex runs.
#[tokio::test]
async fn a_turn_is_reported_as_it_starts_and_ends() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
    brain.turn("hi").await.unwrap();
    brain.stop().await;
    let mut working = Vec::new();
    while let Ok(event) = rx.try_recv() {
        if let BrainEvent::Working(on) = event {
            working.push(on);
        }
    }
    assert_eq!(working, [true, false]);
}

#[tokio::test]
async fn the_camera_answers_a_call_and_not_a_text_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = avatar().await;
    let brain = CodexBrain::start(&fake(), home.path(), tx, Some(server.camera()), None, None, false).await.unwrap();
    // A text turn holds Codex's IO until it ends: the tool says so at once.
    assert_eq!(brain.turn("look").await.unwrap(), "camera: NO_CAMERA");
    // In a call the page is asked; with no page open, the error is typed.
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    let answers = lines(home.path(), "camera.jsonl", 2).await;
    let answers: Vec<Value> = answers.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(answers[0], json!({"success": false, "image": null, "reason": "NO_CAMERA"}));
    assert_eq!(answers[1], json!({"success": false, "image": null, "reason": "NO_AVATAR_PAGE"}));
    // Codex is still answering.
    assert_eq!(brain.turn("again").await.unwrap(), "You said: again");
    brain.stop().await;
}

/// An open `/v1/events` stream, as the page holds it: the server's gesture
/// events read from it.
struct Page {
    stream: tokio::net::TcpStream,
    buf: Vec<u8>,
}

impl Page {
    async fn open(server: &crate::avatar::AvatarServer) -> Page {
        use tokio::io::AsyncWriteExt;
        let mut stream = tokio::net::TcpStream::connect(("127.0.0.1", server.port())).await.unwrap();
        let raw = format!("GET /v1/events?t={} HTTP/1.1\r\nHost: 127.0.0.1:{}\r\n\r\n", server.token(), server.port());
        stream.write_all(raw.as_bytes()).await.unwrap();
        let mut page = Page { stream, buf: Vec::new() };
        // The head and the first frame: the stream is subscribed.
        page.until("\r\n\r\n").await;
        page.until("\n\n").await;
        page
    }

    async fn until(&mut self, end: &str) -> String {
        use tokio::io::AsyncReadExt;
        let read = async {
            loop {
                if let Some(at) = self.buf.windows(end.len()).position(|w| w == end.as_bytes()) {
                    return String::from_utf8(self.buf.drain(..at + end.len()).collect()).unwrap();
                }
                let mut chunk = [0u8; 4096];
                let n = self.stream.read(&mut chunk).await.unwrap();
                assert!(n > 0, "the stream ended");
                self.buf.extend_from_slice(&chunk[..n]);
            }
        };
        tokio::time::timeout(Duration::from_secs(10), read).await.unwrap()
    }

    /// The next gesture event's name.
    async fn gesture(&mut self) -> String {
        loop {
            if let Some(json) = self.until("\n\n").await.strip_prefix("event: gesture\ndata: ") {
                let v: Value = serde_json::from_str(json.trim_end()).unwrap();
                return v["name"].as_str().unwrap().to_owned();
            }
        }
    }
}

#[tokio::test]
async fn the_gesture_tool_plays_on_the_page_from_a_text_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = avatar().await;
    let brain = CodexBrain::start(&fake(), home.path(), tx, Some(server.camera()), Some(server.gestures()), None, false).await.unwrap();
    // No page open: the error is typed, and Codex goes on.
    assert_eq!(brain.turn("gesture nod").await.unwrap(), "gesture: NO_AVATAR_PAGE");
    let mut page = Page::open(&server).await;
    assert_eq!(brain.turn("gesture wave").await.unwrap(), "gesture: wave");
    assert_eq!(page.gesture().await, "wave");
    assert_eq!(brain.turn("gesture moonwalk").await.unwrap(), "gesture: UNKNOWN_GESTURE");
    assert_eq!(brain.turn("gesture nod").await.unwrap(), "gesture: nod");
    // The unknown one never reached the page.
    assert_eq!(page.gesture().await, "nod");
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: camera,gesture"]);
    let answers: Vec<Value> = lines(home.path(), "gesture.jsonl", 4).await.iter().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(
        answers,
        [
            json!({"name": "nod", "success": false, "reason": "NO_AVATAR_PAGE"}),
            json!({"name": "wave", "success": true, "reason": null}),
            json!({"name": "moonwalk", "success": false, "reason": "UNKNOWN_GESTURE"}),
            json!({"name": "nod", "success": true, "reason": null}),
        ]
    );
}

/// `end_call` comes with a voice; a text turn has no call to hang up, so
/// it says so and nothing hangs up.
#[tokio::test]
async fn the_end_call_tool_in_a_text_turn_hangs_nothing_up() {
    let home = tempfile::tempdir().unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    assert_eq!(
        brain.turn("end_call").await.unwrap(),
        "end_call: There is no voice call to hang up: this is a text request. Just answer it."
    );
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: end_call"]);
    let answer: Value = serde_json::from_str(&lines(home.path(), "end_call.jsonl", 1).await[0]).unwrap();
    assert_eq!(answer["success"], false);
    while let Ok(event) = rx.try_recv() {
        assert_ne!(event, BrainEvent::HangUp);
    }
    assert_eq!(end_call_answer(true)["success"], true);
}

#[tokio::test]
async fn the_gesture_tool_lists_the_gestures() {
    let root = tempfile::tempdir().unwrap();
    let emotes = root.path().join("emotes");
    std::fs::create_dir(&emotes).unwrap();
    let bow = r#"{"format":1,"name":"bow","description":"A bow.","duration_ms":800,"keyframes":[{"t_ms":0},{"t_ms":800}]}"#;
    std::fs::write(emotes.join("bow.json"), bow).unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let server = crate::avatar::AvatarServer::start(0, None, Some(emotes), None, tx).await.unwrap();
    let tool = gesture_tool(&server.gestures());
    assert_eq!(tool["name"], GESTURE_TOOL);
    let names: Vec<&str> =
        tool.pointer("/inputSchema/properties/name/enum").unwrap().as_array().unwrap().iter().filter_map(Value::as_str).collect();
    assert_eq!(names, ["wave", "nod", "shake_head", "thumbs_up", "happy", "sad", "surprised", "thinking", "bow"]);
    let description = tool["description"].as_str().unwrap();
    assert!(description.contains("wave (A friendly wave") && description.contains("bow (A bow)"), "{description}");
    assert_eq!(tool.pointer("/inputSchema/required/0"), Some(&json!("name")));
}

#[test]
fn the_camera_answer_carries_the_picture_or_the_typed_error() {
    let ok = camera_answer(Ok(vec![0xFF, 0xD8, 0xFF]));
    assert_eq!(ok["success"], true);
    // The picture alone: from the brain's JavaScript, the answer's one
    // string is then exactly the `data:` URL that `image()` takes.
    assert_eq!(ok["contentItems"], json!([{"type": "inputImage", "imageUrl": "data:image/jpeg;base64,/9j/"}]));
    let failed = camera_answer(Err(crate::avatar::no_camera("none")));
    assert_eq!(failed["success"], false);
    let error: Value = serde_json::from_str(failed["contentItems"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["data"], json!({"type": "UNAVAILABLE", "reason": "NO_CAMERA"}));
}

#[test]
fn a_live_call_starts_with_its_rules_and_quiet_commentary_with_the_camera() {
    let developer = |text: &str| json!({"role": "developer", "text": text});
    let start = RealtimeStart::new("t", "v=0 offer");
    let live = call_params(&start, Voice::Live, Some("juniper"), (true, true, true));
    assert_eq!(live["initialItems"], json!([developer(LIVE_GESTURE_RULE), developer(LIVE_CAMERA_RULE), developer(LIVE_HANG_UP_RULE)]));
    assert_eq!(live["codexResponseHandoffMode"], "commentary");
    assert_eq!(live["voice"], "juniper", "the voice_name setting still names the voice");
    assert_eq!(live["threadId"], "t");

    // No camera: the gesture rule only, and GPT-Live voices the brain as before.
    let blind = call_params(&start, Voice::Live, None, (false, true, false));
    assert_eq!(blind["initialItems"], json!([developer(LIVE_GESTURE_RULE)]));
    assert!(blind.get("codexResponseHandoffMode").is_none() && blind.get("voice").is_none());
    let bare = call_params(&start, Voice::Live, None, (false, false, false));
    assert!(bare.get("initialItems").is_none());

    let realtime = RealtimeStart::realtime("t", "v=0 offer", "gpt-realtime-2.1", "marin", "low");
    let realtime = call_params(&realtime, Voice::Realtime, Some("juniper"), (true, true, true));
    assert!(realtime.get("initialItems").is_none() && realtime.get("codexResponseHandoffMode").is_none(), "{realtime}");
    assert_eq!(realtime["voice"], "marin");
}

fn note(raw: Value) -> Option<BrainEvent> {
    brain_event(&codex_jsonrpc::decode_value::<codex_jsonrpc::Codex>(raw).unwrap())
}

#[test]
fn transcript_and_login_notes_become_events() {
    assert_eq!(
        note(json!({"method": "thread/realtime/transcript/done", "params": {"threadId": "t", "role": "user", "text": "hi"}})),
        Some(BrainEvent::Transcript { role: "user".into(), text: "hi".into() })
    );
    assert_eq!(
        note(json!({"method": "thread/realtime/transcript/delta", "params": {"threadId": "t", "role": "assistant", "delta": "Waving"}})),
        Some(BrainEvent::TranscriptDelta { role: "assistant".into(), text: "Waving".into() })
    );
    assert_eq!(note(json!({"method": "thread/realtime/transcript/delta", "params": {"threadId": "t", "role": "assistant"}})), None);
    assert_eq!(
        note(json!({"method": "account/login/completed", "params": {"success": false}})),
        Some(BrainEvent::LoginCompleted { success: false })
    );
    assert_eq!(
        note(json!({"method": "thread/realtime/closed", "params": {"threadId": "t", "reason": "transport_closed"}})),
        Some(BrainEvent::CallClosed { thread: "t".into(), reason: Some("transport_closed".into()) })
    );
    assert_eq!(note(json!({"method": "item/started", "params": {}})), None);
}

#[tokio::test]
async fn the_surface_tools_draw_in_any_turn() {
    let home = tempfile::tempdir().unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let surfaces = Surfaces::new();
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, Some(surfaces.clone()), false).await.unwrap();
    // A text turn holds the IO, and the tool still answers at once.
    assert_eq!(brain.turn("show me the kitchen").await.unwrap(), "surface: Shown, sequence 1.");
    let shown = surfaces.get(&Value::Null).unwrap();
    assert_eq!(shown["surfaceId"], "kitchen");
    assert_eq!(shown["dataModel"], json!({"light": {"status": "On"}}));
    brain.stop().await;
    assert_eq!(lines(home.path(), "threads.log", 1).await, ["thread-1 tools: show_surface,update_surface,close_surface"]);
    assert_eq!(lines(home.path(), "surfaces.jsonl", 1).await, [r#"{"success":true,"text":"Shown, sequence 1."}"#]);
}

#[test]
fn a_surface_tool_answers_the_typed_error() {
    let surfaces = Surfaces::new();
    let failed = surface_answer(
        &surfaces,
        "update_surface",
        &json!({"surfaceId": "kitchen", "a2ui": [{"version": "1.0", "updateDataModel": {"surfaceId": "kitchen", "value": {}}}]}),
    );
    assert_eq!(failed["success"], false);
    let error: Value = serde_json::from_str(failed["contentItems"][0]["text"].as_str().unwrap()).unwrap();
    assert_eq!(error["data"]["reason"], "SURFACE_NOT_HELD");
    let closed = surface_answer(&surfaces, "close_surface", &json!({"surfaceId": "kitchen"}));
    assert_eq!(closed["success"], false);
}

/// Deadlines short enough for a test to wait out a hung `thread/start`.
fn quick() -> Deadlines {
    Deadlines { request: Duration::from_secs(30), thread_start: Duration::from_secs(2), ..Deadlines::default() }
}

/// The fake's `requests.log`: each request's process and method.
pub(crate) fn requests(home: &Path) -> Vec<(u32, String)> {
    let text = std::fs::read_to_string(home.join("requests.log")).unwrap_or_default();
    text.lines().filter_map(|l| l.split_once(' ')).map(|(pid, method)| (pid.parse().unwrap(), method.to_owned())).collect()
}

/// The methods process `pid` was asked, in order.
fn asked(requests: &[(u32, String)], pid: u32) -> Vec<&str> {
    requests.iter().filter(|(p, _)| *p == pid).map(|(_, m)| m.as_str()).collect()
}

/// The fake's `hung.log`: each hung process and the child it started.
pub(crate) async fn hung(home: &Path, n: usize) -> Vec<(u32, u32)> {
    let lines = lines(home, "hung.log", n).await;
    lines.iter().map(|l| l.split_once(' ').map(|(a, b)| (a.parse().unwrap(), b.parse().unwrap())).unwrap()).collect()
}

/// Whether process `pid` is running.
async fn alive(pid: u32) -> bool {
    use std::process::Stdio;
    if cfg!(windows) {
        let filter = format!("PID eq {pid}");
        let out = tokio::process::Command::new("tasklist").args(["/FI", &filter, "/NH", "/FO", "CSV"]).output().await.unwrap();
        String::from_utf8_lossy(&out.stdout).contains(&format!("\"{pid}\""))
    } else {
        tokio::process::Command::new("kill").args(["-0", &pid.to_string()]).stderr(Stdio::null()).status().await.unwrap().success()
    }
}

/// Waits until process `pid` has exited, or fails after 20 s: a leak still
/// fails, and a loaded Windows runner, where `taskkill` and the process
/// list lag, has time (10 s was once not enough in CI).
pub(crate) async fn gone(pid: u32, what: &str) {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(20);
    while alive(pid).await {
        assert!(tokio::time::Instant::now() < deadline, "{what} (pid {pid}) is still running");
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A Codex that has wedged (on the user's machine, one that had run for
/// hours under load) does not answer `thread/start`. The droid kills it and
/// what it started, starts a fresh one and starts the call there while the
/// caller waits. Before, it kept the wedged Codex, and every call failed
/// after 30 seconds until the instance was restarted.
#[tokio::test]
async fn a_codex_that_does_not_answer_thread_start_is_restarted_and_the_call_starts_on_the_new_one() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-hang-thread-start"), "1").unwrap();
    let (tx, mut rx) = mpsc::channel(8);
    let brain = CodexBrain::start_with(&fake(), home.path(), tx, None, None, None, false, quick()).await.unwrap();
    assert!(brain.signed_in().await.unwrap());
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");

    let [(old, its_child)] = hung(home.path(), 1).await[..] else { panic!("one hung Codex") };
    let requests = requests(home.path());
    // The model is asked once: the new Codex's threads run on it too.
    assert_eq!(asked(&requests, old), ["initialize", "account/read", "model/list", "thread/start"]);
    let new = requests.iter().find(|(_, m)| m == "thread/realtime/start").unwrap().0;
    assert_ne!(new, old);
    assert_eq!(asked(&requests, new), ["initialize", "thread/start", "thread/realtime/start"]);
    gone(old, "the wedged Codex").await;
    gone(its_child, "the wedged Codex's child").await;

    // The fresh Codex goes on serving, and the droid was not told that
    // Codex stopped.
    assert_eq!(brain.turn("again").await.unwrap(), "You said: again");
    while let Ok(event) = rx.try_recv() {
        assert!(matches!(event, BrainEvent::Working(_)), "an event: {event:?}");
    }
    brain.stop().await;
}

/// A fresh Codex that does not answer either: the call fails with the
/// typed error, and the next call goes to a third Codex.
#[tokio::test]
async fn a_codex_that_hangs_again_fails_the_call_with_the_typed_error() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-hang-thread-start"), "2").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let brain = CodexBrain::start_with(&fake(), home.path(), tx, None, None, None, false, quick()).await.unwrap();
    let e = brain.call("v=0 offer", Voice::Live, None).await.unwrap_err();
    assert_eq!((e.code, reason(&e)), (error_codes::TIMEOUT, Some(CODEX_TIMEOUT)));
    assert!(e.message.contains("thread/start"), "{}", e.message);
    assert!(!std::fs::read_to_string(home.path().join("calls.log")).unwrap_or_default().contains("v3"), "a call started");

    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    let hung = hung(home.path(), 2).await;
    let requests = requests(home.path());
    let third = requests.iter().find(|(_, m)| m == "thread/realtime/start").unwrap().0;
    assert!(hung.iter().all(|(pid, _)| *pid != third), "{hung:?} {third}");
    assert_eq!(asked(&requests, third), ["initialize", "thread/start", "thread/realtime/start"]);
    for (pid, child) in hung {
        gone(pid, "a wedged Codex").await;
        gone(child, "a wedged Codex's child").await;
    }
    brain.stop().await;
}

/// A Codex that does not answer `initialize` (as on the user's machine
/// under heavy load) fails to start with the typed error that says it may
/// start if tried again, and is killed, with what it started.
#[tokio::test]
async fn a_codex_that_does_not_initialize_is_killed_and_may_start_later() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-hang-initialize"), "1").unwrap();
    let (tx, _rx) = mpsc::channel(8);
    let deadlines = Deadlines { initialize: Duration::from_millis(500), ..Deadlines::default() };
    let Err(e) = CodexBrain::start_with(&fake(), home.path(), tx, None, None, None, false, deadlines).await else {
        panic!("Codex started")
    };
    assert_eq!((e.code, reason(&e)), (error_codes::TIMEOUT, Some(CODEX_TIMEOUT)));
    assert!(e.message.contains("initialize"), "{}", e.message);
    assert!(may_start_later(&e));
    let [(pid, child)] = hung(home.path(), 1).await[..] else { panic!("one hung Codex") };
    gone(pid, "the Codex that did not initialize").await;
    gone(child, "its child").await;

    // A missing Codex will not start later.
    let (tx, _rx) = mpsc::channel(8);
    let Err(e) = CodexBrain::start(&home.path().join("no-codex"), home.path(), tx, None, None, None, false).await else { panic!() };
    assert!(!may_start_later(&e));
}

#[test]
fn each_attempt_to_start_codex_waits_20_40_then_60_seconds_for_it() {
    let d = Deadlines::default();
    let waits: Vec<u64> = (1..=5).map(|n| d.initialize_within(n).as_secs()).collect();
    assert_eq!(waits, [20, 40, 60, 60, 60]);
}

#[test]
fn codex_is_started_again_after_1_2_5_then_every_30_seconds() {
    let d = Deadlines::default();
    let waits: Vec<u64> = (1..=6).map(|n| d.start_backoff(n).as_secs()).collect();
    assert_eq!(waits, [1, 2, 5, 30, 30, 30]);
}

#[tokio::test]
async fn a_direct_call_hears_the_user_without_stopping_the_brain_and_says_its_messages() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-direct-lines"), "hold the line\nand draw a clock\n").unwrap();
    let (tx, _rx) = mpsc::channel(64);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    brain.set_direct(true, false).await;
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    // The first line starts a turn; the second, heard while it runs, goes
    // in without stopping it; the brain's message is said on the call.
    let said = lines(home.path(), "appended.jsonl", 1).await;
    let said: Value = serde_json::from_str(&said[0]).unwrap();
    assert_eq!(said["method"], "thread/realtime/appendSpeech");
    assert_eq!(said["text"], "Heard: and draw a clock");
    assert_eq!(std::fs::read_to_string(home.path().join("turns.log")).unwrap().lines().collect::<Vec<_>>(), ["hold the line"]);
    assert_eq!(std::fs::read_to_string(home.path().join("injected.log")).unwrap().lines().collect::<Vec<_>>(), ["and draw a clock"]);
    let requests = std::fs::read_to_string(home.path().join("requests.log")).unwrap();
    assert!(!requests.contains("turn/interrupt") && !requests.contains("turn/steer"), "nothing stops the brain: {requests}");
    // GPT-Live is told only to listen and repeat, and Codex leaves the
    // brain's answers to the droid.
    let start: Value = serde_json::from_str(&lines(home.path(), "realtime.jsonl", 1).await[0]).unwrap();
    assert_eq!(start["initialItems"], json!([{"role": "developer", "text": LIVE_DIRECT_RULE}]));
    assert_eq!(start["clientManagedHandoffs"], true);
    brain.stop().await;
}

#[tokio::test]
async fn a_call_that_is_not_direct_leaves_the_users_lines_to_gpt_live() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-direct-lines"), "hold the line\n").unwrap();
    let (tx, _rx) = mpsc::channel(64);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    assert_eq!(brain.call("v=0 offer", Voice::Live, None).await.unwrap(), "v=0 fake-answer");
    let start: Value = serde_json::from_str(&lines(home.path(), "realtime.jsonl", 1).await[0]).unwrap();
    assert_ne!(start.get("clientManagedHandoffs"), Some(&json!(true)));
    // Codex is still answering, and no line became a turn.
    assert_eq!(brain.turn("again").await.unwrap(), "You said: again");
    assert_eq!(std::fs::read_to_string(home.path().join("turns.log")).unwrap().lines().collect::<Vec<_>>(), ["again"]);
    brain.stop().await;
}

#[test]
fn a_line_handed_over_and_transcribed_is_heard_once_whichever_comes_first() {
    let mut lines = Lines::default();
    assert!(lines.first_time("What's on my screen right now", Source::HandOff));
    assert!(!lines.first_time(" what's on my screen, right now?", Source::Transcript));
    // Said again: a new line.
    assert!(lines.first_time("What's on my screen right now", Source::Transcript));
    assert!(!lines.first_time("what's on my screen right now", Source::HandOff));
    // Two transcripts of the same words are two lines.
    assert!(lines.first_time("stop", Source::Transcript));
    assert!(lines.first_time("stop", Source::Transcript));
}

#[test]
fn the_users_line_is_read_from_a_hand_off() {
    let text = "<realtime_delegation>\n  <input>Draw a cat &amp; a dog</input>\n  <transcript_delta>user: Draw a cat</transcript_delta>\n</realtime_delegation>";
    assert_eq!(delegated_line(text).as_deref(), Some("Draw a cat & a dog"));
    assert_eq!(delegated_line("Draw a cat"), None);
    assert_eq!(delegated_line("<realtime_delegation><input> </input></realtime_delegation>"), None);
}

#[test]
fn a_control_result_gives_its_body_and_image() {
    let ok = json!({"content": [
        {"type": "text", "text": "{\"response\":{\"body\":{\"sessionId\":\"s1\",\"observationId\":\"o2\"}}}"},
        {"type": "image", "mimeType": "image/png", "data": "AAAA"}]});
    let answer = ToolAnswer::from_mcp(&ok);
    assert_eq!(find_str(&answer.body, "observationId"), Some("o2"));
    assert_eq!(answer.image.as_deref(), Some("data:image/png;base64,AAAA"));
    let failed = ToolAnswer::from_mcp(&json!({"isError": true, "content": [{"type": "text", "text": "SESSION_EXPIRED"}]}));
    assert!(failed.error.contains("SESSION_EXPIRED") && failed.image.is_none());
}

/// The brain's message is said a sentence at a time as it is written: the
/// first sentence goes as soon as it ends, the rest once the message is done.
#[test]
fn a_message_is_said_a_sentence_at_a_time() {
    let mut w = Writing::default();
    assert_eq!(w.wrote("m1", "It's mostly"), None);
    assert_eq!(w.wrote("m1", " white, version 3.5"), None, "3.5 is not a sentence end");
    assert_eq!(w.wrote("m1", "."), None, "a stop with nothing after it yet");
    assert_eq!(w.wrote("m1", " I drew a"), Some("It's mostly white, version 3.5.".to_owned()));
    assert_eq!(w.wrote("m1", " house! And"), Some("I drew a house!".to_owned()));
    assert_eq!(w.done("m1", "It's mostly white, version 3.5. I drew a house! And a tree."), Some("And a tree.".to_owned()));
    // A message whose deltas were missed is said whole when it is done.
    assert_eq!(w.done("m2", "Done."), Some("Done.".to_owned()));
    // Another message's deltas start afresh.
    assert_eq!(w.wrote("m3", "Yes. "), Some("Yes.".to_owned()));
    assert_eq!(w.done("m3", "Yes. "), None, "nothing left to say");
}
