use super::*;

async fn direct_droid() -> (tempfile::TempDir, Droid) {
    let settings = Settings::from_config(&json!({
        "avatar": "none", "wake_engine": "off", "voice": "live", "direct_speech": true
    }))
    .unwrap();
    let files = [("fake-direct-lines", "first"), ("fake-lose-reply", "disconnect turn/start")];
    configured_droid(settings, &files, Deadlines::default()).await
}

/// The fake executes `turn/start`, then closes stdout without replying. The
/// owner delivers `DirectFailed` followed by `Exited`. Neither that exit nor
/// the replacement worker's setup may erase the warning.
#[tokio::test]
async fn a_lost_direct_reply_stays_visible_through_worker_recovery() {
    let (dir, droid) = direct_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    click_and_call(&droid).await;
    let failed = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(failed["reason"], "CODEX_LOST");
    let warning = failed["caption"].as_str().unwrap();
    assert!(warning.contains("Check whether the agent acted before asking again"));
    let still_warns = |v: &Value| {
        assert_eq!(v["state"], "error");
        assert_eq!(v["reason"], "CODEX_LOST");
        assert_eq!(v["caption"], warning);
        assert!(v["session"].is_null());
    };
    events
        .next_where(|v| {
            still_warns(v);
            v["starting"] == true
        })
        .await;
    events
        .next_where(|v| {
            still_warns(v);
            v["starting"] == false && v["voice"] == true
        })
        .await;
    let status = droid.status();
    assert_eq!(status.state, "error");
    assert!(status.caption.as_deref() == Some(warning) && status.problem.is_none());
    let requests = crate::codex::tests::requests(&dir.path().join("codex"));
    assert_eq!(requests.iter().filter(|(_, method)| method == "turn/start").count(), 1);
    let workers: Vec<_> = requests.iter().filter(|(_, method)| method == "account/read").map(|(pid, _)| *pid).collect();
    assert_eq!(workers.len(), 2);
    assert_ne!(workers[0], workers[1]);
    assert!(page_post(&droid, "/v1/dismissed", b"").await.starts_with("HTTP/1.1 204"));
    let idle = events.next_where(|v| v["state"] == "idle").await;
    assert!(idle["reason"].is_null() && idle["caption"].is_null());
    drop(droid);
    for worker in workers {
        crate::codex::tests::gone(worker, "fake Codex").await;
    }
}

#[tokio::test]
async fn a_new_session_retires_the_previous_direct_warning() {
    let (dir, droid) = direct_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    click_and_call(&droid).await;
    events.next_where(|v| v["starting"] == true && v["reason"] == "CODEX_LOST").await;
    events.next_where(|v| v["starting"] == false && v["voice"] == true).await;
    let (session, _) = droid.handle().start_session(None, Origin::User).await.unwrap();
    let listening = events.next_where(|v| v["state"] == "listening").await;
    assert!(listening["reason"].is_null() && listening["caption"].is_null());
    droid.handle().end_session(&session).await.unwrap();
    let idle = events.next_where(|v| v["state"] == "idle").await;
    assert!(idle["reason"].is_null() && idle["caption"].is_null());
    drop(droid);
    for (pid, method) in crate::codex::tests::requests(&dir.path().join("codex")) {
        if method == "initialize" {
            crate::codex::tests::gone(pid, "fake Codex").await;
        }
    }
}

/// A Codex that stops answering once it has started, when a fresh one does
/// not start in time either (on the user's machine under heavy load: the
/// call's `thread/start` went unanswered, the restart did not initialize
/// within 20 s, and the droid stayed degraded until it was restarted by
/// hand): the droid starts Codex again by itself and is ready once it is.
#[tokio::test]
async fn a_codex_that_stops_after_it_started_is_started_again() {
    // Only the scripted restart should time out. Allow the other two child processes to start on Windows under load.
    let deadlines =
        Deadlines { initialize: Duration::from_secs(3), thread_start: Duration::from_millis(500), ..starting(Duration::from_secs(8)) };
    let (dir, droid) = starting_droid(&[], deadlines).await;
    let home = dir.path().join("codex");
    until(&droid, "the droid to be ready", |s| s.state == "idle").await;
    let requests = crate::codex::tests::requests;
    let before = requests(&home);
    let initial = before.iter().rev().find(|(_, m)| m == "account/read").unwrap().0;
    std::fs::write(home.join("fake-hang-thread-start"), "1").unwrap();
    std::fs::write(home.join("fake-hang-initialize"), "1").unwrap();

    let _ = droid.handle().start_session(Some("hello".into()), Origin::User).await;
    let hung = crate::codex::tests::hung(&home, 2).await;
    let replacement = eventually("a different Codex to answer account/read", || {
        requests(&home).iter().find(|(pid, m)| *pid != initial && m == "account/read").map(|(pid, _)| *pid)
    })
    .await;
    let s = until_within(&droid, Duration::from_secs(30), "Codex started again", |s| s.state == "idle").await;
    assert_eq!(s.problem, None, "healthy again");

    // A timed-out probe during initial setup is outside this restart.
    let after = requests(&home);
    let initialized: Vec<_> = after[before.len()..].iter().filter(|(_, m)| m == "initialize").map(|(pid, _)| *pid).collect();
    assert_eq!(hung[0].0, initial, "the ready process hung in thread/start");
    assert_eq!(initialized, [hung[1].0, replacement], "one failed restart, then a working process");
    for (pid, child) in hung {
        crate::codex::tests::gone(pid, "a Codex given up on").await;
        crate::codex::tests::gone(child, "its child").await;
    }
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(reply.starts_with("HTTP/1.1 200") && reply.ends_with("v=0 fake-answer"), "{reply}");
}
