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

#[tokio::test]
async fn grok_delegate_answers_live_without_a_codex_turn_or_screen_tool() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-direct-lines"), "first question\nsecond question").unwrap();
    let (tx, _events) = mpsc::channel(32);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    brain.set_direct(true, true).await;
    let agent: Respond =
        Arc::new(|question, _| Box::pin(async move { Ok(AgentAnswer { text: format!("Answered {question}"), hang_up: false }) }));
    let answer = brain.call_with_agent("v=0 offer", None, agent).await.unwrap();
    assert_eq!(answer, "v=0 fake-answer");
    let answers = lines(home.path(), "appended.jsonl", 2).await;
    for (raw, expected) in answers.iter().zip(["Answered first question", "Answered second question"]) {
        let value: Value = serde_json::from_str(raw).unwrap();
        assert_eq!(value["method"], "thread/realtime/appendSpeech");
        assert_eq!(value["text"], expected);
    }
    let requests = std::fs::read_to_string(home.path().join("requests.log")).unwrap();
    for forbidden in ["turn/start", "thread/inject_items", "mcpServer/tool/call"] {
        assert!(!requests.contains(forbidden), "{requests}");
    }
    brain.end_call().await;
    brain.stop().await;
}

#[tokio::test]
async fn grok_delegate_in_live_cancels_on_hangup() {
    let home = tempfile::tempdir().unwrap();
    std::fs::write(home.path().join("fake-direct-lines"), "hold it").unwrap();
    let (tx, _events) = mpsc::channel(32);
    let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, true).await.unwrap();
    brain.set_direct(true, false).await;
    let (started, mut started_rx) = mpsc::channel(1);
    let agent: Respond = Arc::new(move |_, _| {
        let started = started.clone();
        Box::pin(async move {
            let (tx, rx) = oneshot::channel::<()>();
            let _ = started.send(rx).await;
            std::future::pending::<()>().await;
            drop(tx);
            unreachable!()
        })
    });
    brain.call_with_agent("v=0 offer", None, agent).await.unwrap();
    let dropped = tokio::time::timeout(Duration::from_secs(10), started_rx.recv()).await.unwrap().unwrap();
    brain.end_call().await;
    assert!(tokio::time::timeout(Duration::from_secs(5), dropped).await.unwrap().is_err());
    assert!(!home.path().join("appended.jsonl").exists());
    brain.stop().await;
}

async fn mixed_call(home: &Path, agent: Respond) -> (CodexBrain, mpsc::Receiver<BrainEvent>) {
    let (tx, events) = mpsc::channel(32);
    let brain = CodexBrain::start(&fake(), home, tx, None, None, None, true).await.unwrap();
    brain.set_direct(true, false).await;
    brain.call_with_agent("v=0 offer", None, agent).await.unwrap();
    (brain, events)
}

#[tokio::test]
async fn a_refused_pre_takeover_request_preserves_the_mixed_call_and_the_next_line() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    std::fs::write(home.join("fake-direct-lines"), "stale request\nfresh request").unwrap();
    let agent: Respond = Arc::new(|task, _| {
        Box::pin(async move {
            if task == "stale request" {
                return Err(typed(error_codes::CONFLICT, "USER_ACTIVE", "Stopped."));
            }
            assert_eq!(task, "fresh request");
            Ok(AgentAnswer { text: "Fresh answer".into(), hang_up: false })
        })
    });
    let (brain, mut events) = mixed_call(home, agent).await;
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if std::fs::read_to_string(home.join("appended.jsonl")).unwrap_or_default().contains("Fresh answer") {
                break;
            }
            assert!(!matches!(events.try_recv(), Ok(BrainEvent::DirectFailed(_))));
            tokio::task::yield_now().await;
        }
    })
    .await
    .unwrap();
    brain.end_call().await;
    brain.stop().await;
}

#[tokio::test]
async fn spoken_controls_preempt_a_running_job_and_discard_queued_actions() {
    const FIRST: &str = "Stop the music.";
    const AFTER: &str = "Cancel my appointment.";
    for (control, hang_up) in [
        ("Stop!", false),
        ("Please cancel.", false),
        ("Hang up, please.", true),
        ("<realtime_delegation><input>Cancel</input></realtime_delegation>\nCancel!", false),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        let gate = home.join("fake-wait-direct-after-first");
        std::fs::write(&gate, "").unwrap();
        std::fs::write(home.join("fake-direct-lines"), format!("{FIRST}\nqueued action\n{control}\n{AFTER}")).unwrap();
        let (started, mut jobs) = mpsc::unbounded_channel();
        let agent: Respond = Arc::new(move |task, _| {
            let started = started.clone();
            Box::pin(async move {
                let (alive, dropped) = oneshot::channel::<()>();
                started.send((task.clone(), dropped)).unwrap();
                if task == FIRST {
                    std::future::pending::<()>().await;
                }
                drop(alive);
                Ok(AgentAnswer { text: "Done.".into(), hang_up: false })
            })
        });
        let (brain, mut events) = mixed_call(home, agent).await;
        let limit = Duration::from_secs(10);
        let (first, dropped) = tokio::time::timeout(limit, jobs.recv()).await.unwrap().unwrap();
        assert_eq!(first, FIRST);
        std::fs::remove_file(gate).unwrap();
        assert!(tokio::time::timeout(limit, dropped).await.unwrap().is_err());
        let mut hung_up = false;
        loop {
            match next_event(&mut events).await.unwrap() {
                BrainEvent::HangUp => hung_up = true,
                BrainEvent::Transcript { text, .. } if text == AFTER => break,
                BrainEvent::Transcript { .. } => {}
                event => panic!("unexpected event: {event:?}"),
            }
        }
        assert_eq!(hung_up, hang_up);
        let said = lines(home, "appended.jsonl", if hang_up { 1 } else { 2 }).await;
        assert!(said[0].contains("may already have gone through"));
        if !hang_up {
            assert_eq!(jobs.try_recv().unwrap().0, AFTER);
        }
        brain.end_call().await;
        brain.stop().await;
        assert!(jobs.try_recv().is_err());
        assert!(!requests(home).iter().any(|(_, m)| m == "turn/start" || m == "thread/inject_items"));
    }
}

#[tokio::test]
async fn a_refused_handoff_interrupt_or_spoken_answer_warns_without_replaying_an_action() {
    for (method, words, expected) in [
        ("turn/interrupt", "<realtime_delegation><input>Act</input></realtime_delegation>\nAct", None),
        ("thread/realtime/appendSpeech", "Act\nQueued", Some("Act")),
    ] {
        let dir = tempfile::tempdir().unwrap();
        let home = dir.path();
        std::fs::write(home.join("fake-direct-lines"), words).unwrap();
        let refusal = json!({"method": method, "error": {"code": -32600, "message": "private server response"}});
        std::fs::write(home.join("fake-refusal.json"), refusal.to_string()).unwrap();
        let (started, mut jobs) = mpsc::unbounded_channel();
        let agent: Respond = Arc::new(move |task, _| {
            started.send(task).unwrap();
            Box::pin(async { Ok(AgentAnswer { text: "Action done".into(), hang_up: false }) })
        });
        let (brain, mut events) = mixed_call(home, agent).await;
        let failure = loop {
            match next_event(&mut events).await {
                Some(BrainEvent::Transcript { .. }) => {}
                Some(BrainEvent::DirectFailed(error)) => break error,
                event => panic!("missing direct failure: {event:?}"),
            }
        };
        assert_eq!(failure.code, error_codes::OUTCOME_UNKNOWN);
        assert_eq!(reason(&failure), Some(CODEX_LOST));
        assert!(failure.message.contains("Check"));
        assert!(!failure.message.contains("private server response"));
        // Wait for the owner to finish retiring any interrupted worker.
        assert!(brain.signed_in().await.unwrap());
        brain.stop().await;
        assert_eq!(jobs.try_recv().ok().as_deref(), expected);
        assert!(jobs.try_recv().is_err());
        assert_eq!(requests(home).iter().filter(|(_, m)| m == method).count(), 1);
        assert!(!requests(home).iter().any(|(_, m)| m == "turn/start" || m == "thread/inject_items"));
        assert!(!home.join("appended.jsonl").exists());
        if expected.is_some() {
            assert_eq!(requests(home).iter().filter(|(_, m)| m == "thread/realtime/stop").count(), 1);
        }
    }
}

#[tokio::test]
async fn a_confirmed_handoff_and_its_transcript_make_one_delegated_request() {
    let dir = tempfile::tempdir().unwrap();
    let home = dir.path();
    let words = "<realtime_delegation><input>Act</input></realtime_delegation>\nAct!";
    std::fs::write(home.join("fake-direct-lines"), words).unwrap();
    let (started, mut jobs) = mpsc::unbounded_channel();
    let agent: Respond = Arc::new(move |task, _| {
        started.send(task).unwrap();
        Box::pin(async { Ok(AgentAnswer { text: "Done.".into(), hang_up: false }) })
    });
    let (brain, _events) = mixed_call(home, agent).await;
    lines(home, "appended.jsonl", 1).await;
    brain.end_call().await;
    brain.stop().await;
    assert_eq!(jobs.try_recv().unwrap(), "Act");
    assert!(jobs.try_recv().is_err());
    assert_eq!(requests(home).iter().filter(|(_, m)| m == "turn/interrupt").count(), 1);
    assert!(!requests(home).iter().any(|(_, m)| m == "turn/start" || m == "thread/inject_items"));
}

#[tokio::test]
async fn grok_delegate_cancelled_during_chatgpt_thread_setup_never_starts_a_turn() {
    for dropped in [false, true] {
        let home = tempfile::tempdir().unwrap();
        let gate = home.path().join("fake-wait-thread-start");
        std::fs::write(&gate, "").unwrap();
        let (tx, _rx) = mpsc::channel(32);
        let brain = CodexBrain::start(&fake(), home.path(), tx, None, None, None, false).await.unwrap();
        let mut pending = Box::pin(brain.turn("do not run"));
        tokio::select! {
            result = pending.as_mut() => panic!("turn did not wait for setup: {result:?}"),
            _ = lines(home.path(), "threads.log", 1) => {}
        }
        if dropped {
            drop(pending);
            std::fs::remove_file(&gate).unwrap();
        } else {
            brain.new_thread().await;
            std::fs::remove_file(&gate).unwrap();
            let err = pending.await.unwrap_err();
            assert_eq!(reason(&err), Some(TURN_CANCELLED));
        }
        assert_eq!(brain.turn("a new task").await.unwrap(), "You said: a new task");
        assert_eq!(lines(home.path(), "turns.log", 1).await, ["a new task"]);
        brain.stop().await;
    }
}
