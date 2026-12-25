//! A call whose saved history the server refuses starts again: without the saved items, then
//! fresh (`worker::retry`, `edge::store::fallback`). Loopback fake only; no real server.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive::SkydiveConfig;
use portos_skydive::config::DisplayChoice;
use portos_skydive::deps::session_deps;
use portos_skydive::worker::{self, Desktop, Session};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::history::inflate_page;
use portos_skydive_session::edge::store::disk::{REFUSED_PREFIX, STATE_FILE, STORE_DIR, saved_state};
use portos_skydive_session::edge::store::fallback::{HISTORY_REFUSED, REFUSED_MARKER};
use portos_skydive_transport::FakeCredentials;
use portos_testkit::TestHome;
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

// The session leak counter is process-wide: one call test at a time.
static CALLS: Mutex<()> = Mutex::new(());

const REVISION: u64 = 120;
const NUMBER: u64 = 3;

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

fn lock() -> MutexGuard<'static, ()> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

fn config(home: &TestHome, server: &FakeSkydive) -> SkydiveConfig {
    SkydiveConfig {
        display: DisplayChoice::Primary,
        endpoint: Some(server.endpoint()),
        data_dir: Some(home.path().join("private").join("fallback")),
        auth_file: Some(home.path().join("unused-auth.json")),
        ..SkydiveConfig::default()
    }
}

fn worker(config: &SkydiveConfig) -> Session {
    let config = config.clone();
    let make: worker::MakeDeps = Box::new(move || {
        let mut deps = session_deps(&config)?;
        deps.credentials = Arc::new(FakeCredentials::dummy());
        Ok(deps)
    });
    Session::new(make, Box::new(Interactive))
}

/// A saved store from earlier calls: two tasks, a file and three items, all recent.
fn seed(dir: &Path) {
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    let task = |id| json!({"id": id, "created": now - 60.0, "activated": now - 50.0, "title": "a task"});
    let item = |i| json!({"id": format!("item_{i}"), "created": now - 30.0, "expires_at": now + 604_800.0, "kind": "note", "text": "kept"});
    let state = json!({"version": 1, "revision": REVISION, "next_task_id": 3,
        "history": {"id": uuid::Uuid::new_v4().to_string().to_uppercase(), "number": NUMBER},
        "last_update_id": "upd:seed", "origin_event_id": null, "tasks": [task(1), task(2)],
        "files": [{"id": "f1", "revision": 1}], "items": [item(1), item(2), item(3)], "deferred_files": []});
    let store = dir.join(STORE_DIR);
    fs::create_dir_all(&store).unwrap();
    fs::write(store.join(STATE_FILE), serde_json::to_vec(&state).unwrap()).unwrap();
}

fn store(dir: &Path) -> Value {
    serde_json::from_slice(&saved_state(dir).unwrap().expect("a saved state")).unwrap()
}

/// Refuses the offered history after its frames, as the live server refuses a fresh install's items.
fn refused() -> Script {
    Script { steps: vec![Step::SessionCreated, Step::RefuseHistory], accept_text: false }
}

/// As the live server refuses: a memory update (acknowledged) before it asks for the history,
/// then the refusal.
fn refused_after_an_update() -> Script {
    let update = json!({"type": "memory.update", "event_id": "event_update_before_refusal",
        "update": {"update_id": "upd_before_refusal", "base_revision": REVISION, "next_task_id": 1, "tasks": [], "delete_task_ids": [],
            "items": [], "files": [], "delete_file_ids": []}});
    Script { steps: vec![Step::SessionCreated, Step::Send(update), Step::RefuseHistory], accept_text: false }
}

/// Ends the call with `protocol_error` before it asked for any history: after `session.created`
/// with `created`, else before it.
fn refused_before_history(created: bool) -> Script {
    let steps = [
        Step::Send(json!({"type": "error", "event_id": "event_refused_handshake_0001",
            "error": {"type": "server_error", "code": "protocol_error", "message": "Invalid session stream."}})),
        Step::Send(json!({"type": "session.closed", "event_id": "event_refused_closed_000001", "reason": "protocol_error"})),
    ];
    Script { steps: created.then_some(Step::SessionCreated).into_iter().chain(steps).collect(), accept_text: false }
}

/// Accepts the offered history (asks for it and checks it) and every typed text.
fn accepts_history() -> Script {
    let request = json!({"type": "memory.history.request", "event_id": "event_history_request_00001",
        "origin_revision": REVISION, "page_index": 0, "stream": "gzip-binary-v1"});
    Script { steps: vec![Step::SessionCreated, Step::Send(request), Step::AwaitHistory { inflate: inflate_page }], accept_text: true }
}

fn offered(server: &FakeSkydive, i: usize) -> (u64, u64, u64) {
    let offer = server.offered_memory(i).unwrap();
    let h = &offer["history"];
    (offer["state_snapshot"]["revision"].as_u64().unwrap(), h["number"].as_u64().unwrap(), h["remaining_items"].as_u64().unwrap())
}

fn reason(e: &portos_jsonrpc::RpcError) -> Option<&str> {
    e.data.as_ref().and_then(|d| d["reason"].as_str())
}

fn notice(call: &Session) -> Option<String> {
    call.status().attributes().notice
}

fn kept_aside(dir: &Path) -> Vec<String> {
    let names = fs::read_dir(dir.join(STORE_DIR)).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned());
    names.filter(|n| n.starts_with(REFUSED_PREFIX)).collect()
}

fn marked(dir: &Path) -> bool {
    dir.join(STORE_DIR).join(REFUSED_MARKER).exists()
}

/// The call state as soon as the running call's session is open.
fn state_once_open(call: &Session) -> &'static str {
    wait("the call to open", || call.status().session.is_some_and(|s| s.phase == Phase::Open));
    call.status().call_state
}

/// Waits until no thread of a dropped call is left. The store's writer may outlast the call's own
/// wait for it when the disk is slow, and is counted until it ends.
fn all_threads_end() {
    wait("every call thread to end", || worker::unjoined_threads() == 0);
}

/// Ends the call and checks nothing leaked.
fn hang_up(call: Session) {
    assert!(call.end().is_some());
    drop(call);
    all_threads_end();
}

#[test]
fn a_refused_continuation_starts_again_without_its_items_and_keeps_the_tasks() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused(), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("hello".into()).unwrap();
    assert_eq!(call.status().call_state, "open");
    wait("the call's offers", || server.offers() >= 2);
    assert_eq!(server.offers(), 2, "one refused offer, one retry");
    assert_eq!(offered(&server, 0), (REVISION, NUMBER + 1, 3), "the first offer had the saved items");
    assert_eq!(offered(&server, 1), (REVISION, NUMBER + 2, 0), "the retry offers the same snapshot without them");
    assert_eq!(notice(&call).as_deref(), Some(HISTORY_REFUSED));
    wait("the text in the retry", || server.received().iter().any(|e| e["type"] == "input.text.append"));
    hang_up(call);
    let saved = store(&dir);
    assert_eq!((saved["tasks"].as_array().unwrap().len(), saved["files"].as_array().unwrap().len()), (2, 1));
    assert_eq!(saved["items"], json!([]));
    let rejected = fs::read_dir(dir.join(STORE_DIR).join("rejected")).unwrap().next().unwrap().unwrap().path();
    let backup: Value = serde_json::from_slice(&fs::read(rejected).unwrap()).unwrap();
    assert_eq!(backup["items"].as_array().unwrap().len(), 3);
    assert_eq!(saved["history"]["number"], NUMBER + 2);
    assert_eq!(kept_aside(&dir), Vec::<String>::new());
}

#[test]
fn a_refusal_after_a_memory_update_still_starts_again_without_the_items() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused_after_an_update(), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("hello".into()).unwrap();
    assert_eq!(call.status().call_state, "open");
    wait("the call's offers", || server.offers() >= 2);
    assert_eq!(server.offers(), 2, "one refused offer, one retry");
    assert_eq!(offered(&server, 1).2, 0, "the retry offers no items");
    assert_eq!(notice(&call).as_deref(), Some(HISTORY_REFUSED));
    assert!(marked(&dir), "the refusal is recorded");
    hang_up(call);
    assert_eq!(store(&dir)["items"], json!([]));
}

#[test]
fn a_later_call_offers_the_tasks_without_the_refused_items() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused(), Script::input_text(), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("first".into()).unwrap();
    assert!(call.end().is_some());
    call.say("second".into()).unwrap();
    wait("the call's offers", || server.offers() >= 3);
    assert_eq!(server.offers(), 3);
    assert_eq!(offered(&server, 2), (REVISION, NUMBER + 3, 0), "no refused item is offered again");
    assert_eq!(notice(&call), None, "the later call needed no fallback");
    hang_up(call);
    assert_eq!(store(&dir)["tasks"].as_array().unwrap().len(), 2);
}

#[test]
fn refused_twice_starts_fresh_and_keeps_the_old_file_aside() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused(), refused(), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("hello".into()).unwrap();
    wait("the call's offers", || server.offers() >= 3);
    assert_eq!(server.offers(), 3);
    assert_eq!(offered(&server, 1), (REVISION, NUMBER + 2, 0));
    let (revision, number, items) = offered(&server, 2);
    assert_eq!((revision, items), (0, 0), "the second retry is a first install's");
    assert_eq!(number, 1);
    assert_eq!(notice(&call).as_deref(), Some(HISTORY_REFUSED));
    assert_eq!(kept_aside(&dir), [format!("{REFUSED_PREFIX}1")]);
    assert!(marked(&dir), "the fresh start keeps the marker");
    let kept: Value = serde_json::from_slice(&fs::read(dir.join(STORE_DIR).join(format!("{REFUSED_PREFIX}1"))).unwrap()).unwrap();
    assert_eq!((kept["revision"].as_u64(), kept["tasks"].as_array().map(Vec::len)), (Some(REVISION), Some(2)));
    hang_up(call);
    assert_eq!(store(&dir)["tasks"], json!([]));
}

#[test]
fn a_third_refusal_fails_the_call_as_any_server_close() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused(), refused(), refused_before_history(false), Script::input_text()]);
    let config = config(&home, &server);
    seed(config.data_dir.as_deref().unwrap());
    let call = worker(&config);
    let e = call.say("hello".into()).unwrap_err();
    assert_eq!(reason(&e), Some("SKYDIVE_CALL_ENDED"));
    wait("the call's offers", || server.offers() >= 3);
    assert_eq!(server.offers(), 3, "at most two retries");
    wait("the refused call to end", || call.status().call_state == "idle");
    assert_eq!(call.status().attributes().reason.as_deref(), Some("server"));
    drop(call);
    all_threads_end();
}

#[test]
fn an_accepted_continuation_with_items_is_unchanged() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([accepts_history()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("hello".into()).unwrap();
    wait("the history check", || server.script_finished() || server.script_error().is_some());
    assert_eq!(server.script_error(), None);
    assert_eq!(call.status().call_state, "open");
    assert_eq!((server.offers(), offered(&server, 0)), (1, (REVISION, NUMBER + 1, 3)));
    assert_eq!(notice(&call), None);
    hang_up(call);
    assert_eq!(store(&dir)["items"].as_array().unwrap().len(), 3);
    assert_eq!(kept_aside(&dir), Vec::<String>::new());
    assert!(!marked(&dir));
}

#[test]
fn a_refusal_before_the_history_frames_does_not_fall_back() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused_before_history(true), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    let e = call.say("hello".into()).unwrap_err();
    assert_eq!(reason(&e), Some("SKYDIVE_CALL_ENDED"));
    assert_eq!(server.offers(), 1, "no retry");
    drop(call);
    all_threads_end();
    assert_eq!(store(&dir)["items"].as_array().unwrap().len(), 3, "the saved items stay");
}

#[test]
fn after_a_fallback_later_calls_offer_new_items() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([refused(), Script::input_text(), Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.say("first".into()).unwrap();
    assert!(marked(&dir), "the refusal is remembered");
    // The store keeps saving the items the server sends.
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs_f64();
    server.push(json!({"type": "memory.update", "event_id": "evt:new", "update": {"update_id": "upd:new",
        "base_revision": REVISION, "next_task_id": 3, "tasks": [], "files": [], "deferred_files": [], "deferred_tasks": {"ids": []},
        "items": [{"id": "item_new", "created": now, "expires_at": now + 604_800.0, "kind": "note"}],
        "delete_task_ids": [], "delete_file_ids": []}}));
    wait("the memory acknowledgement", || server.received().iter().any(|e| e["type"] == "memory.updated" && e["revision"] == REVISION + 1));
    assert!(call.end().is_some());
    assert_eq!(store(&dir)["items"].as_array().unwrap().len(), 1);
    call.start().unwrap();
    wait("the next offer", || server.offers() == 3);
    assert_eq!(offered(&server, 2), (REVISION + 1, NUMBER + 3, 1), "new items survive a previous refusal");
    assert_eq!(notice(&call), None);
    hang_up(call);
    wait("the call's offers", || server.offers() >= 3);
    assert_eq!(server.offers(), 3, "no retry");
    assert_eq!(store(&dir)["items"].as_array().unwrap().len(), 1);
}

#[test]
fn a_store_without_the_marker_offers_its_items_and_holds_the_call() {
    let _calls = lock();
    let home = TestHome::new();
    let server = FakeSkydive::start_sessions([Script::input_text()]);
    let config = config(&home, &server);
    let dir = config.data_dir.clone().unwrap();
    seed(&dir);
    let call = worker(&config);
    call.start().unwrap();
    assert_eq!(state_once_open(&call), "connecting", "held while the server may refuse the items");
    assert_eq!(offered(&server, 0), (REVISION, NUMBER + 1, 3));
    wait("the hold to end", || call.status().call_state == "open");
    hang_up(call);
    assert!(!marked(&dir));
}
