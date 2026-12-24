//! The facade's saved store (Skydive part 2, section 4): `Store::on(dir)` opens the engine's disk
//! store in `dir/store` and holds its lock; a second open is refused; a summary counts what is
//! saved; `fresh_start` drops the conversation and keeps the tasks and notes; `list` reads every
//! session folder. The call tests run against the fake server on loopback only.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::fs;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};
use skydive::store::{self, Store, StoreNotice, Summary};
use skydive::{Button, Config, Credentials, ErrorKind, Frame, InputError, InputSink, Key, Size};

const LIMIT: Duration = Duration::from_secs(30);

// One call at a time in this binary: each call starts its own lanes and the fake server's peer.
static CALLS: Mutex<()> = Mutex::new(());

fn one_call() -> MutexGuard<'static, ()> {
    CALLS.lock().unwrap_or_else(PoisonError::into_inner)
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

/// A saved store from earlier calls (as the engine writes it): an open task, a done one, a note
/// and three items of conversation.
fn seed(session: &Path) {
    let now = now();
    let item = |i| json!({"id": format!("item_{i}"), "created": now - 30.0, "expires_at": now + 604_800.0, "kind": "note", "text": "kept"});
    let state = json!({"version": 1, "revision": 120, "next_task_id": 3,
        "history": {"id": "8E2C1C7A-2D4B-4F43-9A51-3C1F5C1D2E10", "number": 3},
        "last_update_id": "upd:seed", "origin_event_id": null,
        "tasks": [{"id": 1, "state": "active", "title": "find the red ball", "created": now - 60.0},
                  {"id": 2, "state": "done", "title": "say hello", "created": now - 60.0}],
        "files": [{"id": "f1", "revision": 1, "owner_task_id": 1, "title": "where", "body": "behind the sofa"}],
        "items": [item(1), item(2), item(3)], "deferred_files": []});
    let dir = session.join("store");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();
}

#[test]
fn a_second_open_is_refused_while_the_first_holds_it() {
    let tmp = tempfile::tempdir().unwrap();
    let first = Store::on(tmp.path()).unwrap();
    let e = Store::on(tmp.path()).map(drop).unwrap_err();
    assert_eq!(e.kind, ErrorKind::StoreInUse, "{e:?}");
    assert!(e.to_string().contains("in use by another run"), "{e}");
    drop(first);
    Store::on(tmp.path()).expect("free again once the first is dropped");
}

#[test]
fn an_unwritable_dir_is_a_typed_error() {
    let tmp = tempfile::tempdir().unwrap();
    let file = tmp.path().join("a-file");
    fs::write(&file, b"not a folder").unwrap();
    let e = Store::on(&file.join("session")).map(drop).unwrap_err();
    assert_eq!(e.kind, ErrorKind::StoreUnwritable, "{e:?}");
}

#[test]
fn an_import_cut_short_leaves_the_store_empty_and_can_be_done_again() {
    let from = tempfile::tempdir().unwrap();
    seed(from.path());
    let saved = store::export(from.path()).unwrap().unwrap();
    let to = tempfile::tempdir().unwrap();
    let partial = to.path().join("store").join("state.json.import");

    // It fails while writing: what a call would open is still empty.
    fs::create_dir_all(&partial).unwrap();
    store::import(to.path(), &saved).unwrap_err();
    assert_eq!(store::export(to.path()).unwrap(), None);
    fs::remove_dir(&partial).unwrap();

    // The program died half way: the piece it left behind does not matter.
    fs::write(&partial, &saved[..saved.len() / 2]).unwrap();
    assert_eq!(store::export(to.path()).unwrap(), None);
    store::import(to.path(), &saved).unwrap();
    assert_eq!(store::export(to.path()).unwrap().unwrap(), saved);
    assert!(!partial.exists(), "nothing is left beside the state");
}

#[test]
fn an_import_larger_than_a_store_is_refused() {
    let tmp = tempfile::tempdir().unwrap();
    let saved = vec![b' '; 64 * 1024 * 1024 + 1];
    assert_eq!(store::import(tmp.path(), &saved).unwrap_err().kind(), std::io::ErrorKind::InvalidData);
    assert_eq!(store::export(tmp.path()).unwrap(), None);
}

#[test]
fn summary_of_a_fresh_store_is_empty() {
    let tmp = tempfile::tempdir().unwrap();
    let store = Store::on(tmp.path()).unwrap();
    assert_eq!(store.summary(), Summary::default());
    assert!(tmp.path().join("store").join("state.lock").exists(), "the engine's lock is in dir/store");
}

#[test]
fn fresh_start_keeps_tasks_and_notes() {
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let mut store = Store::on(tmp.path()).unwrap();
    let before = store.summary();
    assert_eq!((before.tasks_open, before.tasks_done, before.notes, before.items), (1, 1, 1, 3), "{before:?}");
    assert!(before.last_saved.is_some());

    let rejected = tmp.path().join("store/rejected");
    std::fs::create_dir(&rejected).unwrap();
    std::fs::write(rejected.join("saved.json"), b"{}").unwrap();
    store.fresh_start().unwrap();
    assert!(!rejected.exists());
    let after = store.summary();
    assert_eq!((after.tasks_open, after.tasks_done, after.notes, after.items), (1, 1, 1, 0), "{after:?}");
    drop(store);

    // It is saved, and it is not the server's refusal: later calls may offer items again.
    let again = Store::on(tmp.path()).unwrap();
    assert_eq!(again.summary().items, 0);
    assert!(!tmp.path().join("store").join("history.refused").exists());
}

#[test]
fn contents_name_a_sealed_note_by_its_task_and_keep_a_long_request_to_one_line() {
    let tmp = tempfile::tempdir().unwrap();
    let now = now();
    let request = format!("You drive a robot vacuum.\nButtons: {}", "x ".repeat(100));
    let state = json!({"version": 1, "revision": 4, "next_task_id": 3,
        "history": {"id": "8E2C1C7A-2D4B-4F43-9A51-3C1F5C1D2E10", "number": 1},
        "last_update_id": "upd:seed", "origin_event_id": null,
        "tasks": [{"id": 1, "state": "done", "title": "Survey near dock", "created": now},
                  {"id": 2, "state": "done", "request": request, "created": now}],
        "files": [{"id": "f1", "revision": 1, "owner_task_id": 1, "ciphertext": "AQAA"},
                  {"id": "f2", "revision": 1, "owner_task_id": 9, "ciphertext": "AQAA"},
                  {"id": "f3", "revision": 1, "owner_task_id": 1, "title": "where", "body": "behind the sofa"}],
        "items": [], "deferred_files": []});
    let dir = tmp.path().join("store");
    fs::create_dir_all(&dir).unwrap();
    fs::write(dir.join("state.json"), serde_json::to_vec(&state).unwrap()).unwrap();

    let c = store::contents(tmp.path());
    assert_eq!(c.notes, ["(encrypted) on task \"Survey near dock\"", "(encrypted)", "where"]);
    let long = &c.tasks[1].title;
    assert!(long.starts_with("You drive a robot vacuum. Buttons: x x"), "{long}");
    assert!(!long.contains('\n') && long.chars().count() <= 100 && long.ends_with('…'), "{long}");
}

#[test]
fn list_reads_every_session_dir() {
    let tmp = tempfile::tempdir().unwrap();
    seed(&tmp.path().join("kitchen"));
    drop(Store::on(&tmp.path().join("hallway")).unwrap());
    fs::write(tmp.path().join("notes.txt"), b"not a session").unwrap();
    fs::create_dir_all(tmp.path().join("empty-folder")).unwrap();
    // A session another run holds is listed all the same: listing takes no lock.
    let held = Store::on(&tmp.path().join("kitchen")).unwrap();

    let listed = store::list(tmp.path());
    let names: Vec<&str> = listed.iter().map(|(n, _)| n.as_str()).collect();
    assert_eq!(names, ["hallway", "kitchen"]);
    assert_eq!(listed[0].1, Summary::default());
    let kitchen = &listed[1].1;
    assert_eq!((kitchen.tasks_open, kitchen.tasks_done, kitchen.notes, kitchen.items), (1, 1, 1, 3), "{kitchen:?}");
    drop(held);
    assert_eq!(store::list(&tmp.path().join("missing")), Vec::new());
}

#[test]
fn contents_lists_the_tasks_and_notes() {
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let c = store::contents(tmp.path());
    let tasks: Vec<(&str, &str)> = c.tasks.iter().map(|t| (t.state.as_str(), t.title.as_str())).collect();
    assert_eq!(tasks, [("active", "find the red ball"), ("done", "say hello")]);
    assert_eq!(c.notes, ["where"]);
}

// ---- Calls through the fake server ----

#[derive(Clone, Default)]
struct Nothing;

impl InputSink for Nothing {
    fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }
    fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
}

/// A painter pushing pictures until dropped.
struct Painter {
    drawing: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Drop for Painter {
    fn drop(&mut self) {
        self.drawing.store(false, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.join().unwrap();
        }
    }
}

fn call_config(fake: &FakeSkydive, store: Store) -> (Config, Painter) {
    let (surface, frames) = skydive::surface(Size::new(640, 360));
    let drawing = Arc::new(AtomicBool::new(true));
    let thread = {
        let drawing = drawing.clone();
        thread::spawn(move || {
            let mut shade = 0u8;
            while drawing.load(Ordering::Acquire) {
                shade = shade.wrapping_add(3);
                let px: Vec<u8> = [shade, 80, 160, 255].iter().copied().cycle().take(640 * 360 * 4).collect();
                frames.push(Frame::Rgba { width: 640, height: 360, stride: 640 * 4, pixels: &px });
                thread::sleep(Duration::from_millis(20)); // the host's own drawing pace
            }
        })
    };
    let config = Config::builder()
        .surface(surface)
        .input(Nothing)
        .instructions("Find the red ball.")
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(LIMIT)
        .store(store)
        .build()
        .unwrap();
    (config, Painter { drawing, thread: Some(thread) })
}

/// The server writes a task on the typed text, as the agent does.
fn writes_a_task() -> Script {
    let update = json!({"type": "memory.update", "event_id": "event_task_written",
        "update": {"update_id": "upd_task", "base_revision": 0, "next_task_id": 2,
            "tasks": [{"id": 1, "state": "active", "title": "find the red ball", "created": now()}],
            "delete_task_ids": [], "items": [], "files": [], "delete_file_ids": []}});
    Script {
        steps: vec![Step::SessionCreated, Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT }, Step::Send(update)],
        accept_text: false,
    }
}

fn updated(fake: &FakeSkydive) -> bool {
    fake.received().iter().any(|m| m["type"] == "memory.updated")
}

#[test]
fn a_second_run_on_the_same_store_sees_the_task_the_first_wrote() {
    let _one = one_call();
    let tmp = tempfile::tempdir().unwrap();
    let fake = FakeSkydive::start_sessions([writes_a_task(), Script::input_text()]);

    let (config, painter) = call_config(&fake, Store::on(tmp.path()).unwrap());
    let call = skydive::start(config).unwrap();
    // The store is held while the run has it.
    assert_eq!(Store::on(tmp.path()).map(drop).unwrap_err().kind, ErrorKind::StoreInUse);
    wait_until("the task acknowledged", || updated(&fake));
    drop(call.end());
    drop(painter);

    let between = Store::on(tmp.path()).unwrap();
    assert_eq!(between.summary().tasks_open, 1, "{:?}", between.summary());

    let (config, painter) = call_config(&fake, between);
    let call = skydive::start(config).unwrap();
    let offered: Value = fake.offered_memory(1).expect("a second offer");
    let tasks = offered["state_snapshot"]["tasks"].as_array().cloned().unwrap_or_default();
    assert!(tasks.iter().any(|t| t["id"] == 1 && t["title"] == "find the red ball"), "{offered}");
    assert_eq!(call.notice(), None);
    drop(call.end());
    drop(painter);
}

/// Refuses the offered history after its frames, as the live server refuses a fresh install's items.
fn refuses_history() -> Script {
    Script { steps: vec![Step::SessionCreated, Step::RefuseHistory], accept_text: false }
}

/// A server close after the history frames that gives no reason is not a refusal: the call is
/// not started again and the saved conversation is kept.
#[test]
fn a_close_without_a_code_does_not_drop_the_history() {
    let _one = one_call();
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let closes = Script { steps: vec![Step::SessionCreated, Step::CloseAfterHistory], accept_text: false };
    let fake = FakeSkydive::start_sessions([closes, Script::input_text()]);

    let (config, painter) = call_config(&fake, Store::on(tmp.path()).unwrap());
    // The call opened and then ended: either it is reported ended, or saying the instructions failed.
    if let Ok(call) = skydive::start(config) {
        assert_eq!(call.notice(), None);
        wait_until("the call ends", || call.is_finished());
        drop(call.end());
    }
    drop(painter);
    assert_eq!(fake.offers(), 1, "the call did not start again");
    assert_eq!(fake.script_error(), None);
    let summary = Store::on(tmp.path()).unwrap().summary();
    assert_eq!(summary.items, 3, "the saved conversation is kept: {summary:?}");
    assert!(!tmp.path().join("store").join("history.refused").exists(), "no refusal marker");
}

#[test]
fn a_refused_history_is_dropped_and_the_tasks_and_notes_are_kept() {
    let _one = one_call();
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let fake = FakeSkydive::start_sessions([refuses_history(), Script::input_text()]);

    let (config, painter) = call_config(&fake, Store::on(tmp.path()).unwrap());
    let call = skydive::start(config).unwrap();
    assert_eq!(call.notice(), Some(StoreNotice::HistoryDropped));
    assert_eq!(fake.offers(), 2, "the call started again once");
    let first = fake.offered_memory(0).unwrap();
    let second = fake.offered_memory(1).unwrap();
    assert_eq!(first["history"]["remaining_items"], 3, "{first}");
    assert_eq!(second["history"]["remaining_items"], 0, "{second}");
    assert_eq!(second["state_snapshot"]["tasks"].as_array().map(Vec::len), Some(2), "{second}");
    wait_until("the instructions at the second server", || fake.received().iter().any(|m| m["type"] == "input.text.append"));
    drop(call.end());
    drop(painter);

    let summary = Store::on(tmp.path()).unwrap().summary();
    assert_eq!((summary.tasks_open, summary.tasks_done, summary.notes, summary.items), (1, 1, 1, 0), "{summary:?}");
}

/// The live server may ask for the history, and refuse it, seconds after the call opened: after
/// `start` has returned (here, only once the instructions came). The call is made again without
/// the saved conversation all the same, and the instructions are said to the new attempt.
#[test]
fn a_history_refused_after_start_returned_makes_the_call_again() {
    let _one = one_call();
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let late = Script {
        steps: vec![Step::SessionCreated, Step::AwaitClient { type_: "input.text.append".into(), timeout: LIMIT }, Step::RefuseHistory],
        accept_text: false,
    };
    let fake = FakeSkydive::start_sessions([late, Script::input_text()]);

    let (config, painter) = call_config(&fake, Store::on(tmp.path()).unwrap());
    let call = skydive::start(config).unwrap();
    assert_eq!(call.notice(), None, "nothing was refused while start waited");
    wait_until("the call made again", || !call.is_finished() && fake.offers() == 2);
    assert_eq!(call.notice(), Some(StoreNotice::HistoryDropped));
    let second = fake.offered_memory(1).unwrap();
    assert_eq!(second["history"]["remaining_items"], 0, "{second}");
    assert_eq!(second["state_snapshot"]["tasks"].as_array().map(Vec::len), Some(2), "{second}");
    wait_until("the instructions at the second server", || fake.received().iter().any(|m| m["type"] == "input.text.append"));
    assert!(call.status().open, "{:?}", call.status());
    drop(call.end());
    drop(painter);

    let summary = Store::on(tmp.path()).unwrap().summary();
    assert_eq!((summary.tasks_open, summary.tasks_done, summary.notes, summary.items), (1, 1, 1, 0), "{summary:?}");
}

/// The host keeps one [`skydive::AudioIn`]: when the server refuses the saved history and the call
/// is made again, what the host pushes reaches the second attempt (the first, stopped, does not
/// take the samples with it).
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
#[test]
fn pushed_audio_reaches_the_call_made_again_after_a_refused_history() {
    /// 20 ms at 16 kHz.
    const BLOCK: usize = 320;
    /// Bigger than an Opus packet of silence, smaller than 20 ms of a half-scale tone.
    const LOUD: usize = 50;
    let _one = one_call();
    let tmp = tempfile::tempdir().unwrap();
    seed(tmp.path());
    let fake = FakeSkydive::start_sessions([refuses_history(), Script::input_text()]);
    let (surface, frames) = skydive::surface(Size::new(640, 360));
    let drawing = Arc::new(AtomicBool::new(true));
    let thread = {
        let drawing = drawing.clone();
        thread::spawn(move || {
            let px: Vec<u8> = [40, 80, 160, 255].iter().copied().cycle().take(640 * 360 * 4).collect();
            while drawing.load(Ordering::Acquire) {
                frames.push(Frame::Rgba { width: 640, height: 360, stride: 640 * 4, pixels: &px });
                thread::sleep(Duration::from_millis(20)); // the host's own drawing pace
            }
        })
    };
    let painter = Painter { drawing, thread: Some(thread) };
    let (mic, samples) = skydive::audio_in(16_000);
    let config = Config::builder()
        .surface(surface)
        .input(Nothing)
        .instructions("Find the red ball.")
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(LIMIT)
        .store(Store::on(tmp.path()).unwrap())
        .audio_in(samples)
        .build()
        .unwrap();
    let call = skydive::start(config).unwrap();
    assert_eq!(call.notice(), Some(StoreNotice::HistoryDropped));
    assert_eq!(fake.offers(), 2, "the call started again once");
    // Nothing was pushed during the first attempt (nothing pushed is nothing sent), so every
    // loud packet the server hears from here on came up the second attempt's lane.
    assert_eq!(fake.audio().iter().filter(|p| p.len > LOUD).count(), 0, "{:?}", fake.audio());

    let deadline = Instant::now() + LIMIT;
    let mut at = 0usize;
    while fake.audio().iter().filter(|p| p.len > LOUD).count() < 25 {
        assert!(Instant::now() < deadline, "timed out waiting for loud audio at the second server: {:?}", fake.audio());
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        let tone: Vec<i16> =
            (at..at + BLOCK).map(|i| (16_000.0 * (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin()) as i16).collect();
        mic.push(&tone);
        at += BLOCK;
        thread::sleep(Duration::from_millis(20)); // the host's own pace: one block every 20 ms
    }
    let status = call.status();
    assert!(status.open && !status.ended, "{status:?}");
    drop(call.end());
    drop(painter);
}
