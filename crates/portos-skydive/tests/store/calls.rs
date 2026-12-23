use std::fs;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use portos_skydive::worker::{self, Desktop, Session};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::StoreStart;
use portos_skydive_session::edge::store::DiskStore;
use portos_skydive_session::edge::store::disk::{STORE_DIR, UNREADABLE_PREFIX};
use portos_skydive_session::edge::store::format::{HistoryKey, StoreState};
use portos_skydive_session::edge::store::history::for_call;
use portos_skydive_session::session::Session as Call;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script};
use serde_json::{Value, json};

use super::{CIPHER, LIMIT, REV, call, data_dir, file_revision, gated_disk, saved_bytes, state_file};

const UPDATES: usize = 5;
static ONE_CALL: Mutex<()> = Mutex::new(());

#[path = "calls/deletion.rs"]
mod deletion;

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[path = "calls/shutdown.rs"]
mod shutdown;

#[path = "calls/tasks.rs"]
mod tasks;

/// Polls `done` until it holds; panics with `what` after [`LIMIT`].
fn wait_until(what: &str, done: impl FnMut() -> bool) {
    assert!(wait_within(LIMIT, done), "timed out waiting for {what}");
}

fn wait_within(within: Duration, mut done: impl FnMut() -> bool) -> bool {
    let deadline = Instant::now() + within;
    loop {
        if done() {
            return true;
        }
        if Instant::now() >= deadline {
            return false;
        }
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
}

fn of_type(received: &[Value], t: &str) -> Vec<Value> {
    received.iter().filter(|m| m["type"] == t).cloned().collect()
}

/// `memory.update` `n` (from 0), on the revision the one before it made.
fn pushed(n: u64) -> Value {
    let task = json!({"id": 300 + n, "request": format!("step {n}"), "source": "spoken_summary", "state": "active"});
    let item = json!({"id": format!("item{n}"), "kind": "reasoning", "task_ids": [300 + n], "revision": 1, "ciphertext": CIPHER});
    json!({"type": "memory.update", "event_id": format!("event_upd{n}"), "update": {"update_id": format!("upd:{n}"),
        "base_revision": REV + n, "next_task_id": 301 + n, "tasks": [task], "items": [item], "files": [],
        "delete_task_ids": [], "delete_file_ids": []}})
}

#[test]
fn memory_updated_never_goes_before_the_replace_and_the_file_holds_no_secret() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_th, dir) = data_dir();
    let fake = FakeSkydive::start(Script::input_text());
    let (mut deps, _log) = call::deps(&fake.endpoint());
    let (disk, entered, release) = gated_disk(UPDATES);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    let h = &deps.init.history;
    store.begin(StoreState::starting(&deps.init.state_snapshot, HistoryKey { id: h.id.clone(), number: h.number }));
    deps.store = StoreStart { store: Box::new(store), notice: None };
    let call = Call::start(deps).unwrap();
    let permit = release; // Unblock the writer before dropping the call if a check fails.
    wait_until("the call to open", || call.status().phase == Phase::Open);

    for n in 0..UPDATES {
        fake.push(pushed(u64::try_from(n).unwrap()));
    }
    // The store commits the updates queued behind a commit together (group commit), so there are
    // between 1 and UPDATES commits; each one waits at the gate before it is durable.
    let acked = || of_type(&fake.received(), "memory.updated");
    let mut commits = 0;
    let mut at_gate = entered.recv_timeout(LIMIT).is_ok();
    while at_gate {
        // Two later messages on the ordered channel, sent on separate loop passes. An early ack
        // would precede the second message even if the first were emitted in the ack's tick.
        for marker in [commits * 2, commits * 2 + 1] {
            call.say("barrier".into(), TextSource::Typed).unwrap();
            wait_until("the transport barrier", || of_type(&fake.received(), "input.text.append").len() > marker);
        }
        commits += 1;
        // Nothing is acknowledged before it is durable: the acknowledgements so far are exactly the
        // revisions saved before this commit, in order.
        let acks = acked();
        let saved = file_revision(&dir).unwrap_or(REV);
        assert_eq!(saved, REV + u64::try_from(acks.len()).unwrap(), "acknowledged before replace");
        for (n, ack) in acks.iter().enumerate() {
            assert_eq!((&ack["revision"], &ack["outcome"]), (&json!(REV + u64::try_from(n + 1).unwrap()), &json!("committed")));
        }
        permit.try_send(()).unwrap();
        // This commit's acknowledgements, until all are in or the next commit is at the gate.
        at_gate = false;
        wait_until("the acknowledgement or the next commit", || {
            at_gate = at_gate || entered.try_recv().is_ok();
            at_gate || acked().len() == UPDATES
        });
    }
    assert!((1..=UPDATES).contains(&commits), "{commits} commits");
    assert_eq!(file_revision(&dir), Some(REV + u64::try_from(UPDATES).unwrap()));
    if commits < UPDATES {
        // A gate is left: the store's last write, when the call ends, may go.
        permit.try_send(()).unwrap();
    }
    let report = call.stop();
    assert_eq!(report.close_reason, Some(CloseReason::UserStop));
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    let state = StoreState::decode(&saved_bytes(&dir).unwrap()).unwrap();
    assert_eq!(state.tasks.len(), UPDATES);
    // I13: nothing the sign-in or the server's answer carries is in what the store wrote.
    for entry in fs::read_dir(dir.join(STORE_DIR)).unwrap() {
        let bytes = fs::read(entry.unwrap().path()).unwrap();
        let text = String::from_utf8_lossy(&bytes);
        for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]) {
            assert!(!text.contains(secret), "a credential or session identifier is in the store");
        }
    }
}

#[test]
fn a_store_that_cannot_quarantine_its_file_closes_on_the_first_save_without_an_ack() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_th, dir) = data_dir();
    let folder = dir.join(STORE_DIR);
    fs::create_dir_all(&folder).unwrap();
    for n in 1..=100 {
        fs::write(folder.join(format!("{UNREADABLE_PREFIX}{n}")), b"older copy").unwrap();
    }
    fs::write(state_file(&dir), b"unreadable").unwrap();
    let fake = FakeSkydive::start(Script::input_text());
    let (mut deps, _log) = call::deps(&fake.endpoint());
    (deps.init, deps.store) = for_call(&dir, &deps.profile, deps.init.history.number).unwrap();
    let call = Call::start(deps).unwrap();
    wait_until("the call to open", || call.status().phase == Phase::Open);
    fake.push(pushed(0));
    wait_until("the call to close", || call.is_finished());
    assert_eq!(call.join().close_reason, Some(CloseReason::StoreUnreadable));
    assert_eq!(of_type(&fake.received(), "memory.updated").len(), 0);
    assert!(fs::read(state_file(&dir)).unwrap() == b"unreadable");
    assert_eq!(worker::unjoined_threads(), 0);
}

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

#[test]
fn a_call_whose_saved_tasks_are_unreadable_says_so_and_goes_on() {
    let _one = ONE_CALL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (_th, dir) = data_dir();
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    fs::write(state_file(&dir), b"\x00garbage").unwrap();
    let fake = FakeSkydive::start(Script::input_text());
    let (mut deps, _log) = call::deps(&fake.endpoint());
    (deps.init, deps.store) = for_call(&dir, &deps.profile, deps.init.history.number).unwrap();
    let deps = Mutex::new(Some(deps));
    let session = Session::new(Box::new(move || Ok(deps.lock().unwrap().take().expect("one call"))), Box::new(Interactive));

    session.say("hello".into()).unwrap();
    let status = session.status();
    assert_eq!(status.attributes().notice.as_deref(), Some("SKYDIVE_STORE_UNREADABLE"));
    assert_eq!(status.to_json()["notice"], "SKYDIVE_STORE_UNREADABLE");
    assert_eq!(status.call_state, "open", "the call goes on");
    fake.push(pushed(0));
    wait_until("the update's acknowledgement", || !of_type(&fake.received(), "memory.updated").is_empty());
    session.end().expect("a call was running");
    drop(session);
    assert_eq!(worker::unjoined_threads(), 0, "every thread of the call was joined");

    assert_eq!(fs::read(dir.join(STORE_DIR).join("state.json.unreadable-1")).unwrap(), b"\x00garbage");
    assert_eq!(file_revision(&dir), Some(REV + 1), "the fresh call's update is saved");
}
