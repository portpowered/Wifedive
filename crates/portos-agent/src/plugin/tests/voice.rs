use super::*;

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
        own_codex_home: None,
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
        own_codex_home: None,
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
    for action in ["choose-agent", "settings", "screen", "setup", "start-at-sign-in off"] {
        let reply = page_post(&droid, "/v1/tray", action.as_bytes()).await;
        assert!(reply.starts_with("HTTP/1.1 200"), "{action}: {reply}");
    }
    let log = std::fs::read_to_string(home.join("fake-tray.log")).unwrap();
    let acted: Vec<&str> = log.lines().filter(|l| *l != "--status").collect();
    assert_eq!(acted, ["--start-at-sign-in on", "--choose-agent", "--settings", "--screen", "--setup", "--start-at-sign-in off"]);

    std::fs::write(home.join("fake-tray-fail"), "").unwrap();
    let reply = page_post(&droid, "/v1/tray", b"setup").await;
    assert!(
        reply.starts_with("HTTP/1.1 409") && reply.ends_with("The Port OS Wifedive tray failed: the running tray did not answer"),
        "{reply}"
    );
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
        own_codex_home: None,
    };
    std::fs::create_dir_all(data.join("codex")).unwrap();
    let droid = Droid::start(settings(), paths, None).await.unwrap();
    let s = until(&droid, "idle", |s| s.state == "idle").await;
    assert!(s.problem.unwrap_or_default().contains("--trust"));
}

/// The same saved direct settings take different call paths after setup.
#[tokio::test]
async fn direct_speech_and_screen_apply_only_to_the_live_call() {
    let mut config = json!({"avatar": "none", "wake_engine": "off", "direct_speech": true, "direct_screen": true});
    let files = [("auth.json", "{}"), ("fake-direct-lines", "hello")];
    let launch = |config: &Value| configured_droid(Settings::from_config(config).unwrap(), &files, Deadlines::default());
    let (dir, live) = launch(&config).await;
    click_and_call(&live).await;
    assert_eq!(jsonl(&dir, "realtime.jsonl", 1).await[0]["clientManagedHandoffs"], true);
    // The fake refuses the screen tool, so the spoken line still goes through as text.
    // The colon ends the first spoken phrase before the turn finishes.
    let speech = jsonl(&dir, "appended.jsonl", 2).await;
    assert_eq!(speech[0]["text"], "You said:");
    assert_eq!(speech[1]["text"], "hello");
    let requests = crate::codex::tests::requests(&dir.path().join("codex"));
    assert!(requests.iter().any(|(_, method)| method == "mcpServer/tool/call"));
    drop(live);
    crate::codex::tests::gone(requests[0].0, "the direct call's fake Codex").await;

    config["voice"] = "wifedive".into();
    let (dir, wifedive) = launch(&config).await;
    let reply = page_post(&wifedive, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"));
    eventually("Wifedive to start", || call::sent(&dir).iter().any(|(name, _)| name == "start-call").then_some(())).await;
    let requests = eventually("Wifedive's account read", || {
        let log = crate::codex::tests::requests(&dir.path().join("codex"));
        log.iter().any(|(_, method)| method == "account/rateLimits/read").then_some(log)
    })
    .await;
    assert!(requests.iter().all(|(_, method)| matches!(method.as_str(), "initialize" | "account/rateLimits/read")));
}
