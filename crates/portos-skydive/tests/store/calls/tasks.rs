//! Exercise the actual worker dispatch during a fake call and after its writer has drained.

use std::sync::Arc;

use portos_domain::protocol::DispatchParams;
use portos_domain::{CAPABILITY_PREFIX, Message, MessageHeader};
use portos_jsonrpc::error_codes;
use portos_plugin_sdk::Plugin;
use portos_skydive::worker::MakeDeps;
use portos_skydive::{INTERFACE, ROUTE_ID, SkydiveConfig, SkydivePlugin};

use super::*;

#[path = "tasks/transport.rs"]
mod transport;

fn plugin(dir: &std::path::Path, make: MakeDeps) -> SkydivePlugin {
    let cfg = SkydiveConfig { data_dir: Some(dir.to_owned()), ..SkydiveConfig::default() };
    SkydivePlugin::with(make, Box::new(Interactive), Arc::new(Mutex::new(Some(cfg))))
}

fn params() -> DispatchParams {
    DispatchParams {
        instance_id: ROUTE_ID.into(),
        local_route_id: ROUTE_ID.into(),
        dispatch_id: "test-dispatch".into(),
        timeout_ms: 1000,
        message: Message {
            header: MessageHeader { namespace: format!("{CAPABILITY_PREFIX}{INTERFACE}"), name: "get-tasks".into(), version: "1.0".into() },
            body: json!({}),
        },
    }
}

fn seed(fake: &FakeSkydive, entered: &std::sync::mpsc::Receiver<()>, permit: &std::sync::mpsc::SyncSender<()>) {
    let mut first = pushed(0);
    // Two file entries in the recorded shape (invented values): a note the task owns, and one that
    // another task also references.
    let recorded = vec![
        json!({"id": "file:1", "owner_task_id": 7, "revision": 1, "ciphertext_len": 152, "referenced_task_ids": []}),
        json!({"id": "file:2", "owner_task_id": 7, "revision": 1, "ciphertext_len": 508, "referenced_task_ids": [6, 7]}),
    ];
    first["update"]["tasks"][0]["id"] = recorded[0]["owner_task_id"].clone();
    first["update"]["files"] = Value::Array(recorded);
    let mut second = pushed(1);
    second["update"]["tasks"][0]["state"] = json!("queued");
    for (i, update) in [first, second].into_iter().enumerate() {
        fake.push(update);
        entered.recv_timeout(LIMIT).unwrap();
        permit.try_send(()).unwrap();
        wait_until("the task to be committed", || of_type(&fake.received(), "memory.updated").len() > i);
    }
}

fn piano_update(fake: &FakeSkydive, n: u64) {
    let mut update = pushed(n);
    update["update"]["tasks"] = json!([]);
    fake.push(update);
}

#[test]
fn get_tasks_reads_two_committed_tasks_during_piano_load_and_after_the_call() {
    // The existing store call tests share process-wide thread accounting.
    let one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_th, dir) = data_dir();
    let fake = FakeSkydive::start(Script::input_text());
    let (mut deps, _log) = call::deps(&fake.endpoint());
    let (disk, entered, release) = gated_disk(3);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    let h = &deps.init.history;
    store.begin(StoreState::starting(&deps.init.state_snapshot, HistoryKey { id: h.id.clone(), number: h.number }));
    deps.store = StoreStart { store: Box::new(store), notice: None };
    let deps = Mutex::new(Some(deps));
    let plugin = plugin(&dir, Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))));
    let permit = release; // Drop the write gate before stopping the call on any failed check.
    let rt = tokio::runtime::Builder::new_current_thread().build().unwrap();
    plugin.session().say("Play a chord".into()).unwrap();
    seed(&fake, &entered, &permit);

    // The piano workload is 84 updates, sent in bursts of 12 as in tests/memory.rs.
    // Hold the first replacement open until after the read has answered.
    for n in 2..14 {
        piano_update(&fake, n);
    }
    entered.recv_timeout(LIMIT).unwrap();
    let start = Instant::now();
    let during = rt.block_on(plugin.dispatch(params()));
    let elapsed = start.elapsed();
    permit.try_send(()).unwrap();
    wait_until("the first piano burst to be acknowledged", || of_type(&fake.received(), "memory.updated").len() == 14);
    for first in (14..86).step_by(12) {
        for n in first..first + 12 {
            piano_update(&fake, n);
        }
        let count = usize::try_from(first + 12).unwrap();
        wait_until("the piano updates to be acknowledged", || of_type(&fake.received(), "memory.updated").len() == count);
    }
    plugin.session().end().unwrap();
    assert_eq!(worker::unjoined_threads(), 0);
    drop(one);

    assert!(elapsed <= Duration::from_millis(100), "get-tasks took {elapsed:?} during a call");
    let expected = json!({"tasks": [
        {"state": "active", "title": "step 0", "notes": [{"available": false}, {"available": false}]},
        {"state": "queued", "title": "step 1", "notes": []}
    ]});
    for reply in [during, rt.block_on(plugin.dispatch(params()))] {
        let body = reply.unwrap().response.unwrap().body;
        assert!(body == expected, "the snapshot did not match the expected text-only tasks");
    }
}

#[tokio::test]
async fn get_tasks_returns_the_typed_error_and_leaves_a_corrupt_file_intact() {
    let (_th, dir) = data_dir();
    let plugin = plugin(&dir, Box::new(|| panic!("a snapshot read must never start a call")));
    let empty = plugin.dispatch(params()).await.unwrap().response.unwrap().body;
    assert_eq!(empty, json!({"tasks": []}));
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    let path = state_file(&dir);
    fs::write(&path, b"not JSON").unwrap();
    let err = plugin.dispatch(params()).await.err().unwrap();
    assert_eq!(err.code, error_codes::UNAVAILABLE);
    assert_eq!(err.data, Some(json!({"type": "UNAVAILABLE", "reason": "SKYDIVE_STORE_UNREADABLE"})));
    assert!(fs::read(path).unwrap() == b"not JSON");
}
