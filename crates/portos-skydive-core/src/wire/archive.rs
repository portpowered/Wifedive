//! The history archive a store builds from the updates it holds (the driver's `MemStore`, the sim's
//! `FakeStore` and tests). Runs off the loop and allocates.
//!
//! Page 0 holds tasks by descending id, page 1 files in the supplied order.
//! Only for the opening revision does the disk store exclude inline records before calling
//! [`state_pages`]. Pages 2+ follow the native archive query (`created DESC, id DESC`),
//! sorted before splitting at [`PAGE_SPLIT`] raw bytes.

use std::cmp::Ordering;

use serde_json::Value;

/// A raw items page is cut before it would pass this many bytes (the reference's 262,144).
pub const PAGE_SPLIT: usize = skydive_protocol::webrtc::HISTORY_FRAME_PAGE_SPLIT_BYTES;

/// The raw JSON pages after applying `updates` (update objects, in commit order) to an empty store.
/// A body that is not a JSON object is skipped.
#[must_use]
pub fn archive_pages<'a>(updates: impl IntoIterator<Item = &'a [u8]>) -> Vec<Vec<u8>> {
    let (mut tasks, mut files, mut items) = (Vec::new(), Vec::new(), Vec::new());
    for body in updates {
        let Ok(Value::Object(u)) = serde_json::from_slice::<Value>(body) else { continue };
        apply(&mut tasks, u.get("tasks").or_else(|| u.get("upsert_tasks")), u.get("delete_task_ids"));
        apply(&mut files, u.get("files").or_else(|| u.get("upsert_files")), u.get("delete_file_ids"));
        apply(&mut items, u.get("items").or_else(|| u.get("upsert_items")), u.get("delete_item_ids"));
    }
    state_pages(&tasks, &files, &items)
}

/// The same page layout built directly from materialized store lists.
#[must_use]
pub fn state_pages(tasks: &[Value], files: &[Value], items: &[Value]) -> Vec<Vec<u8>> {
    let mut tasks: Vec<_> = tasks.iter().collect();
    let mut items: Vec<_> = items.iter().collect();
    tasks.sort_by(|a, b| id_order(b, a));
    items.sort_by(|a, b| created(b).total_cmp(&created(a)).then_with(|| id_order(b, a)));
    let mut pages = vec![array(&tasks), array(files)];
    pages.extend(split(&items));
    pages
}

/// Upserts replace the entry with the same `id` and move it to the end; deletes remove by `id`.
fn apply(list: &mut Vec<Value>, upserts: Option<&Value>, deletes: Option<&Value>) {
    for v in upserts.and_then(Value::as_array).into_iter().flatten() {
        let Some(id) = v.get("id").filter(|id| !id.is_null()) else { continue };
        list.retain(|x| x.get("id") != Some(id));
        list.push(v.clone());
    }
    for id in deletes.and_then(Value::as_array).into_iter().flatten() {
        list.retain(|x| x.get("id") != Some(id));
    }
}

fn id_order(a: &Value, b: &Value) -> Ordering {
    let key = |v: &Value| {
        let id = v.get("id");
        (id.and_then(Value::as_u64), id.and_then(Value::as_str).map(str::to_owned))
    };
    key(a).cmp(&key(b))
}

fn created(v: &Value) -> f64 {
    v.get("created").and_then(Value::as_f64).unwrap_or(0.0)
}

fn array<T: serde::Serialize>(list: &[T]) -> Vec<u8> {
    serde_json::to_vec(list).unwrap_or_else(|_| b"[]".to_vec())
}

/// Items in pages of at most [`PAGE_SPLIT`] raw bytes (an item larger than that gets a page alone).
fn split(items: &[&Value]) -> Vec<Vec<u8>> {
    let mut pages = Vec::new();
    let mut cur = Vec::new();
    let mut size = 2usize;
    for &it in items {
        let len = serde_json::to_vec(it).map_or(0, |b| b.len());
        let add = len.saturating_add(usize::from(!cur.is_empty()));
        if !cur.is_empty() && size.saturating_add(add) > PAGE_SPLIT {
            pages.push(array(&cur));
            cur.clear();
            size = 2usize.saturating_add(len);
        } else {
            size = size.saturating_add(add);
        }
        cur.push(it);
    }
    if !cur.is_empty() {
        pages.push(array(&cur));
    }
    pages
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;

    #[test]
    fn tasks_files_then_items_newest_first_with_upserts_and_deletes() {
        let a = br#"{"tasks":[{"id":3},{"id":7}],"files":[{"id":"f1"},{"id":"f2"}],
            "items":[{"id":"b","created":2},{"id":"a","created":2},{"id":"z","created":1}]}"#;
        let b = br#"{"delete_task_ids":[3],"upsert_tasks":[{"id":5}],"upsert_files":[{"id":"f1","v":2}],
            "delete_item_ids":["z"]}"#;
        let pages = archive_pages([&a[..], &b[..], b"not json"]);
        assert_eq!(pages.len(), 3);
        assert_eq!(pages[0], br#"[{"id":7},{"id":5}]"#);
        assert_eq!(pages[1], br#"[{"id":"f2"},{"id":"f1","v":2}]"#);
        assert_eq!(pages[2], br#"[{"created":2,"id":"b"},{"created":2,"id":"a"}]"#);
    }

    #[test]
    fn an_empty_store_has_the_two_fixed_pages_and_items_split_at_the_limit() {
        assert_eq!(archive_pages([]), vec![b"[]".to_vec(), b"[]".to_vec()]);
        let big = "x".repeat(100_000);
        let body = format!(r#"{{"upsert_items":[{{"id":"1","p":"{big}"}},{{"id":"2","p":"{big}"}},{{"id":"3","p":"{big}"}}]}}"#);
        let pages = archive_pages([body.as_bytes()]);
        assert_eq!(pages.len(), 4, "two items fit 256 KiB, the third starts page 3");
        assert!(pages.iter().all(|p| p.len() <= PAGE_SPLIT));
    }
}
