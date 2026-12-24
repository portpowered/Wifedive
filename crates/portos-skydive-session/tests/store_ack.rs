//! A memory update's commit stays fast however large the saved history is.
//!
//! Live (2026-12-17): the server ended calls with "Invalid session stream." when each
//! acknowledgement waited for a rewrite of a 6 MB store (200 to 450 ms an update), and kept the same
//! call open when the acknowledgements came at once. A commit appends the update to the log; this
//! checks that the saved history is never rewritten, and measures apply plus commit with a history the
//! size of the reference's own (about 14,600 items), against what one flush costs on the same disk.
#![allow(clippy::unwrap_used, clippy::indexing_slicing)]

use std::fs;
use std::io::Write;
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use portos_skydive_core::ids::Revision;
use portos_skydive_session::edge::store::disk::{STATE_FILE, STORE_DIR, saved_state};
use portos_skydive_session::edge::store::format::{HistoryKey, StoreState};
use portos_skydive_session::edge::store::history::for_call;
use portos_skydive_transport::profile::{Profile, first_run_state_snapshot};
use portos_testkit::TestHome;
use serde_json::json;

/// The reference's Mac history: 14,632 items, about 6.3 MB of pages.
const ITEMS: usize = 14_632;
const UPDATES: u64 = 40;
/// Well under the 200 ms a whole-file rewrite took. A commit also gets [`FLUSHES`] times what a small
/// append and flush takes on the same disk at the same time: a busy test machine's can pass 80 ms.
const MEDIAN_BUDGET: Duration = Duration::from_millis(40);
const FLUSHES: u32 = 4;

fn median(mut took: Vec<Duration>) -> Duration {
    took.sort();
    took[took.len() / 2]
}

fn now() -> f64 {
    SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs_f64()
}

fn large_store() -> StoreState {
    let history = HistoryKey { id: "6F1B2C9E-0000-4000-8000-000000000001".into(), number: 2 };
    let mut state = StoreState::starting(&first_run_state_snapshot(), history);
    let created = now() - 3600.0;
    state.items = (0..ITEMS)
        .map(|n| json!({"id": format!("item-{n}"), "kind": "user_text", "created": created, "ciphertext": "x".repeat(380)}))
        .collect();
    state
}

fn update(n: u64) -> Arc<[u8]> {
    let body = json!({
        "update_id": format!("upd-{n}"), "next_task_id": 1, "delete_task_ids": [], "delete_file_ids": [],
        "upsert_files": [], "upsert_items": [{"id": format!("new-{n}"), "kind": "assistant_text", "created": now(), "ciphertext": "y".repeat(200)}],
    });
    Arc::from(body.to_string().into_bytes())
}

#[test]
fn acknowledging_an_update_does_not_rewrite_a_large_store() {
    let home = TestHome::new();
    let dir = home.path().join("large");
    fs::create_dir_all(dir.join(STORE_DIR)).unwrap();
    let state = large_store();
    let size = state.encode().len();
    assert!(size > 5_000_000, "a store the reference's size ({size} bytes)");
    fs::write(dir.join(STORE_DIR).join(STATE_FILE), state.encode()).unwrap();

    let profile = Profile::macos_recorded().unwrap();
    let (init, mut start) = for_call(&dir, &profile, 1).unwrap();
    assert_eq!(init.history.remaining_items, ITEMS as u64);
    start.store.session_opened().unwrap();

    // A rewrite replaces the state file with a new one, so its time would change.
    let written = || fs::metadata(dir.join(STORE_DIR).join(STATE_FILE)).unwrap().modified().unwrap();
    let before = written();
    let mut probe = fs::File::create(home.path().join("probe")).unwrap();
    let (mut took, mut flushes) = (Vec::new(), Vec::new());
    for n in 1..=UPDATES {
        let body = update(n);
        let at = Instant::now();
        start.store.apply(Revision(n), body).unwrap();
        start.store.commit().unwrap();
        took.push(at.elapsed());
        let at = Instant::now();
        probe.write_all(&[b'z'; 512]).unwrap();
        probe.sync_data().unwrap();
        flushes.push(at.elapsed());
    }
    assert_eq!(written(), before, "an acknowledgement rewrote the {size}-byte store");
    let (commit, flush) = (median(took), median(flushes));
    println!("apply+commit over {UPDATES} updates on a {size}-byte store: median {commit:?}; one flush {flush:?}");
    let budget = MEDIAN_BUDGET + flush * FLUSHES;
    assert!(commit <= budget, "median apply+commit {commit:?} on a {size}-byte store, over {budget:?} (one flush {flush:?})");

    // Every acknowledged update is durable: the next reader sees them all.
    drop(start);
    let saved = StoreState::decode(&saved_state(&dir).unwrap().unwrap()).unwrap();
    assert_eq!(saved.revision, UPDATES);
    assert_eq!(saved.items.len(), ITEMS + usize::try_from(UPDATES).unwrap());
}
