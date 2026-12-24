//! Successive calls over one loopback fake and one instance store. No real desktop or credentials.

#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive::config::DisplayChoice;
use portos_skydive::deps::session_deps;
use portos_skydive::{SkydiveConfig, worker};
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::{
    EVENT_MAX, decode_base64, encode_base64,
    history::{FRAME_CHUNK_MAX, inflate_page},
};
use portos_skydive_session::edge::store::disk::{STATE_FILE, STORE_DIR};
use portos_skydive_session::edge::store::{STORE_BYTES, StoreError, format::StoreState, history::for_call};
use portos_skydive_session::session::{Session, SessionHandle};
use portos_skydive_transport::Profile;
use portos_skydive_transport::profile::MAX_SESSION_BODY;
use portos_skydive_transport::{FakeCredentials, profile::first_run_state_snapshot};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::{Value, json};

// The session leak counter is process-wide. Check it with only one session test active.
static CALLS: Mutex<()> = Mutex::new(());

fn lock_calls(lock: &Mutex<()>) -> MutexGuard<'_, ()> {
    lock.lock().unwrap_or_else(PoisonError::into_inner)
}

#[test]
fn an_earlier_failure_does_not_block_the_next_session_test() {
    let lock = Mutex::new(());
    let failed = std::panic::catch_unwind(|| {
        let _guard = lock_calls(&lock);
        std::panic::resume_unwind(Box::new("simulated failure in a session test"));
    });
    assert!(failed.is_err() && lock.is_poisoned());
    let _guard = lock_calls(&lock);
    assert!(matches!(lock.try_lock(), Err(std::sync::TryLockError::WouldBlock)));
}

fn wait(what: &str, ready: impl Fn() -> bool) {
    let end = Instant::now() + Duration::from_secs(15);
    while !ready() {
        assert!(Instant::now() < end, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

fn start(config: &SkydiveConfig) -> SessionHandle {
    let mut deps = session_deps(config).unwrap();
    deps.credentials = Arc::new(FakeCredentials::dummy());
    let call = Session::start(deps).unwrap();
    wait("the call to open", || call.status().phase == Phase::Open || call.is_finished());
    assert_eq!(call.status().phase, Phase::Open, "the fake echoed the offered revision and history number");
    call
}

fn config(home: &TestHome, server: &FakeSkydive) -> SkydiveConfig {
    SkydiveConfig {
        display: DisplayChoice::Primary,
        endpoint: Some(server.endpoint()),
        data_dir: Some(home.path().join("private").join("continuation")),
        auth_file: Some(home.path().join("unused-auth.json")),
        ..SkydiveConfig::default()
    }
}

fn read_store(dir: &Path) -> Value {
    let bytes = portos_skydive_session::edge::store::disk::saved_state(dir).unwrap().unwrap();
    let contents = std::str::from_utf8(&bytes).unwrap();
    assert!(FAKE_SECRETS.into_iter().all(|secret| !contents.contains(secret)), "the saved state contains a credential or session ID");
    serde_json::from_slice(&bytes).unwrap()
}

fn write_memory(server: &FakeSkydive) {
    for n in 1..=5 {
        server.push(json!({"type":"memory.update", "event_id":format!("evt:m{n}"), "update":{
            "update_id":format!("upd:{n}"), "base_revision":n-1, "next_task_id":4,
            "tasks":[{"id":3}], "files":[{"id":"f1","revision":1}],
            "items":[{"id":format!("i{n}"),"created":n,"text":"é".repeat(21_000)}],
            "deferred_files":[{"id":"f2"}], "deferred_tasks":{"ids":[]},
            "delete_task_ids":[], "delete_file_ids":[]
        }}));
        wait("the durable memory acknowledgement", || {
            server.received().iter().any(|event| event["type"] == "memory.updated" && event["revision"] == n)
        });
    }
}

fn received_pages(server: &FakeSkydive) -> Vec<Value> {
    server.received().into_iter().filter(|event| event["type"] == "memory.history.page").collect()
}

/// Synthetic version-one store matching the failed continuation. Equal timestamps
/// exercise the secondary order. Opaque bytes force a multi-chunk item page.
fn saved_history(dir: &Path) -> Value {
    let tasks: Vec<_> = (1..=7)
        .map(|id| {
            json!({
                "id":id, "hidden":true, "created":1_797_523_200.125, "activated":1_797_523_201.125,
                "changed":1_797_523_202.125, "deactivated":1_797_523_203.125, "title":""
            })
        })
        .collect();
    // Keep the fixture live regardless of when the suite runs, with fixed-width timestamps.
    let epoch = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let base = f64::from(u32::try_from(epoch).unwrap()) - 300.0 + 0.125;
    let items: Vec<_> = (0..300)
        .map(|i| {
            let created = base + f64::from(i / 2);
            let bytes: Vec<_> = (0..8).flat_map(|_| uuid::Uuid::new_v4().into_bytes()).take(120).collect();
            json!({"id":format!("item_{i:022}"),"created":created,"expires_at":created+604_800.0,
            "kind":"synthetic","revision":1,"task_ids":[],"ciphertext":encode_base64(&bytes)})
        })
        .collect();
    let mut state = json!({"version":1,"revision":330,"next_task_id":8,"history":{"id":uuid::Uuid::new_v4().to_string(),"number":7},
        "last_update_id":uuid::Uuid::new_v4().to_string(),"origin_event_id":null,"tasks":tasks,"items":items,"files":[],"deferred_files":[]});
    // Match the exact file size without copying any user data.
    let padding = 99_066 - state.to_string().len();
    for i in 0..7 {
        state["tasks"][i]["title"] = json!("x".repeat(padding / 7 + usize::from(i < padding % 7)));
    }
    let store = dir.join(STORE_DIR);
    fs::create_dir_all(&store).unwrap();
    let bytes = serde_json::to_vec(&state).unwrap();
    assert_eq!(bytes.len(), 99_066);
    fs::write(store.join(STATE_FILE), bytes).unwrap();
    read_store(dir)
}

#[test]
fn a_saved_300_item_call_passes_the_servers_opening_archive_check() {
    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let update = json!({"type":"memory.update","event_id":"evt:after","update":{
        "update_id":"upd:after","base_revision":330,"next_task_id":8,"tasks":[],"files":[],
        "items":[],"delete_task_ids":[],"delete_file_ids":[]
    }});
    let fake = FakeSkydive::start(Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitHistory { inflate: inflate_page },
            Step::Send(update),
            Step::AwaitClient { type_: "memory.updated".into(), timeout: Duration::from_secs(15) },
        ],
        accept_text: false,
    });
    let config = config(&home, &fake);
    let dir = config.data_dir.as_deref().unwrap();
    let saved = saved_history(dir);
    let call = start(&config);
    let offer = fake.offered_memory(0).unwrap();
    assert_new_history_id(&offer, &saved);
    assert_eq!(offer["history"]["number"], 8);
    assert_eq!(offer["history"]["resume"], false);
    assert_eq!(offer["history"]["remaining_items"], 300);
    let snapshot = &offer["state_snapshot"];
    assert!(snapshot["tasks"] == saved["tasks"] && snapshot.get("deferred_tasks").is_none());
    assert!(snapshot["revision"] == 330 && snapshot["next_task_id"] == 8 && snapshot["last_update_id"] == saved["last_update_id"]);
    validate_archive(&fake, &call, 330);
    check_item_payload(&fake.seen().binaries, &saved["items"]);
    assert!(fake.received().iter().any(|e| {
        e["type"] == "memory.updated" && e["revision"] == 331 && e["update_id"] == "upd:after" && e["outcome"] == "committed"
    }));
    assert_eq!(call.status().phase, Phase::Open);
    assert_eq!(call.stop().close_reason, Some(CloseReason::UserStop));
    let after = read_store(dir);
    assert!(after["items"] == saved["items"] && after["tasks"] == saved["tasks"]);
    assert!(after["revision"] == 331 && after["history"]["number"] == 8);
    assert_eq!(worker::unjoined_threads(), 0);
}

/// Every call gets its own uppercase UUID history id (the reference's `new_history_id`).
fn assert_new_history_id(offer: &Value, saved: &Value) {
    let id = offer["history"]["id"].as_str().unwrap();
    assert!(uuid::Uuid::parse_str(id).is_ok() && id == id.to_uppercase(), "an uppercase UUID: {id}");
    assert!(offer["history"]["id"] != saved["history"]["id"], "each call allocates a new history id");
}

fn check_item_payload(frames: &[Vec<u8>], items: &Value) {
    use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame};

    assert!(frames.len() >= 4, "two fixed pages and a multi-chunk item page");
    let mut stream = Vec::new();
    for frame in &frames[2..] {
        assert_eq!(decode_frame(frame).unwrap().page, 2);
        stream.extend_from_slice(&frame[FRAME_HEADER_LEN..]);
    }
    let raw = inflate_page(&stream, STORE_BYTES).unwrap();
    let records: Vec<Value> = serde_json::from_slice(&raw).unwrap();
    assert!(records.iter().eq(items.as_array().unwrap().iter().rev()), "the whole opening item set must survive framing");
}

#[test]
fn the_second_call_continues_the_saved_snapshot_and_serves_its_history() {
    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let fake = FakeSkydive::start_sessions([Script::input_text(), Script::input_text(), Script::input_text()]);
    let config = config(&home, &fake);
    let dir = config.data_dir.as_deref().unwrap();
    let first = start(&config);
    let request = fake.offered_memory(0).unwrap();
    assert_eq!(request["state_snapshot"], first_run_state_snapshot());
    assert_eq!(request["history"]["number"], 1);
    write_memory(&fake);
    assert_eq!(first.stop().close_reason, Some(CloseReason::UserStop));
    let saved = read_store(dir);
    assert_eq!(saved["revision"], 5);
    assert_eq!(saved["next_task_id"], 4);
    assert_eq!(saved["last_update_id"], "upd:5");
    assert_eq!(saved["deferred_files"], json!([{"id":"f2"}]));

    let second = start(&config);
    let next = fake.offered_memory(1).unwrap();
    assert_next_offer(&next, &saved);
    fake.push(json!({"type":"memory.history.request","event_id":"evt:h","origin_revision":5,"page_index":2}));
    let chunks = check_legacy_page(&fake, &saved["items"], 0);

    fake.push(json!({"type":"memory.history.request","event_id":"evt:h2","origin_revision":5,"page_index":3,"stream":"gzip-binary-v1"}));
    wait("the out-of-range request to close the call", || second.is_finished());
    assert_eq!(second.join().close_reason, Some(CloseReason::ProtocolError));
    assert_eq!(received_pages(&fake).len(), chunks);
    assert_eq!(fake.seen().binaries.len(), 0);
    assert_eq!(read_store(dir)["history"]["number"], 2, "the accepted call consumed a number with no memory update");
    check_origin_after_commit(&config, &fake, &saved["items"]);
    assert_eq!(worker::unjoined_threads(), 0);
}

fn assert_next_offer(offer: &Value, saved: &Value) {
    let snapshot = &offer["state_snapshot"];
    assert_eq!(
        snapshot,
        &json!({
            "version": saved["version"], "revision": saved["revision"], "next_task_id": saved["next_task_id"],
            "last_update_id": saved["last_update_id"], "tasks": saved["tasks"], "files": saved["files"],
            "deferred_files": saved["deferred_files"]
        })
    );
    assert_eq!(offer["history"]["number"], 2);
    assert_new_history_id(offer, saved);
    assert_eq!(offer["history"]["remaining_items"], 5);
    assert_eq!(offer["history"]["resume"], false);
}

fn check_legacy_page(fake: &FakeSkydive, expected: &Value, previous: usize) -> usize {
    // The fixture saved one item per update in increasing creation order.
    let expected = serde_json::to_string(&expected.as_array().unwrap().iter().rev().collect::<Vec<_>>()).unwrap();
    let count = expected.len().div_ceil(FRAME_CHUNK_MAX);
    assert!(count > 5, "exercise more than the initial send credit");
    wait("all legacy chunks", || received_pages(fake).len() >= previous + count);
    let pages = received_pages(fake);
    let mut raw = Vec::new();
    let mut ids = std::collections::HashSet::new();
    for (index, event) in pages[previous..].iter().enumerate() {
        assert_eq!(event["origin_revision"], 5);
        assert_eq!(event["page_index"], 2);
        assert_eq!(event["chunk_index"], index);
        assert_eq!(event["chunk_count"], count);
        assert!(event.get("page").is_none() && event.to_string().len() <= EVENT_MAX);
        let id = event["event_id"].as_str().unwrap();
        assert!(uuid::Uuid::parse_str(id).is_ok() && ids.insert(id));
        let mut chunk = vec![0; FRAME_CHUNK_MAX];
        let n = decode_base64(event["data"].as_str().unwrap(), &mut chunk).unwrap();
        assert!(n == FRAME_CHUNK_MAX || index + 1 == count);
        raw.extend_from_slice(&chunk[..n]);
    }
    assert!(raw == expected.as_bytes(), "reassembly must reproduce the opening items byte for byte");
    count
}

fn check_origin_after_commit(config: &SkydiveConfig, fake: &FakeSkydive, opening: &Value) {
    let call = start(config);
    let previous = received_pages(fake).len();
    fake.push(json!({"type":"memory.update","event_id":"evt:m2","update":{
        "update_id":"upd:6","base_revision":5,"next_task_id":4,"items":[{"id":"i1","created":2}],
        "tasks":[],"files":[],"delete_task_ids":[],"delete_file_ids":[]
    }}));
    wait("the new revision to be acknowledged", || fake.received().iter().any(|e| e["type"] == "memory.updated" && e["revision"] == 6));
    fake.push(json!({"type":"memory.history.request","event_id":"evt:h3","origin_revision":5,"page_index":2}));
    let count = check_legacy_page(fake, opening, previous);
    fake.push(json!({"type":"memory.history.request","event_id":"evt:h4","origin_revision":3,"page_index":0}));
    wait("an unavailable origin to close the call", || call.is_finished());
    assert_eq!(call.join().close_reason, Some(CloseReason::ProtocolError));
    assert_eq!(received_pages(fake).len(), previous + count);
}

#[test]
fn later_committed_tasks_and_files_reach_binary_and_legacy_pages() {
    use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame};

    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    let config = config(&home, &fake);
    let call = start(&config);
    let tasks = json!([{"id":7}]);
    let files = json!([{"id":"new","owner_task_id":7,"revision":1}]);
    fake.push(json!({"type":"memory.update","event_id":"evt:add","update":{
        "update_id":"upd:add","base_revision":0,"next_task_id":8,"items":[],
        "tasks":tasks,"files":files,"delete_task_ids":[],"delete_file_ids":[]
    }}));
    wait("commit at revision 1", || fake.received().iter().any(|e| e["type"] == "memory.updated" && e["revision"] == 1));
    let saved = read_store(config.data_dir.as_deref().unwrap());
    assert!(saved["tasks"] == tasks && saved["files"] == files);
    fake.push(json!({"type":"memory.history.request","event_id":"evt:binary","origin_revision":1,
        "page_index":0,"stream":"gzip-binary-v1"}));
    wait("both binary pages", || fake.seen().binaries.len() >= 2);
    let frames = fake.seen().binaries;
    for (index, expected) in [tasks, files].iter().enumerate() {
        let header = decode_frame(&frames[index]).unwrap();
        assert_eq!((header.origin, header.page, header.chunk_count), (Revision(1), index as u64, 1));
        let raw = inflate_page(&frames[index][FRAME_HEADER_LEN..], STORE_BYTES).unwrap();
        let legacy = legacy_records(&fake, 1, index);
        assert!(serde_json::from_slice::<Value>(&raw).unwrap() == *expected, "missing binary records on page {index}");
        assert!(legacy == *expected, "missing legacy records on page {index}");
        assert_eq!(legacy_records(&fake, 0, index), json!([]), "the opening revision must stay empty");
    }
    assert_eq!(call.stop().close_reason, Some(CloseReason::UserStop));
    assert_eq!(worker::unjoined_threads(), 0);
}

fn legacy_records(fake: &FakeSkydive, revision: u64, index: usize) -> Value {
    let before = received_pages(fake).len();
    fake.push(json!({"type":"memory.history.request","event_id":format!("evt:{revision}:{index}"),
        "origin_revision":revision,"page_index":index}));
    wait("one legacy page", || received_pages(fake).len() > before);
    let event = &received_pages(fake)[before];
    assert!(event["origin_revision"] == revision && event["page_index"] == index && event["chunk_count"] == 1);
    let mut raw = vec![0; FRAME_CHUNK_MAX];
    let n = decode_base64(event["data"].as_str().unwrap(), &mut raw).unwrap();
    serde_json::from_slice(&raw[..n]).unwrap()
}

fn history_server() -> FakeSkydive {
    FakeSkydive::start(Script { steps: vec![Step::SessionCreated, Step::AwaitHistory { inflate: inflate_page }], accept_text: false })
}

fn validate_archive(fake: &FakeSkydive, call: &SessionHandle, revision: u64) {
    fake.push(json!({"type":"memory.history.request","event_id":"evt:archive","origin_revision":revision,
        "page_index":0,"stream":"gzip-binary-v1"}));
    wait("the opening archive check", || fake.script_finished() || fake.script_error().is_some() || call.is_finished());
    assert_eq!(fake.script_error(), None);
    assert!(fake.script_finished());
}

#[test]
fn a_mixed_opening_snapshot_and_archive_partition_tasks_and_files() {
    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let fake = history_server();
    let config = config(&home, &fake);
    let dir = config.data_dir.as_deref().unwrap();
    let state = json!({
        "version":1,"revision":105,"next_task_id":8,"history":{"id":uuid::Uuid::new_v4().to_string(),"number":1},
        "tasks":[{"id":3},{"id":5},{"id":7}],"deferred_tasks":{"ids":[7,3]},"items":[],
        "files":[{"id":"inline","owner_task_id":5},{"id":"c","owner_task_id":3},
                 {"id":"b","owner_task_id":7},{"id":"a","owner_task_id":7}],
        "deferred_files":[{"task_id":3,"count":1},{"task_id":7,"count":2}]
    });
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    fs::write(dir.join(STORE_DIR).join(STATE_FILE), state.to_string()).unwrap();
    let call = start(&config);
    let snapshot = &fake.offered_memory(0).unwrap()["state_snapshot"];
    assert_eq!(snapshot["tasks"], json!([{"id":5}]));
    assert_eq!(snapshot["files"], json!([{"id":"inline","owner_task_id":5}]));
    assert_eq!(snapshot["deferred_tasks"], state["deferred_tasks"]);
    assert_eq!(snapshot["deferred_files"], state["deferred_files"]);
    validate_archive(&fake, &call, 105);
    assert_eq!(call.stop().close_reason, Some(CloseReason::UserStop));
    let saved = read_store(dir);
    assert!(saved["tasks"] == state["tasks"] && saved["files"] == state["files"]);
    assert_eq!(worker::unjoined_threads(), 0);
}

#[test]
fn a_near_limit_save_reopens_and_an_unofferable_update_leaves_it_intact() {
    let home = TestHome::new();
    let dir = home.path().join("near-limit");
    let profile = Profile::macos_recorded().unwrap();
    let (_, mut opened) = for_call(&dir, &profile, 9).unwrap();
    opened.store.session_opened().unwrap();
    let file = json!({"files":[{"id":"large","text":"x".repeat(MAX_SESSION_BODY - 4096)}]}).to_string();
    opened.store.apply(Revision(101), Arc::from(file.as_bytes())).unwrap();
    opened.store.commit().unwrap();
    let saved = read_store(&dir);
    let mut candidate = StoreState::decode(saved.to_string().as_bytes()).unwrap();
    let extra = MAX_SESSION_BODY - candidate.encode().len() - 128;
    let addition = json!({"files":[{"id":"extra","text":"x".repeat(extra)}]}).to_string();
    candidate.apply(102, addition.as_bytes()).unwrap();
    assert!(candidate.encode().len() <= STORE_BYTES, "the file alone would fit");
    let mut oversized = profile.first_run_init(10);
    oversized.state_snapshot["files"] = json!(candidate.files);
    assert!(matches!(
        profile.request_body(&oversized, ""),
        Err(portos_skydive_transport::SkydiveError::TooLarge { what: "session body", .. })
    ));
    assert_eq!(opened.store.apply(Revision(102), Arc::from(addition.as_bytes())), Err(StoreError::Full));
    drop(opened);
    let (init, mut reopened) = for_call(&dir, &profile, 1).unwrap();
    assert!(reopened.notice.is_none());
    assert_eq!(init.history.number, 10);
    assert_eq!(init.state_snapshot["revision"], 101);
    assert!(init.state_snapshot["files"] == saved["files"], "the original file must survive refusal");
    assert!(profile.request_body(&init, "").is_ok());
    reopened.store.session_opened().unwrap();
    assert_eq!(read_store(&dir)["history"]["number"], 10);
}

#[test]
fn an_older_unofferable_file_is_kept_aside_and_the_call_can_start() {
    let home = TestHome::new();
    let dir = home.path().join("old-snapshot");
    let store = dir.join(STORE_DIR);
    fs::create_dir_all(&store).unwrap();
    let mut state = StoreState { revision: 104, ..StoreState::default() };
    state.files.push(json!({"id":"large","text":"x".repeat(MAX_SESSION_BODY - 512)}));
    let bytes = state.encode();
    assert!(bytes.len() <= STORE_BYTES);
    fs::write(store.join(STATE_FILE), &bytes).unwrap();
    let _ = read_store(&dir);
    let profile = Profile::macos_recorded().unwrap();
    let (init, opened) = for_call(&dir, &profile, 1).unwrap();
    assert_eq!(opened.notice, Some(portos_skydive_session::edge::store::StoreNotice::Unreadable));
    assert_eq!(init.state_snapshot, first_run_state_snapshot());
    assert!(profile.request_body(&init, "").is_ok());
    assert!(fs::read(store.join("state.json.unreadable-1")).unwrap() == bytes, "recovery must preserve every byte");
}

/// The server checks the uploaded history against the states it knows, so a call offers the saved
/// store exactly as the server's updates left it: expired items and old done tasks included.
#[test]
fn a_call_offers_the_saved_store_unchanged() {
    use portos_skydive_core::wire::history::FRAME_HEADER_LEN;

    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let fake = history_server();
    let config = config(&home, &fake);
    let dir = config.data_dir.as_deref().unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let old = json!({"id":"old","created":now-604_801,"task_ids":[1],"expires_at":now-1,"revision":1});
    let live = json!({"id":"live","created":now-1,"expires_at":now+123,"task_ids":[4],"revision":5});
    let state = json!({
        "version":1,"revision":105,"next_task_id":8,"history":{"id":uuid::Uuid::new_v4().to_string(),"number":1},
        "tasks":[{"id":1,"state":"done","created":now-30*86_400},{"id":4,"state":"done","created":0},
                 {"id":5,"state":"done","created":0}],
        "deferred_tasks":{"ids":[5]},"deferred_files":[{"task_id":5,"count":1}],
        "items":[old,live],
        "files":[{"id":"kept","owner_task_id":5}]
    });
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    fs::write(dir.join(STORE_DIR).join(STATE_FILE), state.to_string()).unwrap();
    let call = start(&config);
    let offer = fake.offered_memory(0).unwrap();
    let snapshot = &offer["state_snapshot"];
    assert_eq!(offer["history"]["remaining_items"], 2);
    assert_eq!(snapshot["revision"], 105);
    assert_eq!(snapshot["tasks"], json!([state["tasks"][0], state["tasks"][1]]));
    assert_eq!(snapshot["deferred_tasks"], state["deferred_tasks"]);
    validate_archive(&fake, &call, 105);
    let frames = fake.seen().binaries;
    assert_eq!(frames.len(), 3);
    for (frame, records) in frames.iter().zip([json!([state["tasks"][2]]), json!([state["files"][0]]), json!([live, old])]) {
        let raw = inflate_page(&frame[FRAME_HEADER_LEN..], STORE_BYTES).unwrap();
        assert_eq!(serde_json::from_slice::<Value>(&raw).unwrap(), records);
    }
    assert_eq!(call.stop().close_reason, Some(CloseReason::UserStop));
    let saved = read_store(dir);
    for key in ["items", "tasks", "files", "deferred_tasks", "deferred_files", "revision", "next_task_id"] {
        assert_eq!(saved[key], state[key], "{key} is saved unchanged");
    }
    assert_eq!(worker::unjoined_threads(), 0);
}

#[test]
fn native_items_travel_once_in_the_snapshot_and_survive_repeated_restarts() {
    let _guard = lock_calls(&CALLS);
    let home = TestHome::new();
    let fake = FakeSkydive::start_sessions([Script::input_text(), Script::input_text(), Script::input_text()]);
    let config = config(&home, &fake);
    let dir = config.data_dir.as_deref().unwrap();
    let now = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    let record = |n| {
        json!({"id":format!("session{n}/window0/item000002"),"kind":"command","created":now+n,
        "expires_at":now+600,"task_ids":[],"revision":1,"ciphertext":format!("opaque-{n}")})
    };
    for n in 1..=3 {
        let call = start(&config);
        let offer = fake.offered_memory(usize::try_from(n - 1).unwrap()).unwrap();
        assert_eq!(offer["history"]["number"], n);
        assert_eq!(offer["history"]["remaining_items"], 0);
        let snapshot = &offer["state_snapshot"];
        if n == 1 {
            assert!(snapshot.get("items").is_none());
        } else {
            assert_eq!(snapshot["items"], json!((1..n).map(record).collect::<Vec<_>>()));
        }
        fake.push(json!({"type":"memory.update","event_id":format!("evt:add{n}"),"update":{
            "update_id":format!("upd:add{n}"),"base_revision":n-1,"next_task_id":1,"items":[record(n)],
            "tasks":[],"files":[],"delete_task_ids":[],"delete_file_ids":[]
        }}));
        wait("the new item", || fake.received().iter().any(|e| e["type"] == "memory.updated" && e["revision"] == n));
        assert_eq!(call.stop().close_reason, Some(CloseReason::UserStop));
        assert_eq!(read_store(dir)["items"], json!((1..=n).map(record).collect::<Vec<_>>()));
    }
    let (init, start) = for_call(dir, &Profile::macos_recorded().unwrap(), 1).unwrap();
    assert_eq!(init.state_snapshot["items"].as_array().unwrap().len(), 3);
    assert_eq!(start.store.pages(Revision(3)).unwrap(), [b"[]", b"[]"]);
    assert_eq!(fake.offers(), 3);
}

#[test]
fn oversized_native_history_is_paged_instead_of_truncated_or_quarantined() {
    let home = TestHome::new();
    let dir = home.path().join("paged");
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    let items: Vec<_> = (0..132)
        .map(|n| {
            json!({"id":format!("item{n}"),"kind":"reasoning",
        "created":n,"expires_at":n+600,"task_ids":[],"revision":1,"ciphertext":"x".repeat(65536)})
        })
        .collect();
    let saved = json!({"version":1,"revision":9,"next_task_id":1,"history":{"id":"previous","number":1},
        "tasks":[],"files":[],"items":items,"deferred_files":[]});
    fs::write(dir.join(STORE_DIR).join(STATE_FILE), serde_json::to_vec(&saved).unwrap()).unwrap();
    let (init, start) = for_call(&dir, &Profile::macos_recorded().unwrap(), 1).unwrap();
    assert_eq!(init.history.remaining_items, 132);
    assert!(init.state_snapshot.get("items").is_none());
    let pages = start.store.pages(Revision(9)).unwrap();
    assert_eq!(pages.iter().skip(2).map(|p| serde_json::from_slice::<Vec<Value>>(p).unwrap().len()).sum::<usize>(), 132);
}
