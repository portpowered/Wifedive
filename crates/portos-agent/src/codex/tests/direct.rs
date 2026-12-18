use super::*;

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

#[tokio::test]
async fn delayed_answers_do_not_cross_a_hang_up_or_disconnect() {
    for remote_close in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        std::fs::write(path.join("fake-direct-lines"), "hold this").unwrap();
        std::fs::write(path.join("fake-late-answer"), "").unwrap();
        if remote_close {
            std::fs::write(path.join("fake-close-held-call"), "").unwrap();
        }
        let (tx, mut rx) = mpsc::channel(32);
        let brain = CodexBrain::start(&fake(), path, tx, None, None, None, true).await.unwrap();
        brain.set_direct(true, false).await;
        brain.call("v=0 offer", Voice::Live, None).await.unwrap();
        assert!(matches!(next_event(&mut rx).await, Some(BrainEvent::Transcript { .. })));
        if remote_close {
            assert!(matches!(next_event(&mut rx).await, Some(BrainEvent::CallClosed { .. })));
        } else {
            assert_eq!(tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap(), Some(BrainEvent::Working(true)));
            brain.end_call().await;
        }

        std::fs::write(path.join("fake-direct-lines"), "second call").unwrap();
        brain.call("v=0 offer", Voice::Live, None).await.unwrap();
        let first = tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap();
        assert!(matches!(first, Some(BrainEvent::Transcript { text, .. }) if text == "second call"));
        // The matching turn completion follows all speech appends on the wire.
        for on in [true, false] {
            assert_eq!(tokio::time::timeout(Duration::from_secs(10), rx.recv()).await.unwrap(), Some(BrainEvent::Working(on)));
        }
        brain.stop().await;
        let said = std::fs::read_to_string(path.join("appended.jsonl")).unwrap();
        let messages: Vec<Value> = said.lines().map(|s| serde_json::from_str(s).unwrap()).collect();
        assert_eq!(messages.iter().map(|m| &m["text"]).collect::<Vec<_>>(), ["You said:", "second call"]);
        assert!(messages.iter().all(|m| m["thread"] == "thread-2"));
        assert_eq!(lines(path, "turns.log", 2).await, ["hold this", "second call"]);
        assert!(!path.join("injected.log").exists());
    }
}

#[tokio::test]
async fn losing_a_direct_request_reply_after_dispatch_is_outcome_unknown() {
    for (method, mode, words, log) in
        [("turn/start", "disconnect", "first", "turns.log"), ("thread/inject_items", "timeout", "hold this\nsecond", "injected.log")]
    {
        let home = tempfile::tempdir().unwrap();
        let path = home.path();
        std::fs::write(path.join("fake-direct-lines"), words).unwrap();
        std::fs::write(path.join("fake-lose-reply"), format!("{mode} {method}")).unwrap();
        let (tx, mut rx) = mpsc::channel(16);
        let deadlines = Deadlines { request: Duration::from_secs(2), ..Deadlines::default() };
        let brain = CodexBrain::start_with(&fake(), path, tx, None, None, None, true, deadlines).await.unwrap();
        brain.set_direct(true, false).await;
        brain.call("v=0 offer", Voice::Live, None).await.unwrap();
        for _ in words.lines() {
            assert!(matches!(next_event(&mut rx).await, Some(BrainEvent::Transcript { .. })));
        }
        let failed = next_event(&mut rx).await;
        if mode == "timeout" {
            std::fs::remove_file(path.join("fake-direct-lines")).unwrap();
            brain.call("v=0 offer", Voice::Live, None).await.unwrap();
            let workers: Vec<_> = requests(path).into_iter().filter(|(_, m)| m == "thread/realtime/start").map(|(pid, _)| pid).collect();
            assert_eq!(workers.len(), 2);
            assert_ne!(workers[0], workers[1]);
        } else {
            assert!(matches!(next_event(&mut rx).await, Some(BrainEvent::Exited(_))));
        }
        brain.stop().await;
        let Some(BrainEvent::DirectFailed(error)) = failed else { panic!("missing direct failure") };
        assert_eq!(error.code, error_codes::OUTCOME_UNKNOWN);
        assert_eq!(error.kind(), Some("OUTCOME_UNKNOWN"));
        assert_eq!(reason(&error), Some("CODEX_LOST"));
        assert_eq!(lines(path, log, 1).await, [words.lines().next_back().unwrap()]);
        assert_eq!(requests(path).iter().filter(|(_, m)| m == method).count(), 1);
    }
}

/// Capture the actual agent process's stderr, including any child diagnostics
/// forwarded by the launcher. Never include the captured bytes in a failure.
#[tokio::test]
async fn codex_diagnostics_never_reach_the_agent_log() {
    const CHILD: &str = "PORTOS_TEST_DIAGNOSTIC_CHILD";
    if std::env::var_os(CHILD).is_some() {
        let home = tempfile::tempdir().unwrap();
        std::fs::write(home.path().join("fake-secret-diagnostic"), "").unwrap();
        let (tx, _rx) = mpsc::channel(16);
        let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
        brain.set_direct(true, false).await;
        brain.call("v=0 offer", Voice::Live, None).await.unwrap();
        brain.end_call().await;
        brain.stop().await;
        assert!(home.path().join("diagnostic-sent.log").exists());
        return;
    }

    let output = std::process::Command::new(std::env::current_exe().unwrap())
        .args(["--exact", std::thread::current().name().unwrap(), "--nocapture"])
        .env(CHILD, "1")
        .output()
        .unwrap();
    assert!(output.status.success(), "diagnostic worker check failed");
    let log = String::from_utf8_lossy(&output.stderr);
    assert!(log.contains("codex note: thread/realtime/sdp (direct)"), "agent log was not captured");
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        assert!(!log.contains(secret), "Codex diagnostic leaked into the agent log");
    }
}
