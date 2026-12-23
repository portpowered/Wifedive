//! The update log beside `state.json`: each committed `memory.update`, appended and written through
//! to the disk before its `memory.updated` goes out, so an ack costs one small write (about 0.3 ms)
//! however large the store is.
//!
//! The server ends a call as `protocol_error` ("Invalid session stream.") when acks lag: rewriting a
//! 6 MB store for every update (200 to 500 ms each) was enough. The reference commits each update
//! in its own short transaction; this log is that commit. `state.json` is rewritten from the state
//! (compacted) when a call's store opens and when it is dropped, and the log is then removed.
//!
//! A record is `<revision> <applied-at> <length>\n<update bytes>\n`: the server's exact bytes, and
//! the time retention ran on them, so replaying it rebuilds the same state. A record cut short by a
//! crash ends the replay; nothing after it was acknowledged.

use std::fs;
use std::io::{self, BufRead, BufReader, Read};
use std::path::Path;

use super::format::StoreState;
use super::retention;

/// The log's file name in the store folder.
pub const LOG_FILE: &str = "state.log";

/// One update as the log keeps it.
pub(super) struct Record<'a> {
    pub revision: u64,
    pub at: f64,
    pub update: &'a [u8],
}

/// Appends `record`'s encoding to `out`.
pub(super) fn encode(record: &Record<'_>, out: &mut Vec<u8>) {
    out.extend_from_slice(format!("{} {} {}\n", record.revision, record.at, record.update.len()).as_bytes());
    out.extend_from_slice(record.update);
    out.push(b'\n');
}

/// Applies the log's records past `state.revision` to `state`. Returns whether a log was there.
///
/// # Errors
/// The log exists and could not be read.
pub(super) fn replay(dir: &Path, state: &mut StoreState) -> io::Result<bool> {
    let file = match fs::File::open(dir.join(LOG_FILE)) {
        Ok(file) => file,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(false),
        Err(e) => return Err(e),
    };
    let mut reader = BufReader::new(file);
    let mut header = String::new();
    loop {
        header.clear();
        if reader.read_line(&mut header)? == 0 {
            break;
        }
        let Some((revision, at, len)) = parse_header(&header) else { break };
        let mut update = vec![0; len + 1];
        if reader.read_exact(&mut update).is_err() || update.pop() != Some(b'\n') {
            break;
        }
        if revision <= state.revision {
            continue;
        }
        if state.apply(revision, &update).is_err() {
            break;
        }
        retention::after_update(state, at);
    }
    Ok(true)
}

fn parse_header(line: &str) -> Option<(u64, f64, usize)> {
    let mut fields = line.trim_end().split(' ');
    let revision = fields.next()?.parse().ok()?;
    let at = fields.next()?.parse().ok()?;
    let len = fields.next()?.parse().ok()?;
    fields.next().is_none().then_some((revision, at, len))
}

/// Removes the log; a missing one is fine.
pub(super) fn remove(dir: &Path) -> io::Result<()> {
    match fs::remove_file(dir.join(LOG_FILE)) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
        r => r,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn write(dir: &Path, records: &[(u64, &str)], tail: &[u8]) {
        let mut out = Vec::new();
        for (revision, update) in records {
            encode(&Record { revision: *revision, at: 1_800_000_000.5, update: update.as_bytes() }, &mut out);
        }
        out.extend_from_slice(tail);
        fs::write(dir.join(LOG_FILE), out).unwrap();
    }

    #[test]
    fn replay_applies_records_past_the_snapshot_and_stops_at_a_torn_tail() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StoreState { revision: 4, ..StoreState::default() };
        let item = |id: &str| json!({"items": [{"id": id, "kind": "command", "created": 1.0}]}).to_string();
        let (old, a, b, c) = (item("old"), item("a"), item("b\nwith a newline"), item("torn"));
        write(dir.path(), &[(4, &old), (5, &a), (6, &b)], format!("7 1.0 {}\n{}", c.len(), &c[..5]).as_bytes());
        assert!(replay(dir.path(), &mut state).unwrap());
        assert_eq!(state.revision, 6);
        let ids: Vec<_> = state.items.iter().map(|i| i["id"].as_str().unwrap()).collect();
        assert_eq!(ids, ["a", "b\nwith a newline"]);
    }

    #[test]
    fn replay_runs_retention_at_the_recorded_time() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StoreState::default();
        let shot = json!({"items": [{"id": "shot", "kind": "observation", "created": 1.0}]}).to_string();
        write(dir.path(), &[(1, &shot)], b"");
        replay(dir.path(), &mut state).unwrap();
        assert!(state.items.is_empty(), "an observation never outlives its update");
        assert_eq!(state.revision, 1);
    }

    #[test]
    fn no_log_is_no_change() {
        let dir = tempfile::tempdir().unwrap();
        let mut state = StoreState::default();
        assert!(!replay(dir.path(), &mut state).unwrap());
        remove(dir.path()).unwrap();
    }
}
