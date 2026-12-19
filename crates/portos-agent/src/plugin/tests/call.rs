//! The wifedive call on the worker, through a fake `portos`
//! (`portos-fake-portos`): Talk and the wake word send `start-call`, End
//! call `end-call`, and the route's attribute events become the page's call
//! states over SSE. The fake works in the droid's Port OS home.

use super::*;

pub(super) async fn signed_in_droid() -> (tempfile::TempDir, Droid) {
    droid_on("wifedive", &[("auth.json", "{}")], Deadlines::default()).await
}

/// The droid's Port OS home, where the fake `portos` logs and reads.
fn home(dir: &tempfile::TempDir) -> PathBuf {
    dir.path().join("home")
}

/// The `devices control` messages the fake `portos` was run with, in order,
/// with their body (read on its standard input).
pub(super) fn sent(dir: &tempfile::TempDir) -> Vec<(String, Value)> {
    let log = std::fs::read_to_string(home(dir).join("fake-portos.log")).unwrap_or_default();
    log.lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter_map(|run| {
            let args: Vec<&str> = run["args"].as_array()?.iter().filter_map(Value::as_str).collect();
            let at = args.iter().position(|a| *a == "control")?;
            Some(((*args.get(at + 3)?).to_owned(), run["body"].clone()))
        })
        .collect()
}

/// Every command line the fake `portos` was run with.
pub(super) fn command_lines(dir: &tempfile::TempDir) -> String {
    std::fs::read_to_string(home(dir).join("fake-portos.log"))
        .unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .map(|run| run["args"].to_string())
        .collect()
}

/// The messages named `message` sent so far.
fn sent_named(dir: &tempfile::TempDir, message: &str) -> Vec<Value> {
    sent(dir).into_iter().filter(|(m, _)| m == message).map(|(_, body)| body).collect()
}

/// Appends an attribute event of the wifedive route to what the fake
/// `portos events` prints, in one write.
pub(super) fn attributes(dir: &tempfile::TempDir, attributes: Value) {
    event(
        dir,
        &json!({"seq": 1, "type": "attributes", "instance": "wifedive", "route": "local:fake:wifedive:wifedive", "attributes": attributes}),
    );
}

/// Appends `event` to what the fake `portos events` prints, in one write.
fn event(dir: &tempfile::TempDir, event: &Value) {
    use std::io::Write as _;
    let mut file = std::fs::OpenOptions::new().create(true).append(true).open(home(dir).join("fake-portos-events.jsonl")).unwrap();
    file.write_all(format!("{event}\n").as_bytes()).unwrap();
}

/// The fake `portos events` that runs: its process ID, once it has started.
pub(super) async fn watcher(dir: &tempfile::TempDir) -> u32 {
    let pids = home(dir).join("fake-portos-events.pid");
    eventually("the attribute watch", || std::fs::read_to_string(&pids).ok()?.lines().last()?.parse().ok()).await
}

/// Talk is exactly one `start-call`, with the droid's own windows (none
/// here: the droid has no window); its answer is the call's first state.
#[tokio::test]
async fn talk_sends_one_start_call_with_the_droids_windows() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    assert_eq!(events.first["voice"], json!(false), "the page makes no call: {}", events.first);
    assert!(events.first.get("call").is_none(), "no call yet: {}", events.first);
    std::fs::write(home(&dir).join("fake-portos-start-call.json"), r#"{"callState": "connecting"}"#).unwrap();

    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let frame = events.next_where(|v| v["call"] == "connecting").await;
    assert_eq!((&frame["session"], &frame["state"]), (&json!("wifedive-1"), &json!("listening")), "awake: {frame}");
    assert_eq!(sent_named(&dir, "start-call"), [json!({"own_windows": [], "own_processes": [], "trigger": "click"})]);
    // The page's own call, should it ask, is refused.
    let reply = page_post(&droid, "/v1/call", b"v=0 offer").await;
    assert!(!reply.starts_with("HTTP/1.1 200"), "{reply}");
    assert_eq!(sent_named(&dir, "start-call").len(), 1, "exactly one");
    // The droid's own attributes show the call while it is up.
    let s = droid.status();
    assert_eq!((s.state.as_str(), s.session.as_deref()), ("listening", Some("wifedive-1")));
}

#[tokio::test]
async fn shortcut_talk_carries_the_confirmed_press_to_start_call() {
    let (dir, droid) = droid_on("wifedive", &[], Deadlines::default()).await;
    std::fs::write(home(&dir).join("fake-portos-start-call.json"), r#"{"callState":"connecting"}"#).unwrap();
    let press = b"[42,17]";
    let reply = page_post(&droid, "/v1/wake", press).await;
    assert!(reply.starts_with("HTTP/1.1 204"), "the authenticated Talk request should be accepted");
    assert_eq!(sent_named(&dir, "start-call"), [json!({"own_windows":[],"own_processes":[],"trigger":"click","shortcut_press":[42,17]})]);
}

/// Each attribute event of the wifedive route becomes the page's state for
/// the call, in one session; `idle` ends it, and the droid sleeps again.
#[tokio::test]
async fn attribute_events_become_the_pages_call_states() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    let steps = [
        (json!({"callState": "connecting", "busy": false, "paused": false}), "connecting", "listening"),
        (json!({"callState": "open"}), "listening", "listening"),
        (json!({"thinking": true}), "thinking", "thinking"),
        (json!({"thinking": false, "busy": true}), "working", "thinking"),
        (json!({"paused": true}), "paused", "listening"),
        (json!({"paused": false, "busy": false}), "listening", "listening"),
        (json!({"callState": "closing"}), "ended", "listening"),
    ];
    for (attrs, call, state) in steps {
        attributes(&dir, attrs);
        let frame = events.next_where(|v| v["call"] == call).await;
        assert_eq!((&frame["state"], &frame["session"]), (&json!(state), &json!("wifedive-1")), "{call}: {frame}");
    }
    attributes(&dir, json!({"callState": "idle", "reason": "user_stop"}));
    let frame = events.next_where(|v| v.get("call").is_none()).await;
    assert_eq!((&frame["state"], &frame["session"]), (&json!("idle"), &Value::Null), "asleep: {frame}");
    // The next call is another session.
    attributes(&dir, json!({"callState": "connecting"}));
    let frame = events.next_where(|v| v["call"] == "connecting").await;
    assert_eq!(frame["session"], json!("wifedive-2"), "{frame}");
}

/// The route's `micLevel` is the level of the page's input line while the call is open, and 0 once it is not.
#[tokio::test]
async fn the_routes_mic_level_moves_the_input_lines_meter() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open", "micLevel": 0.0}));
    events.next_where(|v| v["call"] == "listening").await;
    attributes(&dir, json!({"micLevel": 0.6}));
    let frame = events.next_where(|v| v["line"]["level"] == json!(0.6)).await;
    assert_eq!(frame["call"], "listening", "{frame}");
    attributes(&dir, json!({"micLevel": 0.0}));
    events.next_where(|v| v["line"]["level"] == json!(0.0) && v["call"] == "listening").await;
    attributes(&dir, json!({"micLevel": 0.4}));
    events.next_where(|v| v["line"]["level"] == json!(0.4)).await;
    attributes(&dir, json!({"callState": "idle"}));
    events.next_where(|v| v.get("call").is_none() && v["line"]["level"] == json!(0.0)).await;
}

/// The C11 notice reaches the page on the same active call.
#[tokio::test]
async fn a_saved_tasks_notice_reaches_the_active_call_frame() {
    let (dir, droid) = droid_on("wifedive", &[], Deadlines::default()).await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open"}));
    let active = events.next_where(|v| v["call"] == "listening").await;

    attributes(&dir, json!({"notice": "SKYDIVE_STORE_UNREADABLE", "busy": true}));
    let frame = events.next_where(|v| v["call"] == "working").await;
    assert_eq!(frame["call_notice"], "SKYDIVE_STORE_UNREADABLE");
    assert_eq!(frame["session"], active["session"]);
    assert_eq!(frame["state"], "thinking");
    assert!(frame["reason"].is_null());
}

#[tokio::test]
async fn elevated_refusal_bumps_reach_the_avatar_as_head_shakes() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open", "refused": {"count": 0, "reason": "ELEVATED_TARGET"}}));
    events.next_where(|v| v["call"] == "listening").await;

    for (count, repeat) in [(1, 1), (3, 2)] {
        attributes(&dir, json!({"refused": {"count": count, "reason": "ELEVATED_TARGET"}}));
        let gesture = events.next_where(|v| v["name"] == "shake_head").await;
        assert_eq!(gesture["repeat"], repeat);
    }
    assert_eq!(droid.status().state, "listening");
    attributes(&dir, json!({"callState": "idle", "reason": "user_stop", "refused": {"count": 4, "reason": "ELEVATED_TARGET"}}));
    let last = events.next_where(|v| v["name"] == "shake_head").await;
    assert_eq!(last["repeat"], 1);
}

/// End call, during a call, is one `end-call`.
#[tokio::test]
async fn end_call_sends_end_call() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open"}));
    events.next_where(|v| v["call"] == "listening").await;
    let reply = page_post(&droid, "/v1/ended", b"hang-up").await;
    assert!(reply.starts_with("HTTP/1.1 2"), "{reply}");
    eventually("one end-call", || (sent_named(&dir, "end-call").len() == 1).then_some(())).await;
    assert_eq!(sent_named(&dir, "start-call").len(), 0);
}

/// What `portos` refused shows: Talk's 409 says it (the page's card), the
/// wake word's error card has its code, and the droid stays asleep.
#[tokio::test]
async fn a_refused_call_says_why() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    std::fs::write(home(&dir).join("fake-portos-fail"), "7 a call is already running").unwrap();
    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 409"), "{reply}");
    assert!(reply.ends_with("[WIFEDIVE_REFUSED] wifedive refused: a call is already running"), "its card by its reason: {reply}");

    droid.hooks.heard.send(()).await.unwrap();
    let frame = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(frame["reason"], json!(crate::wifedive::REFUSED), "{frame}");
    assert_eq!(frame["caption"], json!("wifedive refused: a call is already running"), "{frame}");
    let reply = page_post(&droid, "/v1/dismissed", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    let frame = events.next_where(|v| v["state"] == "idle").await;
    assert_eq!((&frame["reason"], &frame["session"]), (&Value::Null, &Value::Null), "{frame}");
}

/// A call the person did not end says why on the error card (Wifedive CX C1), then the droid
/// sleeps; a call they ended does not.
#[tokio::test]
async fn a_call_that_dropped_says_why() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open"}));
    events.next_where(|v| v["call"] == "listening").await;
    attributes(&dir, json!({"callState": "idle", "reason": "connection_lost"}));
    let frame = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(frame["reason"], json!(crate::wifedive::cards::CONNECTION_LOST), "{frame}");
    assert_eq!(frame["caption"], json!("the call dropped: the connection was lost; your keyboard and mouse were released"), "{frame}");
    let reply = page_post(&droid, "/v1/dismissed", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    events.next_where(|v| v["state"] == "idle" && v["reason"].is_null()).await;
}

/// A call the server refused for a reason the person can act on has that card (CX A5), chosen by
/// the typed reason `portos` gives: a 403 is "This account can't use Skydive", not a generic failure.
#[tokio::test]
async fn a_call_this_account_cannot_make_says_so() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    std::fs::write(home(&dir).join("fake-portos-fail"), "8 [SKYDIVE_NO_ACCESS/403] no Skydive for you: HTTP 403").unwrap();
    droid.hooks.heard.send(()).await.unwrap();
    let frame = events.next_where(|v| v["state"] == "error").await;
    assert_eq!(frame["reason"], json!(crate::wifedive::cards::NO_ACCESS), "{frame}");
    assert_eq!(frame["caption"], json!("no Skydive for you: HTTP 403"), "{frame}");
}

/// The attribute watch is the worker's child: dropping the droid ends it.
#[tokio::test]
async fn the_attribute_watch_ends_with_the_droid() {
    let (dir, droid) = signed_in_droid().await;
    let pid = watcher(&dir).await;
    assert!(crate::codex::tests::alive(pid).await, "watching");
    drop(droid);
    crate::codex::tests::gone(pid, "the attribute watch").await;
}

/// A signed-in Wifedive droid is ready at once. Talk, the wake word and the
/// input line all take the Wifedive route.
#[tokio::test]
async fn the_signed_in_wifedive_droid_calls_independently_of_codex_usage() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    assert_eq!((&events.first["state"], &events.first["starting"]), (&json!("idle"), &json!(false)), "{}", events.first);
    assert!(events.first.get("login").is_none_or(Value::is_null), "no sign-in card: {}", events.first);

    let reply = page_post(&droid, "/v1/wake", b"").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    droid.hooks.heard.send(()).await.unwrap();
    eventually("two start-calls", || (sent_named(&dir, "start-call").len() == 2).then_some(())).await;
    let reply = page_post(&droid, "/v1/say", b"play C E G").await;
    assert!(reply.starts_with("HTTP/1.1 204"), "{reply}");
    events.next_where(|v| v["state"] == "idle").await;

    let codex = dir.path().join("codex");
    let methods = eventually("the background plan read", || {
        let log = crate::codex::tests::requests(&codex);
        log.iter().any(|(_, m)| m == "account/rateLimits/read").then_some(log)
    })
    .await;
    assert!(methods.iter().all(|(_, m)| matches!(m.as_str(), "initialize" | "account/rateLimits/read")));
    assert_eq!(droid.status().problem, None);
}

/// Someone signed in to Codex in their own Codex home is never asked to sign in again: a
/// Wifedive droid with an empty private home is ready at once, shows no sign-in card, and
/// reads the plan from their own home.
#[tokio::test]
async fn a_wifedive_droid_uses_the_persons_own_codex_sign_in() {
    let dir = tempfile::tempdir().unwrap();
    let (codex_home, own) = (dir.path().join("codex"), dir.path().join("own-codex"));
    std::fs::create_dir_all(&codex_home).unwrap();
    std::fs::create_dir_all(&own).unwrap();
    std::fs::write(own.join("auth.json"), "{}").unwrap();
    std::fs::create_dir_all(dir.path().join("home")).unwrap();
    let paths = Paths {
        codex_home: codex_home.clone(),
        own_codex_home: Some(own.clone()),
        codex: workspace_bin("portos-fake-codex"),
        portos: workspace_bin("portos-fake-portos"),
        portos_home: dir.path().join("home"),
        avatar_window: dir.path().join("no-window"),
        avatar_data: dir.path().join("webview"),
        character: Ok(None),
    };
    let settings = Settings::from_config(&json!({"avatar": "none", "wake_engine": "off", "voice": "wifedive"})).unwrap();
    let droid = Droid::start_with(settings, paths, None, Deadlines::default()).await.unwrap();
    until(&droid, "idle", |s| s.state == "idle").await;
    let events = Events::open(droid.url().unwrap()).await;
    assert_eq!((&events.first["state"], &events.first["starting"]), (&json!("idle"), &json!(false)), "{}", events.first);
    assert!(events.first.get("login").is_none_or(Value::is_null), "no sign-in card: {}", events.first);

    let methods = eventually("the plan read from their own home", || {
        let log = crate::codex::tests::requests(&own);
        log.iter().any(|(_, m)| m == "account/rateLimits/read").then_some(log)
    })
    .await;
    assert!(methods.iter().all(|(_, m)| m != "account/login/start"), "{methods:?}");
    assert!(crate::codex::tests::requests(&codex_home).is_empty(), "the private home is not used for sign-in");
    assert_eq!(droid.status().problem, None);
}

#[tokio::test]
async fn wifedive_reaps_the_account_reader_after_the_device_code_flow() {
    let (dir, droid) = droid_on("wifedive", &[], Deadlines::default()).await;
    let requests = crate::codex::tests::requests(&dir.path().join("codex"));
    let pid = requests.iter().find_map(|(pid, method)| (method == "account/login/start").then_some(*pid)).unwrap();
    let mut changes = droid.usage.watch();
    tokio::time::timeout(Duration::from_secs(10), changes.wait_for(Value::is_object)).await.unwrap().unwrap();
    assert_eq!(changes.borrow()["primary"]["usedPercent"], 23);
    crate::codex::tests::gone(pid, "the device login reader").await;
    let status = droid.status();
    assert_eq!(status.state, "idle");
    assert!(status.login.is_none());
    assert_eq!(status.problem, None);
    let log = crate::codex::tests::requests(&dir.path().join("codex"));
    assert!(log.iter().any(|(p, m)| *p == pid && m == "account/rateLimits/read"));
    assert_eq!(log.iter().filter(|(_, m)| m == "initialize").count(), 1);
}

/// The droid's `session-id` during a call is the call's: another agent's
/// `end-session` with it ends the call (`end-call`); another ID is refused.
#[tokio::test]
async fn end_session_with_the_calls_id_ends_the_call() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open"}));
    events.next_where(|v| v["call"] == "listening").await;
    assert_eq!(droid.status().session.as_deref(), Some("wifedive-1"));

    let e = droid.handle().end_session("wifedive-9").await.unwrap_err();
    assert_eq!(e.code, error_codes::NOT_FOUND);
    droid.handle().end_session("wifedive-1").await.unwrap();
    eventually("one end-call", || (sent_named(&dir, "end-call").len() == 1).then_some(())).await;
}

/// The wifedive instance stops mid-call: no attribute says so, but its
/// instance event has the droid read the status, which no route answers,
/// so the call is over and the droid sleeps.
#[tokio::test]
async fn a_wifedive_instance_that_stops_mid_call_puts_the_droid_to_sleep() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    attributes(&dir, json!({"callState": "open", "busy": true}));
    events.next_where(|v| v["call"] == "working").await;

    std::fs::write(home(&dir).join("fake-portos-fail"), "7 no wifedive instance is running").unwrap();
    event(&dir, &json!({"seq": 2, "type": "instance", "instance": "wifedive", "status": "stopped"}));
    let frame = events.next_where(|v| v.get("call").is_none()).await;
    assert_eq!((&frame["state"], &frame["session"]), (&json!("idle"), &Value::Null), "asleep: {frame}");
    assert_eq!(frame["reason"], Value::Null, "no error card: {frame}");
}

/// Events the watch missed (a `gap` line) have the droid read the status.
#[tokio::test]
async fn a_gap_in_the_events_rereads_the_status() {
    let (dir, droid) = signed_in_droid().await;
    let mut events = Events::open(droid.url().unwrap()).await;
    watcher(&dir).await;
    eventually("the first status read", || (!sent_named(&dir, "get-status").is_empty()).then_some(())).await;
    std::fs::write(home(&dir).join("fake-portos-get-status.json"), r#"{"callState": "open", "paused": true}"#).unwrap();
    event(&dir, &json!({"type": "gap", "missed": 4}));
    let frame = events.next_where(|v| v["call"] == "paused").await;
    assert_eq!(frame["session"], json!("wifedive-1"), "{frame}");
}
