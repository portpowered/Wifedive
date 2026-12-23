//! W14, the store on disk (wave 3 Task 41; plan §8.5 "M4 store"; I6, I13, one writer).
//!
//! G1, the store and its lane on a `TestHome`'s data directory:
//! - every §8.5 field survives a commit and a reopen (`referenced_item_ids`, `origin_event_id`,
//!   a task's `source: "spoken_summary"`, a file's next revision under the same id, an item's
//!   ciphertext verbatim);
//! - a crash between the write and the replace (an injected fault) leaves the last good file;
//! - an unreadable file is kept as `state.json.unreadable-<n>` and the call gets
//!   `SKYDIVE_STORE_UNREADABLE` as its notice;
//! - the 8 MiB cap refuses with `StoreFailed`, keeping the file as it was;
//! - Delete my data's seam removes the store folder and nothing else;
//! - group commit: 40 updates on a disk whose flushes take 100 ms, sent as fast as the core accepts
//!   them, are committed in a few groups and acknowledged in order, none refused; a refused put in
//!   a group has the puts before it committed and answered first;
//! - a snapshot whose pages are still being built holds up none of the puts after it.
//!
//! G2, a call against the fake Skydive server:
//! - `memory.updated` never goes before the replace: on a slow disk, the file already holds each
//!   acknowledged revision when the server sees its acknowledgement; the file holds none of the
//!   fake secrets afterwards (I13);
//! - a call whose saved tasks are unreadable starts fresh, says so in its `notice` attribute and
//!   goes on.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::fs;
use std::io;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use portos_skydive_core::bounded::{BumpArena, TextRef};
use portos_skydive_core::effects::{Effect, JobRef, TextAt};
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::InputKind;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::systems::memory::ACKS;
use portos_skydive_core::wire::types::TextSpan;
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::store::disk::{
    Disk, Opened, PREVIOUS_FILE, STATE_FILE, STORE_DIR, STORE_UNREADABLE, TEMP_FILE, saved_state,
};
use portos_skydive_session::edge::store::format::{HistoryKey, StoreState};
use portos_skydive_session::edge::store::history::for_call;
use portos_skydive_session::edge::store::{DiskStore, OsDisk, PageSource, STORE_BYTES, StoreError, StoreNotice, delete_store};
use portos_skydive_session::edge::{
    Assemblies, EffectSink, FramePool, LoopClock, MemStore, OsClock, Store, StoreDeps, StoreLane, StoreSink,
};
use portos_skydive_session::rings::{RingRx, Rings};
use portos_skydive_transport::profile::first_run_state_snapshot;
use portos_testkit::TestHome;
use serde_json::{Value, json};

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
#[path = "store/calls.rs"]
mod calls;
#[path = "store/recording.rs"]
mod recording;
use call::LIMIT;

/// The first-run snapshot's revision: the first update's base.
const REV: u64 = portos_skydive_transport::profile::FIRST_RUN_REVISION;
/// An item's ciphertext: opaque bytes the store keeps as the server sent them.
const CIPHER: &str = "gAAAAABn0p4x-opaque+ciphertext/that=the=store=never=reads==";

/// A disk that can pause just before a commit reaches the disk (the replace of `state.json` or the
/// append to the log), or fail it.
#[derive(Default)]
struct TestDisk {
    gate: Option<ReplaceGate>,
    crash: Arc<AtomicBool>,
}

struct ReplaceGate {
    entered: SyncSender<()>,
    permit: Receiver<()>,
    remaining: usize,
}

fn gated_disk(replaces: usize) -> (TestDisk, Receiver<()>, SyncSender<()>) {
    let (entered, arrival) = sync_channel(1);
    let (release, permit) = sync_channel(1);
    let gate = ReplaceGate { entered, permit, remaining: replaces };
    (TestDisk { gate: Some(gate), ..TestDisk::default() }, arrival, release)
}

impl Disk for TestDisk {
    fn write_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        OsDisk.write_flushed(path, bytes)
    }

    fn replace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        if to.ends_with(STATE_FILE) {
            self.before_commit("the test stops the store between its write and its replace")?;
        }
        OsDisk.replace(from, to)
    }

    fn append_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.before_commit("the test stops the store before its log append")?;
        OsDisk.append_flushed(path, bytes)
    }
}

impl TestDisk {
    /// The point every commit passes just before it is durable: fail it, or wait at the gate.
    fn before_commit(&mut self, crash: &'static str) -> io::Result<()> {
        if self.crash.load(Ordering::Acquire) {
            return Err(io::Error::other(crash));
        }
        if let Some(gate) = &mut self.gate
            && gate.remaining > 0
        {
            gate.entered.try_send(()).map_err(io::Error::other)?;
            gate.permit.recv_timeout(LIMIT).map_err(io::Error::other)?;
            gate.remaining -= 1;
        }
        Ok(())
    }
}

/// A `TestHome` and the wifedive instance's data directory in it.
fn data_dir() -> (TestHome, PathBuf) {
    let th = TestHome::new();
    let dir = th.home.instance_data_dir("wifedive");
    fs::create_dir_all(&dir).unwrap();
    (th, dir)
}

fn history() -> HistoryKey {
    HistoryKey { id: "hist:1".into(), number: 82 }
}

/// The state a first-run call starts from.
fn start() -> StoreState {
    StoreState::starting(&first_run_state_snapshot(), history())
}

fn body(v: &Value) -> Arc<[u8]> {
    Arc::from(v.to_string().into_bytes())
}

fn state_file(dir: &Path) -> PathBuf {
    dir.join(STORE_DIR).join(STATE_FILE)
}

/// The revision in the file now, if it reads.
fn file_revision(dir: &Path) -> Option<u64> {
    saved_bytes(dir).and_then(|b| StoreState::decode(&b).ok()).map(|s| s.revision)
}

/// The saved state as the next open reads it: `state.json` with the update log folded in.
fn saved_bytes(dir: &Path) -> Option<Vec<u8>> {
    saved_state(dir).ok().flatten()
}

/// Three updates, as the real server writes them (`tasks`, `items`, `files`) and as the plan
/// names them (`upsert_tasks`).
fn updates() -> [Value; 3] {
    [
        json!({"update_id": "upd:1", "base_revision": REV, "next_task_id": 210, "origin_event_id": "evt:22",
            "tasks": [{"id": 209, "request": "Click at 400,300.", "source": "typed", "state": "active", "submission_id": "evt:22",
                "origin_item_id": "session#/window0/item000012"}],
            "items": [{"id": "session#/window0/item000012", "kind": "user_text", "task_ids": [209], "revision": 1, "ciphertext": CIPHER}],
            "files": [{"id": "file:1", "owner_task_id": 209, "revision": 1, "ciphertext": "Zm9v", "referenced_task_ids": [],
                "referenced_item_ids": ["session151/window0/item000018"]}],
            "delete_task_ids": [], "delete_file_ids": []}),
        json!({"update_id": "upd:2", "base_revision": REV + 1, "next_task_id": 211,
            "upsert_tasks": [{"id": 210, "request": "what is on the screen", "source": "spoken_summary", "state": "queued"}],
            "upsert_items": [{"id": "alias-item", "kind": "user_text", "revision": 1, "ciphertext": CIPHER}],
            "upsert_files": [{"id": "file:1", "owner_task_id": 209, "revision": 2, "ciphertext": "YmFy", "referenced_task_ids": [209],
                "referenced_item_ids": ["session151/window0/item000018", "session151/window0/item000026"]}],
            "delete_task_ids": [], "delete_file_ids": []}),
        json!({"update_id": "upd:3", "base_revision": REV + 2, "next_task_id": 211, "delete_task_ids": [209], "delete_file_ids": []}),
    ]
}

#[test]
fn every_store_field_survives_a_commit_and_a_reopen() {
    let (_th, dir) = data_dir();
    let (mut store, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Empty);
    store.begin(start());
    let u = updates();
    for (k, update) in (1..).zip(&u) {
        store.apply(Revision(REV + k), body(update)).unwrap();
        store.commit().unwrap();
    }
    let held = store.state().clone();
    drop(store);

    let (again, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Loaded);
    let s = again.on_disk().unwrap();
    assert!(s == &held, "the whole snapshot round-trips");
    assert_eq!((s.revision, s.next_task_id, s.last_update_id.as_deref()), (REV + 3, Some(211), Some("upd:3")));
    assert_eq!(s.origin_event_id.as_deref(), Some("evt:22"), "the update's origin_event_id");
    assert_eq!(s.history, Some(history()));
    assert_eq!(s.tasks, [u[1]["upsert_tasks"][0].clone()], "task 209 deleted; the spoken_summary task kept whole");
    assert_eq!(s.files, [u[1]["upsert_files"][0].clone()], "revision 2 of file:1 replaced revision 1, its referenced_item_ids kept");
    assert!(s.items == [u[0]["items"][0].clone(), u[1]["upsert_items"][0].clone()], "both items and their opaque ciphertext");
    let text = fs::read_to_string(state_file(&dir)).unwrap();
    assert!(text.starts_with(r#"{"history":"#) && text.contains(r#""version":1"#));
    assert!(text.contains(CIPHER));
}

#[test]
fn a_crash_between_the_write_and_the_replace_leaves_the_last_good_file() {
    let (_th, dir) = data_dir();
    let u = updates();
    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    store.begin(start());
    store.apply(Revision(REV + 1), body(&u[0])).unwrap();
    store.commit().unwrap();
    drop(store);
    let good = fs::read(state_file(&dir)).unwrap();

    // A call's first save writes the whole file; the crash comes between that write and its replace.
    let disk = TestDisk::default();
    let crash = Arc::clone(&disk.crash);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    store.begin(start());
    crash.store(true, Ordering::Release);
    store.apply(Revision(REV + 1), body(&u[1])).unwrap();
    assert_eq!(store.commit(), Err(StoreError::Unwritable));
    assert_eq!(fs::read(state_file(&dir)).unwrap(), good, "the last good revision");
    assert!(dir.join(STORE_DIR).join(TEMP_FILE).is_file(), "the new revision was written beside it");
    assert_eq!(store.apply(Revision(REV + 2), body(&u[2])), Err(StoreError::Unwritable), "nothing more is taken");
    drop(store);

    let (again, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(again.on_disk().map(|s| s.revision), Some(REV + 1));
    assert!(!dir.join(STORE_DIR).join(TEMP_FILE).exists(), "the crash's temp file is dropped");
}

#[test]
fn a_failed_append_ends_the_store_and_leaves_what_was_saved() {
    let (_th, dir) = data_dir();
    let disk = TestDisk::default();
    let crash = Arc::clone(&disk.crash);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    store.begin(start());
    let u = updates();
    store.apply(Revision(REV + 1), body(&u[0])).unwrap();
    store.commit().unwrap();
    store.apply(Revision(REV + 2), body(&u[1])).unwrap();
    store.commit().unwrap();
    let good = saved_bytes(&dir).unwrap();
    assert_eq!(file_revision(&dir), Some(REV + 2), "the second update is in the log, not yet in the file");

    crash.store(true, Ordering::Release);
    store.apply(Revision(REV + 3), body(&u[2])).unwrap();
    assert_eq!(store.commit(), Err(StoreError::Unwritable));
    assert_eq!(saved_bytes(&dir).unwrap(), good, "the failed update left nothing");
    assert_eq!(store.apply(Revision(REV + 4), body(&u[2])), Err(StoreError::Unwritable), "nothing more is taken");
    drop(store);

    let (again, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Loaded);
    assert_eq!(again.on_disk().map(|s| s.revision), Some(REV + 2));
}

#[test]
fn an_update_torn_by_a_crash_is_dropped_at_the_next_open_and_the_earlier_ones_are_kept() {
    let (_th, dir) = data_dir();
    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    store.begin(start());
    let u = updates();
    for (n, update) in u.iter().enumerate() {
        store.apply(Revision(REV + 1 + n as u64), body(update)).unwrap();
        store.commit().unwrap();
    }
    // What a crash now leaves: the file and the log, with the last record cut short.
    let crashed = dir.parent().unwrap().join("crashed");
    fs::create_dir_all(crashed.join(STORE_DIR)).unwrap();
    let log = fs::read(dir.join(STORE_DIR).join("state.log")).unwrap();
    fs::copy(state_file(&dir), crashed.join(STORE_DIR).join(STATE_FILE)).unwrap();
    fs::write(crashed.join(STORE_DIR).join("state.log"), &log[..log.len() - 12]).unwrap();
    drop(store);

    let (reopened, opened) = DiskStore::open(&crashed, OsDisk).unwrap();
    assert_eq!(opened, Opened::Loaded);
    let s = reopened.on_disk().unwrap();
    assert_eq!(s.revision, REV + 2, "the torn third update is dropped, the second kept");
    assert_eq!(s.last_update_id.as_deref(), Some("upd:2"));
    assert_eq!(s.tasks.len(), 2, "task 209 was not deleted: the update that deletes it was the torn one");
    assert!(s.items.contains(&u[1]["upsert_items"][0]), "the update before the torn one is kept");
}

#[test]
fn an_unreadable_file_is_kept_aside_and_the_call_starts_fresh_with_a_notice() {
    let (_th, dir) = data_dir();
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    fs::write(state_file(&dir), b"{not json").unwrap();
    let profile = portos_skydive_transport::Profile::macos_recorded().unwrap();
    let (_, call) = for_call(&dir, &profile, 7).unwrap();
    assert_eq!(call.notice, Some(StoreNotice::Unreadable));
    assert_eq!(call.notice.map(StoreNotice::code), Some(STORE_UNREADABLE));
    assert_eq!(fs::read(dir.join(STORE_DIR).join("state.json.unreadable-1")).unwrap(), b"{not json", "kept as it was");
    assert!(!state_file(&dir).exists(), "nothing is written before the session is accepted");
    drop(call);

    // Another version is unreadable too, and is kept beside the first.
    fs::write(state_file(&dir), br#"{"version":2,"revision":5,"tasks":[],"files":[],"items":[]}"#).unwrap();
    let (store, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Unreadable(dir.join(STORE_DIR).join("state.json.unreadable-2")));
    assert_eq!(store.on_disk(), None);
    drop(store);
    // A readable file is no notice.
    fs::write(state_file(&dir), start().encode()).unwrap();
    assert_eq!(for_call(&dir, &profile, 7).unwrap().1.notice, None);
}

#[test]
fn an_unusable_store_folder_refuses_to_save() {
    let (_th, dir) = data_dir();
    fs::write(dir.join(STORE_DIR), b"existing file").unwrap();
    let profile = portos_skydive_transport::Profile::macos_recorded().unwrap();
    let (_, mut call) = for_call(&dir, &profile, 7).unwrap();
    assert_eq!(call.notice, None);
    assert_eq!(call.store.apply(Revision(REV + 1), body(&json!({}))), Err(StoreError::Unwritable));
    assert!(fs::read(dir.join(STORE_DIR)).unwrap() == b"existing file");
}

#[test]
fn an_oversized_valid_file_is_quarantined() {
    let (_th, dir) = data_dir();
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    let mut bytes = start().encode();
    bytes.resize(STORE_BYTES, b' ');
    fs::write(state_file(&dir), &bytes).unwrap();
    let (store, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!(opened, Opened::Loaded);
    drop(store);

    bytes.push(b' ');
    fs::write(state_file(&dir), &bytes).unwrap();
    let (store, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    let saved = dir.join(STORE_DIR).join("state.json.unreadable-1");
    assert_eq!(opened, Opened::Unreadable(saved.clone()));
    assert!(store.on_disk().is_none());
    assert!(!state_file(&dir).exists());
    assert_eq!(fs::metadata(saved).unwrap().len(), STORE_BYTES as u64 + 1);
}

#[test]
fn a_failed_continuation_replace_leaves_the_last_state_in_place() {
    let (_th, dir) = data_dir();
    let previous = dir.join(STORE_DIR).join(PREVIOUS_FILE);
    let put = |store: &mut dyn Store, revision| {
        store.apply(Revision(revision), body(&json!({}))).unwrap();
        store.commit()
    };
    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    store.begin(start());
    put(&mut store, REV + 1).unwrap();
    drop(store);

    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    assert!(!previous.exists());
    put(&mut store, REV + 2).unwrap();
    put(&mut store, REV + 3).unwrap();
    assert!(!previous.exists());
    drop(store); // The log is folded into the file now.
    let second = fs::read(state_file(&dir)).unwrap();

    let disk = TestDisk { crash: Arc::new(AtomicBool::new(true)), ..TestDisk::default() };
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    assert_eq!(put(&mut store, REV + 4), Err(StoreError::Unwritable));
    assert!(fs::read(state_file(&dir)).unwrap() == second);
    assert_eq!(saved_bytes(&dir).unwrap(), second);
}

fn lane<S: Store>(store: S) -> (StoreLane<S>, StoreSink, Rings) {
    let clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
    let (tx, rings) = Rings::new(&clock);
    let deps = StoreDeps { store_ring: tx.store, assemblies: Assemblies::new(), pool: FramePool::new() };
    let (lane, sink) = StoreLane::spawn_with(deps, store).unwrap();
    (lane, sink, rings)
}

fn put(sink: &mut StoreSink, revision: u64, body: &str) {
    let held = JobRef::Text { at: TextAt::Held(TextRef(0)), span: TextSpan::new(0, 0) };
    let effect = Effect::StorePut { revision: Revision(revision), update: held };
    sink.send(Emitted::Body { effect, body }).unwrap();
}

#[test]
fn shutdown_drains_queued_puts_and_honors_a_refusal_after_the_reply_ring_is_gone() {
    for (second, expected) in [("{}", REV + 3), ("[]", REV + 1)] {
        let (_th, dir) = data_dir();
        let (disk, entered, release) = gated_disk(1);
        let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
        store.begin(start());
        let (lane, mut sink, rings) = lane(store);
        put(&mut sink, REV + 1, "{}");
        entered.recv_timeout(LIMIT).unwrap();
        put(&mut sink, REV + 2, second);
        put(&mut sink, REV + 3, "{}");
        drop(sink);
        drop(rings);
        release.try_send(()).unwrap();
        drop(lane.join(LIMIT).unwrap());
        assert_eq!(file_revision(&dir), Some(expected));
    }
}

/// Waits for `want` answers on the store ring.
fn answers(ring: &mut RingRx<InputKind>, want: usize) -> Vec<InputKind> {
    let end = Instant::now() + LIMIT;
    let mut got = Vec::new();
    while got.len() < want {
        assert!(Instant::now() < end, "answers before the deadline: {got:?}");
        match ring.try_next() {
            Some(s) => got.push(s.item),
            None => std::thread::yield_now(),
        }
    }
    got
}

#[test]
fn the_cap_refuses_with_store_failed_and_keeps_the_file() {
    let (_th, dir) = data_dir();
    let (disk, entered, release) = gated_disk(1);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    // A store near its cap: one item that leaves room for one more update of 60,000 bytes.
    let mut near = start();
    near.items.push(json!({"id": "big", "created": 1, "ciphertext": "x".repeat(STORE_BYTES - 100_000)}));
    store.begin(near);
    let item = |id: &str, base: u64| {
        json!({"update_id": id, "base_revision": base, "items": [{"id": id, "created": 2, "ciphertext": "y".repeat(60_000)}]}).to_string()
    };

    let (lane, mut sink, mut rings) = lane(store);
    put(&mut sink, REV + 1, &item("fits", REV));
    entered.recv_timeout(LIMIT).unwrap();
    put(&mut sink, REV + 2, &item("over", REV + 1));
    let effect = Effect::Snapshot { origin_revision: Revision(REV + 1), page: 0, legacy: false };
    sink.send(Emitted::Effect { effect, arena: BumpArena::<1>::new().read() }).unwrap();
    put(&mut sink, REV + 3, r#"{"update_id":"would-fit"}"#);
    release.try_send(()).unwrap();
    drop(release);
    let got = answers(&mut rings.store, 4);
    drop(sink);
    let store = lane.join(LIMIT).unwrap();
    // The puts are answered in order; the snapshot's (empty: the store has failed) comes from the
    // encoder thread, before or after the last put's.
    let want = Revision(REV + 1);
    assert!(
        matches!(
            got[..],
            [InputKind::StoreCommitted(r), InputKind::StoreFailed, InputKind::HistoryFrames(f), InputKind::StoreFailed]
                | [InputKind::StoreCommitted(r), InputKind::StoreFailed, InputKind::StoreFailed, InputKind::HistoryFrames(f)]
                if r == want && f.count == 0
        ),
        "{got:?}"
    );
    assert_eq!(store.state().revision, REV + 1, "nothing of the refused update is kept");
    assert_eq!(file_revision(&dir), Some(REV + 1));
    assert!(fs::metadata(state_file(&dir)).unwrap().len() <= STORE_BYTES as u64);
}

/// A disk whose every flush takes `FLUSH`, as the slowest commits in recorded calls did (60 to
/// 316 ms), counting them.
struct SlowDisk {
    flushes: Arc<AtomicUsize>,
}

/// How long a [`SlowDisk`] flush takes: the injected fault, not a wait for state.
const FLUSH: Duration = Duration::from_millis(100);

impl Disk for SlowDisk {
    fn write_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.flushes.fetch_add(1, Ordering::AcqRel);
        std::thread::sleep(FLUSH);
        OsDisk.write_flushed(path, bytes)
    }

    fn replace(&mut self, from: &Path, to: &Path) -> io::Result<()> {
        OsDisk.replace(from, to)
    }

    fn append_flushed(&mut self, path: &Path, bytes: &[u8]) -> io::Result<()> {
        self.flushes.fetch_add(1, Ordering::AcqRel);
        std::thread::sleep(FLUSH);
        OsDisk.append_flushed(path, bytes)
    }
}

/// The next answer on the store ring, before the deadline.
fn next_answer(ring: &mut RingRx<InputKind>, end: Instant) -> InputKind {
    loop {
        assert!(Instant::now() < end, "an answer before the deadline");
        match ring.try_next() {
            Some(s) => return s.item,
            None => std::thread::yield_now(),
        }
    }
}

fn update_body(n: u64) -> String {
    json!({"update_id": format!("upd:{n}"), "base_revision": REV + n - 1}).to_string()
}

#[test]
fn forty_updates_on_a_slow_disk_are_committed_in_a_few_groups_and_acknowledged_in_order() {
    const UPDATES: u64 = 40;
    // The core accepts at most this many updates it has not acknowledged (`memory::ACKS`); the
    // server here sends the next update the moment the core would accept it.
    let window = ACKS as u64;
    let (_th, dir) = data_dir();
    let flushes = Arc::new(AtomicUsize::new(0));
    let (mut store, _) = DiskStore::open(&dir, SlowDisk { flushes: Arc::clone(&flushes) }).unwrap();
    store.begin(start());
    let (lane, mut sink, mut rings) = lane(store);
    let stats = lane.stats();
    let end = Instant::now() + LIMIT;
    let (mut sent, mut acked) = (0, 0);
    while acked < UPDATES {
        while sent < UPDATES && sent - acked < window {
            sent += 1;
            // `put` unwraps the sink's answer: a refusal there is `RingFull(Store)`, CLIENT_OVERLOADED.
            put(&mut sink, REV + sent, &update_body(sent));
        }
        let answer = next_answer(&mut rings.store, end);
        acked += 1;
        assert!(matches!(answer, InputKind::StoreCommitted(r) if r == Revision(REV + acked)), "update {acked}: {answer:?}");
        assert!(stats.committed.load(Ordering::Acquire) >= acked, "I6: counted before it is answered");
    }
    // One commit for the first update, then the ones queued during each commit in the next: at
    // most about two commits per window of 16, against one per update before.
    let groups = flushes.load(Ordering::Acquire);
    println!("{UPDATES} updates in {groups} commits");
    assert!(groups <= 8, "{groups} commits for {UPDATES} updates");
    assert_eq!(stats.commits.load(Ordering::Acquire), groups as u64);
    assert_eq!(stats.committed.load(Ordering::Acquire), UPDATES);
    drop(sink);
    drop(lane.join(LIMIT).unwrap());
    assert_eq!(file_revision(&dir), Some(REV + UPDATES));
}

#[test]
fn a_refused_put_in_a_group_commits_and_answers_the_puts_before_it_first() {
    let (_th, dir) = data_dir();
    let (disk, entered, release) = gated_disk(1);
    let (mut store, _) = DiskStore::open(&dir, disk).unwrap();
    store.begin(start());
    let (lane, mut sink, mut rings) = lane(store);
    put(&mut sink, REV + 1, "{}");
    entered.recv_timeout(LIMIT).unwrap();
    // Queued behind the first commit: one group of 2, 3 (not an object: refused) and 4.
    put(&mut sink, REV + 2, "{}");
    put(&mut sink, REV + 3, "[]");
    put(&mut sink, REV + 4, "{}");
    release.try_send(()).unwrap();
    let got = answers(&mut rings.store, 4);
    assert!(
        matches!(
            got[..],
            [InputKind::StoreCommitted(a), InputKind::StoreCommitted(b), InputKind::StoreFailed, InputKind::StoreFailed]
                if (a.0, b.0) == (REV + 1, REV + 2)
        ),
        "{got:?}"
    );
    drop(sink);
    drop(lane.join(LIMIT).unwrap());
    assert_eq!(file_revision(&dir), Some(REV + 2));
}

/// A store in memory whose snapshot pages are built only once the test lets them: an encode that
/// takes as long as the test wants.
struct HeldPages {
    inner: MemStore,
    /// Taken by the first snapshot: its pages wait for the test's release.
    gate: std::sync::Mutex<Option<Receiver<()>>>,
}

impl Store for HeldPages {
    fn apply(&mut self, revision: Revision, body: Arc<[u8]>) -> Result<(), StoreError> {
        self.inner.apply(revision, body)
    }

    fn commit(&mut self) -> Result<(), StoreError> {
        self.inner.commit()
    }

    fn pages(&self, origin: Revision) -> Option<Vec<Vec<u8>>> {
        self.inner.pages(origin)
    }

    fn page_source(&self, origin: Revision) -> Option<PageSource> {
        let build = self.inner.page_source(origin)?;
        let held = self.gate.lock().unwrap().take();
        Some(Box::new(move || {
            if let Some(held) = held {
                held.recv_timeout(LIMIT).unwrap();
            }
            build()
        }))
    }
}

#[test]
fn a_snapshot_being_encoded_does_not_hold_up_the_puts_after_it() {
    let (release, gate) = sync_channel(1);
    let store = HeldPages { inner: MemStore::new(), gate: std::sync::Mutex::new(Some(gate)) };
    let (lane, mut sink, mut rings) = lane(store);
    let stats = lane.stats();
    let end = Instant::now() + LIMIT;
    put(&mut sink, REV + 1, r#"{"update_id":"upd:1"}"#);
    assert!(matches!(next_answer(&mut rings.store, end), InputKind::StoreCommitted(r) if r.0 == REV + 1));
    let effect = Effect::Snapshot { origin_revision: Revision(REV + 1), page: 0, legacy: false };
    sink.send(Emitted::Effect { effect, arena: BumpArena::<1>::new().read() }).unwrap();
    for n in 2..=6 {
        put(&mut sink, REV + n, &format!(r#"{{"update_id":"upd:{n}"}}"#));
    }
    // Every put after the snapshot is committed and answered while its pages are still unbuilt.
    for n in 2..=6 {
        let answer = next_answer(&mut rings.store, end);
        assert!(matches!(answer, InputKind::StoreCommitted(r) if r.0 == REV + n), "put {n}: {answer:?}");
    }
    assert_eq!(stats.snapshots.load(Ordering::Acquire), 0, "the snapshot is still being built");
    release.send(()).unwrap();
    let answer = next_answer(&mut rings.store, end);
    assert!(matches!(answer, InputKind::HistoryFrames(f) if f.count > 0), "{answer:?}");
    assert_eq!((stats.snapshots.load(Ordering::Acquire), stats.history_failed.load(Ordering::Acquire)), (1, 0));
    drop(sink);
    let store = lane.join(LIMIT).unwrap();
    assert_eq!(store.inner.revisions().len(), 6);
}

#[test]
fn delete_my_data_removes_the_store_and_nothing_else() {
    let (_th, dir) = data_dir();
    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    store.begin(start());
    store.apply(Revision(REV + 1), body(&updates()[0])).unwrap();
    store.commit().unwrap();
    drop(store);
    for name in ["state.json.unreadable-1", TEMP_FILE, PREVIOUS_FILE] {
        fs::write(dir.join(STORE_DIR).join(name), b"x").unwrap();
    }
    // The held-input file and the droid's window list are safety state, not the store (Open question 14).
    fs::write(dir.join("skydive-held.json"), b"{}").unwrap();
    fs::write(dir.join("skydive-own.json"), b"{}").unwrap();

    delete_store(&dir).unwrap();
    assert!(!dir.join(STORE_DIR).exists());
    assert!(dir.join("skydive-held.json").is_file() && dir.join("skydive-own.json").is_file());
    delete_store(&dir).unwrap();
    let (store, opened) = DiskStore::open(&dir, OsDisk).unwrap();
    assert_eq!((opened, store.on_disk()), (Opened::Empty, None), "the next call starts as a first run");
}
