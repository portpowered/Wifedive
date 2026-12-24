//! The store's file, `state.json` (plan W14, §8.5 "M4 store"): versioned JSON, because the session's
//! `state_snapshot` is JSON anyway.
//!
//! ```json
//! {"version": 1, "revision": 11155, "next_task_id": 210, "last_update_id": "upd:11",
//!  "origin_event_id": "evt:22", "history": {"id": "…", "number": 82},
//!  "tasks": [...], "files": [...], "items": [...]}
//! ```
//!
//! Tasks, files and items are kept in their wire form, exactly as the server wrote them: every field
//! survives (`referenced_item_ids`, `referenced_task_ids`, a task's `source: "spoken_summary"`, an
//! item's ciphertext, which is opaque bytes here and never read or logged). An upsert replaces the
//! entry with the same `id` (a file's next revision replaces its last one) and moves it to the end,
//! as the history archive does (`portos_skydive_core::wire::archive`). `origin_event_id` is the
//! update's own field (the event that caused it), kept from the last update that carried one.
//!
//! An update names its upserts `tasks`, `files` and `items` (what the real server sends) or
//! `upsert_tasks`, `upsert_files` and `upsert_items` (the windows plan's names, which the fixtures
//! use); both are read. Its deletes are `delete_task_ids`, `delete_file_ids` and `delete_item_ids`.

use std::collections::{BTreeMap, BTreeSet};

use portos_skydive_core::wire::archive::state_pages;
use serde_json::{Map, Value, json};

/// The file format this version writes and reads; a file of any other version is unreadable.
pub const FORMAT_VERSION: u64 = 1;

/// The conversation the state belongs to (`session.history`): its id, and the number of the
/// session that last wrote it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HistoryKey {
    pub id: String,
    pub number: u64,
}

/// What the store holds: the memory at `revision`, and the conversation it belongs to.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoreState {
    /// The revision of the last update applied (the snapshot's revision before any).
    pub revision: u64,
    pub next_task_id: Option<u64>,
    pub last_update_id: Option<String>,
    /// The `origin_event_id` of the last update that carried one.
    pub origin_event_id: Option<String>,
    pub history: Option<HistoryKey>,
    pub tasks: Vec<Value>,
    pub files: Vec<Value>,
    pub items: Vec<Value>,
    pub deferred_files: Vec<Value>,
    pub deferred_tasks: Option<Value>,
}

/// An update body that is not a JSON object: nothing of it is applied.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Malformed;

/// A file this version cannot read: not JSON, not an object, another version, or a field missing.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Unreadable;

/// The three lists by their keys: the upsert keys (wire and plan names) and the delete key.
const LISTS: [(&str, &str, &str); 3] = [
    ("tasks", "upsert_tasks", "delete_task_ids"),
    ("files", "upsert_files", "delete_file_ids"),
    ("items", "upsert_items", "delete_item_ids"),
];

impl StoreState {
    /// The state a session starts from: the `state_snapshot` it sends (`revision`, `next_task_id`,
    /// `last_update_id`, `tasks`, `files`) and its `history`.
    #[must_use]
    pub fn starting(snapshot: &Value, history: HistoryKey) -> Self {
        let list = |k: &str| snapshot.get(k).and_then(Value::as_array).cloned().unwrap_or_default();
        Self {
            revision: snapshot.get("revision").and_then(Value::as_u64).unwrap_or_default(),
            next_task_id: snapshot.get("next_task_id").and_then(Value::as_u64),
            last_update_id: snapshot.get("last_update_id").and_then(Value::as_str).map(str::to_owned),
            origin_event_id: None,
            history: Some(history),
            tasks: list("tasks"),
            files: list("files"),
            items: list("items"),
            deferred_files: list("deferred_files"),
            deferred_tasks: snapshot.get("deferred_tasks").cloned(),
        }
    }

    /// The next session's history, as the reference allocates it for every normal call: a fresh
    /// uppercase UUID, numbered one past the last session's (`resume` stays false).
    #[must_use]
    pub fn next_history(&self) -> Option<HistoryKey> {
        let history = self.history.as_ref()?;
        Some(HistoryKey { id: uuid::Uuid::new_v4().to_string().to_uppercase(), number: history.number.checked_add(1)? })
    }

    fn list_mut(&mut self, key: &str) -> &mut Vec<Value> {
        match key {
            "tasks" => &mut self.tasks,
            "files" => &mut self.files,
            _ => &mut self.items,
        }
    }

    /// Applies update object `body` as `revision`.
    ///
    /// # Errors
    /// [`Malformed`] when `body` is not a JSON object; nothing changes then.
    pub fn apply(&mut self, revision: u64, body: &[u8]) -> Result<(), Malformed> {
        let Ok(Value::Object(mut u)) = serde_json::from_slice::<Value>(body) else { return Err(Malformed) };
        self.revision = revision;
        if let Some(id) = u.get("update_id").and_then(Value::as_str) {
            self.last_update_id = Some(id.to_owned());
        }
        if let Some(n) = u.get("next_task_id").and_then(Value::as_u64) {
            self.next_task_id = Some(n);
        }
        if let Some(e) = u.get("origin_event_id").and_then(Value::as_str) {
            self.origin_event_id = Some(e.to_owned());
        }
        if let Some(Value::Array(files)) = u.remove("deferred_files") {
            self.deferred_files = files;
        }
        if let Some(tasks) = u.remove("deferred_tasks") {
            self.deferred_tasks = (!tasks.is_null()).then_some(tasks);
        }
        for (wire, plan, delete) in LISTS {
            let upserts = u.remove(wire).or_else(|| u.remove(plan));
            upsert(self.list_mut(wire), upserts, u.get(delete));
        }
        Ok(())
    }

    /// The file's bytes. Written piece by piece, so the lists are not copied.
    #[must_use]
    pub fn encode(&self) -> Vec<u8> {
        let mut head = Map::new();
        head.insert("version".into(), json!(FORMAT_VERSION));
        head.insert("revision".into(), json!(self.revision));
        head.insert("next_task_id".into(), json!(self.next_task_id));
        head.insert("last_update_id".into(), json!(self.last_update_id));
        head.insert("origin_event_id".into(), json!(self.origin_event_id));
        let history = self.history.as_ref().map(|h| json!({"id": h.id, "number": h.number}));
        head.insert("history".into(), history.unwrap_or(Value::Null));
        if let Some(tasks) = &self.deferred_tasks {
            head.insert("deferred_tasks".into(), tasks.clone());
        }
        let mut out = Value::Object(head).to_string().into_bytes();
        out.pop(); // the closing brace: the lists follow
        for (key, list) in
            [("tasks", &self.tasks), ("files", &self.files), ("items", &self.items), ("deferred_files", &self.deferred_files)]
        {
            out.extend_from_slice(format!(",\"{key}\":").as_bytes());
            push_list(&mut out, list);
        }
        out.push(b'}');
        out
    }

    /// The state in file `bytes`.
    ///
    /// # Errors
    /// [`Unreadable`]: not a JSON object of [`FORMAT_VERSION`] with its revision and three lists.
    pub fn decode(bytes: &[u8]) -> Result<Self, Unreadable> {
        let Ok(Value::Object(mut m)) = serde_json::from_slice::<Value>(bytes) else { return Err(Unreadable) };
        if m.get("version").and_then(Value::as_u64) != Some(FORMAT_VERSION) {
            return Err(Unreadable);
        }
        let mut list = |k: &str| match m.remove(k) {
            Some(Value::Array(a)) => Ok(a),
            _ => Err(Unreadable),
        };
        let (tasks, files, items) = (list("tasks")?, list("files")?, list("items")?);
        let deferred_files = match m.remove("deferred_files") {
            Some(Value::Array(files)) => files,
            _ => Vec::new(),
        };
        let text = |v: Option<&Value>| v.and_then(Value::as_str).map(str::to_owned);
        let history = m.get("history").filter(|h| !h.is_null());
        let history = match history.map(|h| (text(h.get("id")), h.get("number").and_then(Value::as_u64))) {
            None => None,
            Some((Some(id), Some(number))) => Some(HistoryKey { id, number }),
            Some(_) => return Err(Unreadable),
        };
        Ok(Self {
            revision: m.get("revision").and_then(Value::as_u64).ok_or(Unreadable)?,
            next_task_id: m.get("next_task_id").and_then(Value::as_u64),
            last_update_id: text(m.get("last_update_id")),
            origin_event_id: text(m.get("origin_event_id")),
            history,
            tasks,
            files,
            items,
            deferred_files,
            deferred_tasks: m.remove("deferred_tasks"),
        })
    }

    /// The offer and pages 0 and 1 are complementary. Select by the same
    /// deferred declarations on both paths, without changing the saved records.
    pub(super) fn lists(&self, deferred: bool) -> (Vec<Value>, Vec<Value>) {
        let ids: BTreeSet<_> = self
            .deferred_tasks
            .as_ref()
            .and_then(|d| d.get("ids"))
            .and_then(Value::as_array)
            .into_iter()
            .flatten()
            .filter_map(Value::as_u64)
            .collect();
        let owners: BTreeMap<_, _> =
            self.deferred_files.iter().enumerate().filter_map(|(index, f)| Some((f.get("task_id")?.as_u64()?, index))).collect();
        let is_deferred = |task: &Value| task.get("id").and_then(Value::as_u64).is_some_and(|id| ids.contains(&id));
        let rank = |file: &Value| file.get("owner_task_id").and_then(Value::as_u64).and_then(|id| owners.get(&id).copied());
        let tasks = self.tasks.iter().filter(|t| is_deferred(t) == deferred).cloned().collect();
        let mut files: Vec<_> = self.files.iter().filter(|f| rank(f).is_some() == deferred).cloned().collect();
        if deferred {
            // Page 1 groups files by the offer's owner order, then by file id.
            files.sort_by(|a, b| rank(a).cmp(&rank(b)).then_with(|| a["id"].as_str().cmp(&b["id"].as_str())));
            for file in &mut files {
                if let Some(fields) = file.as_object_mut() {
                    fields.retain(|key, _| {
                        matches!(key.as_str(), "id" | "owner_task_id" | "revision" | "ciphertext" | "referenced_task_ids")
                    });
                }
            }
        }
        (tasks, files)
    }

    /// Deferred archives and older, untyped records stay on the page protocol.
    /// The snapshot accepts the typed `HistoryItem` schema only. Never transform
    /// the opaque payload or strip fields to make an item fit.
    pub(super) fn can_inline_items(&self) -> bool {
        self.deferred_tasks.is_none()
            && self.deferred_files.is_empty()
            && self.items.iter().all(|item| {
                matches!(
                    item["kind"].as_str(),
                    Some(
                        "user_text"
                            | "assistant_text"
                            | "reasoning"
                            | "command"
                            | "command_result"
                            | "observation"
                            | "image_header"
                            | "system_prompt"
                    )
                ) && item["id"].is_string()
                    && item["revision"].is_u64()
                    && item["task_ids"].is_array()
                    && item["created"].is_number()
                    && item["expires_at"].is_number()
            })
    }

    /// Exclude records already delivered in the opening snapshot.
    pub(super) fn opening_pages(&self, items: bool) -> Vec<Vec<u8>> {
        let (tasks, files) = self.lists(true);
        state_pages(&tasks, &files, if items { &self.items } else { &[] })
    }

    /// A later committed revision has no matching inline offer. Serve its complete lists.
    #[must_use]
    pub fn pages(&self, items: bool) -> Vec<Vec<u8>> {
        state_pages(&self.tasks, &self.files, if items { &self.items } else { &[] })
    }
}

/// Appends `list` as a JSON array.
fn push_list(out: &mut Vec<u8>, list: &[Value]) {
    out.push(b'[');
    for (i, v) in list.iter().enumerate() {
        if i > 0 {
            out.push(b',');
        }
        // Writing a `Value` to a `Vec` cannot fail.
        out.extend_from_slice(v.to_string().as_bytes());
    }
    out.push(b']');
}

/// Upserts replace the entry with the same `id` and move it to the end (an entry without one is
/// skipped, as the archive skips it); deletes remove by `id`.
fn upsert(list: &mut Vec<Value>, upserts: Option<Value>, deletes: Option<&Value>) {
    if let Some(Value::Array(upserts)) = upserts {
        for v in upserts {
            let Some(id) = v.get("id").filter(|id| !id.is_null()) else { continue };
            list.retain(|x| x.get("id") != Some(id));
            list.push(v);
        }
    }
    for id in deletes.and_then(Value::as_array).into_iter().flatten() {
        list.retain(|x| x.get("id") != Some(id));
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use super::*;

    fn history() -> HistoryKey {
        HistoryKey { id: "hist:1".into(), number: 82 }
    }

    #[test]
    fn the_wire_and_the_plan_names_both_upsert() {
        let mut s = StoreState::starting(&json!({"revision": 100, "next_task_id": 1, "tasks": [], "files": []}), history());
        s.apply(101, br#"{"update_id":"u1","tasks":[{"id":1}],"upsert_items":[{"id":"a"}]}"#).unwrap();
        s.apply(102, br#"{"update_id":"u2","upsert_tasks":[{"id":2}],"items":[{"id":"b"}],"delete_item_ids":["a"]}"#).unwrap();
        assert_eq!(s.tasks, [json!({"id": 1}), json!({"id": 2})]);
        assert_eq!(s.items, [json!({"id": "b"})]);
        assert_eq!((s.revision, s.last_update_id.as_deref()), (102, Some("u2")));
        assert_eq!(s.apply(103, b"[]"), Err(Malformed));
        assert_eq!(s.revision, 102, "a malformed body changes nothing");
    }

    #[test]
    fn a_file_round_trips_and_other_versions_are_unreadable() {
        let mut s = StoreState::starting(&json!({"revision": 7}), history());
        s.apply(8, br#"{"origin_event_id":"evt:3","next_task_id":4,"files":[{"id":"f","revision":2}]}"#).unwrap();
        let bytes = s.encode();
        assert_eq!(StoreState::decode(&bytes), Ok(s.clone()));
        let mut v: Value = serde_json::from_slice(&bytes).unwrap();
        v["version"] = json!(2);
        assert_eq!(StoreState::decode(v.to_string().as_bytes()), Err(Unreadable));
        for bad in [&b"{"[..], b"[]", br#"{"version":1,"revision":1,"tasks":[],"files":[]}"#] {
            assert_eq!(StoreState::decode(bad), Err(Unreadable));
        }
    }

    #[test]
    fn each_session_gets_a_new_uppercase_history_one_number_on() {
        let s = StoreState::starting(&json!({}), history());
        let next = s.next_history().unwrap();
        assert_eq!(next.number, 83);
        assert_ne!(next.id, "hist:1");
        assert_eq!(next.id, next.id.to_uppercase());
        assert!(uuid::Uuid::parse_str(&next.id).is_ok());
        assert_ne!(s.next_history().unwrap().id, next.id, "every call allocates its own");
        assert_eq!(StoreState::default().next_history(), None);
    }

    #[test]
    fn the_archive_only_repeats_records_deferred_from_the_offer() {
        let mut s = StoreState::starting(&json!({}), history());
        let update = json!({
            "tasks":[{"id":3},{"id":5},{"id":7}], "deferred_tasks":{"ids":[7,3]},
            "files":[{"id":"inline","owner_task_id":5},{"id":"c","owner_task_id":3},{"id":"b","owner_task_id":7},
                {"id":"a","owner_task_id":7,"referenced_item_ids":["i"],"referenced_task_ids":[5],"revision":1,"ciphertext":"opaque"}],
            "deferred_files":[{"task_id":7,"count":2},{"task_id":3,"count":1}],
            "items":[{"id":"a","created":1},{"id":"b","created":2}]
        });
        s.apply(1, update.to_string().as_bytes()).unwrap();
        let (tasks, files) = s.lists(false);
        assert_eq!(tasks, [json!({"id":5})]);
        assert_eq!(files, [json!({"id":"inline","owner_task_id":5})]);
        let pages = s.opening_pages(true);
        assert_eq!(pages[0], br#"[{"id":7},{"id":3}]"#);
        let archived: Value = serde_json::from_slice(&pages[1]).unwrap();
        assert!(
            archived
                == json!([
                    {"id":"a","owner_task_id":7,"referenced_task_ids":[5],"revision":1,"ciphertext":"opaque"},
                    {"id":"b","owner_task_id":7},{"id":"c","owner_task_id":3}
                ]),
            "the deferred file projection or order changed"
        );
        assert!(s.files[3].get("referenced_item_ids").is_some());
        assert_eq!(pages[2], br#"[{"created":2,"id":"b"},{"created":1,"id":"a"}]"#);
    }
}
