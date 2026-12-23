use portos_skydive_core::ids::Revision;
use portos_skydive_session::edge::store::{DiskStore, OsDisk, Store};
use serde_json::Value;

use super::{body, data_dir, start};

#[path = "../../../portos-skydive-core/tests/support/private_goldens.rs"]
mod private_goldens;

/// A private recording: the test skips with one line when the private goldens are absent.
const TRACE: &str = "model-tools/recordings/model-fs-tools-153/client-trace.jsonl";

#[test]
fn recorded_memory_updates_round_trip_through_the_disk_store() {
    let Some(trace) = private_goldens::read(TRACE) else { return };
    let (_th, dir) = data_dir();
    let (mut store, _) = DiskStore::open(&dir, OsDisk).unwrap();
    let mut initial = start();
    initial.revision = 11_144;
    store.begin(initial);
    let mut revision = 11_144;
    let mut last_item = Value::Null;
    let mut files = Vec::new();
    for event in trace.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()) {
        if event["signal"] != "client_in" || event["type"] != "memory.update" {
            continue;
        }
        let update = &event["data"]["update"];
        assert_eq!(update["base_revision"], revision);
        revision += 1;
        store.apply(Revision(revision), body(update)).unwrap();
        store.commit().unwrap();
        if let Some(item) = update["items"].as_array().and_then(|items| items.last()) {
            last_item = item.clone();
        }
        if let Some(upserts) = update["files"].as_array() {
            files.extend_from_slice(upserts);
        }
    }
    drop(store);

    let (again, _) = DiskStore::open(&dir, OsDisk).unwrap();
    let state = again.on_disk().unwrap();
    assert_eq!(state.revision, 11_432);
    assert_eq!(state.tasks.len(), 2);
    assert!(state.tasks.iter().any(|task| task["id"] == 209 && task["state"] == "done"));
    assert!(state.tasks.iter().any(|task| task["id"] == 210 && task["source"] == "spoken_summary" && task["state"] == "active"));
    assert_eq!(state.items.len(), 296);
    assert!(state.items.last() == Some(&last_item), "the last recorded item was kept verbatim");
    // This trace records two distinct files, both at revision 1. The synthetic aliases test
    // covers replacement at the same ID and the referenced_item_ids field.
    assert_eq!(state.files.len(), 2);
    assert!(state.files == files, "both recorded files were kept verbatim");
    assert!(state.files.iter().all(|file| file["revision"] == 1));
}
