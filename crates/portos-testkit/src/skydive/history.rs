//! Independent checks on the binary archive sent for the opening snapshot.

use std::collections::HashSet;

use serde_json::Value;

const HEADER: usize = 24;
const CHUNK: usize = 32_768;
const MAX_RAW: usize = 8 * 1024 * 1024;

#[derive(Default)]
pub(super) struct OpeningArchive {
    tasks: Vec<u64>,
    files: Vec<(u64, u64)>,
    inline_files: HashSet<String>,
    remaining: u64,
    cursor: usize,
    page: u64,
    chunk: u32,
    count: u32,
    gzip: Vec<u8>,
    last: Option<(f64, String)>,
    ids: HashSet<String>,
}

fn list<'a>(snapshot: &'a Value, key: &str) -> Result<&'a [Value], &'static str> {
    match snapshot.get(key) {
        None => Ok(&[]),
        Some(Value::Array(records)) => Ok(records),
        Some(_) => Err("invalid history offer list"),
    }
}

fn file_id(record: &Value) -> Result<&str, &'static str> {
    record["id"].as_str().filter(|id| !id.is_empty()).ok_or("invalid history file id")
}

impl OpeningArchive {
    pub(super) fn new(history: &Value, snapshot: &Value) -> Result<Self, &'static str> {
        let remaining = history["remaining_items"].as_u64().ok_or("missing history item count")?;
        let mut archive = Self { remaining, ..Self::default() };
        let mut task_ids = HashSet::new();
        for task in list(snapshot, "tasks")? {
            if !task_ids.insert(task["id"].as_u64().ok_or("invalid inline task id")?) {
                return Err("duplicate inline task");
            }
        }
        if let Some(deferred) = snapshot.get("deferred_tasks") {
            let ids = deferred["ids"].as_array().filter(|ids| !ids.is_empty()).ok_or("invalid deferred task list")?;
            for value in ids {
                let id = value.as_u64().ok_or("invalid deferred task id")?;
                if !task_ids.insert(id) || archive.tasks.last().is_some_and(|last| *last <= id) {
                    return Err("overlapping, duplicate or unordered deferred task");
                }
                archive.tasks.push(id);
            }
        }
        let mut owners = HashSet::new();
        for group in list(snapshot, "deferred_files")? {
            let owner = group["task_id"].as_u64().ok_or("invalid deferred file owner")?;
            let count = group["count"].as_u64().ok_or("invalid deferred file count")?;
            if !owners.insert(owner) {
                return Err("duplicate deferred file owner");
            }
            archive.files.push((owner, count));
        }
        for file in list(snapshot, "files")? {
            if file["owner_task_id"].as_u64().is_some_and(|id| owners.contains(&id)) {
                return Err("inline file belongs to a deferred owner");
            }
            if !archive.inline_files.insert(file_id(file)?.to_owned()) {
                return Err("duplicate inline file");
            }
        }
        Ok(archive)
    }

    pub(super) fn receive(&mut self, frames: &[Vec<u8>], revision: u64, inflate: super::InflatePage) -> Result<bool, &'static str> {
        for frame in frames.iter().skip(self.cursor) {
            if !(HEADER..=HEADER + CHUNK).contains(&frame.len()) {
                return Err("invalid history frame size");
            }
            let origin = u64::from_be_bytes(frame[..8].try_into().unwrap());
            let page = u64::from_be_bytes(frame[8..16].try_into().unwrap());
            let index = u32::from_be_bytes(frame[16..20].try_into().unwrap());
            let count = u32::from_be_bytes(frame[20..HEADER].try_into().unwrap());
            if self.chunk == 0 {
                self.count = count;
            }
            if (origin, page, index, count) != (revision, self.page, self.chunk, self.count) || index >= count {
                return Err("invalid history frame sequence");
            }
            self.gzip.extend_from_slice(&frame[HEADER..]);
            self.cursor += 1;
            self.chunk += 1;
            if self.chunk == count {
                let raw = inflate(&self.gzip, MAX_RAW).map_err(|_| "invalid history gzip")?;
                let records = serde_json::from_slice::<Vec<Value>>(&raw).map_err(|_| "invalid history JSON")?;
                self.check_page(&records)?;
                self.gzip.clear();
                self.chunk = 0;
                self.page += 1;
            }
        }
        Ok(self.page >= 2 && self.remaining == 0 && self.chunk == 0)
    }

    fn check_page(&mut self, records: &[Value]) -> Result<(), &'static str> {
        match self.page {
            0 => {
                if records.iter().map(|r| r["id"].as_u64()).ne(self.tasks.iter().copied().map(Some)) {
                    return Err("history page 0 must contain only the deferred tasks in offer order");
                }
            }
            1 => self.check_files(records)?,
            _ => {
                if records.is_empty() {
                    return Err("unexpected empty item page");
                }
                for record in records {
                    self.remaining = self.remaining.checked_sub(1).ok_or("more history items than advertised")?;
                    let created = record["created"].as_f64().ok_or("missing history timestamp")?;
                    let id = record["id"].as_str().ok_or("missing history item id")?;
                    if !self.ids.insert(id.to_owned()) {
                        return Err("duplicate history item");
                    }
                    if self.last.as_ref().is_some_and(|(time, key)| (*time, key.as_str()) <= (created, id)) {
                        return Err("history items must descend by creation time then id");
                    }
                    self.last = Some((created, id.to_owned()));
                }
            }
        }
        Ok(())
    }

    fn check_files(&self, records: &[Value]) -> Result<(), &'static str> {
        let mut records = records.iter();
        let mut seen = HashSet::new();
        for &(owner, count) in &self.files {
            let mut last = None;
            for _ in 0..count {
                let file = records.next().ok_or("missing deferred file")?;
                if file["owner_task_id"].as_u64() != Some(owner) {
                    return Err("deferred files must follow offer owner order");
                }
                let id = file_id(file)?;
                if self.inline_files.contains(id) || !seen.insert(id) {
                    return Err("overlapping or duplicate history file");
                }
                if last.is_some_and(|previous| previous >= id) {
                    return Err("file ids must ascend within each owner");
                }
                last = Some(id);
            }
        }
        if records.next().is_some() {
            return Err("unexpected history file");
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn check_fixed_pages(snapshot: &Value, tasks: &[Value], files: &[Value]) -> Result<(), &'static str> {
        let mut archive = OpeningArchive::new(&json!({"remaining_items":0}), snapshot)?;
        archive.check_page(tasks)?;
        archive.page = 1;
        archive.check_page(files)
    }

    #[test]
    fn overlapping_or_duplicate_task_ids_cannot_validate_their_own_page() {
        let task = json!({"id":7});
        for (inline, ids, page) in [
            (vec![task.clone()], vec![7], vec![task.clone()]),
            (vec![], vec![7, 7], vec![task.clone(), task.clone()]),
            (vec![task.clone(), task.clone()], vec![3], vec![json!({"id":3})]),
            (vec![], vec![3, 7], vec![json!({"id":3}), task]),
        ] {
            let snapshot = json!({"tasks":inline,"deferred_tasks":{"ids":ids}});
            assert!(check_fixed_pages(&snapshot, &page, &[]).is_err());
        }
    }

    #[test]
    fn invalid_file_groups_and_duplicate_inline_files_are_rejected() {
        let deferred = json!({"task_id":7,"count":1});
        let inline = json!({"owner_task_id":5,"id":"inline"});
        let page = json!({"owner_task_id":7,"id":"a"});
        for snapshot in [
            json!({"files":[inline,inline],"deferred_files":[deferred]}),
            json!({"files":[{"owner_task_id":7,"id":"inline"}],"deferred_files":[deferred]}),
            json!({"deferred_files":[deferred,{"task_id":7,"count":0}]}),
            json!({"deferred_files":[deferred,{"task_id":3}]}),
        ] {
            assert!(check_fixed_pages(&snapshot, &[], std::slice::from_ref(&page)).is_err());
        }
    }

    #[test]
    fn correct_owner_counts_do_not_excuse_invalid_file_ids_or_order() {
        let snapshot = json!({"files":[{"id":"inline","owner_task_id":5}],
            "deferred_files":[{"task_id":7,"count":2},{"task_id":3,"count":1}]});
        let file = |owner, id: &str| json!({"owner_task_id":owner,"id":id});
        for files in [
            [file(7, "a"), file(7, "inline"), file(3, "c")],
            [file(7, "b"), file(7, "a"), file(3, "c")],
            [file(7, "a"), file(7, "a"), file(3, "c")],
            [file(7, "a"), file(7, "b"), file(3, "a")],
            [file(7, "a"), file(7, "b"), json!({"owner_task_id":3})],
            [file(7, "a"), file(7, "b"), file(3, "")],
            [file(3, "a"), file(7, "b"), file(7, "c")],
        ] {
            assert!(check_fixed_pages(&snapshot, &[], &files).is_err());
        }
        let valid = [file(7, "b"), file(7, "c"), file(3, "a")];
        assert!(check_fixed_pages(&snapshot, &[], &valid).is_ok());
    }

    #[test]
    fn repeated_inline_records_and_reversed_items_are_protocol_errors() {
        let mut archive = OpeningArchive::new(&json!({"remaining_items": 3}), &json!({"tasks":[{"id":1}]})).unwrap();
        assert!(archive.check_page(&[json!({"id":1})]).is_err());
        archive.page = 1;
        assert!(archive.check_page(&[json!({"owner_task_id":1})]).is_err());
        archive.page = 2;
        archive.check_page(&[json!({"created":1,"id":"b"})]).unwrap();
        assert!(archive.check_page(&[json!({"created":1,"id":"c"})]).is_err());
        assert!(archive.check_page(&[json!({"created":2,"id":"a"})]).is_err());
    }
}
