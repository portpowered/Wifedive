//! Local call diagnostics shared by the worker that writes a call's summary and the runtime
//! that can reap that worker. Callers project their state onto diagnostic fields before writing.

use std::collections::VecDeque;
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::time::{Duration, SystemTime, UNIX_EPOCH};

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};

use crate::encode::rfc3339;

pub const KEEP: usize = 1_000;
const MAX_LINE: u64 = 16 * 1024;

/// The private journal of one instance.
#[derive(Clone)]
pub struct CallHistory(PathBuf);

impl CallHistory {
    #[must_use]
    pub fn in_dir(data_dir: &Path) -> Self {
        Self(data_dir.join("calls.jsonl"))
    }

    fn locked(&self) -> io::Result<File> {
        let lock = OpenOptions::new().create(true).truncate(false).write(true).open(self.0.with_extension("lock"))?;
        lock.lock()?;
        Ok(lock)
    }

    /// Keep the start time separately so the host can recover it if the process dies mid-call.
    ///
    /// # Errors
    /// Returns `CALL_HISTORY_UNWRITABLE` when the marker cannot be saved.
    pub fn begin(&self, start_ms: u64) -> Result<(), RpcError> {
        self.checkpoint(start_ms, &json!({"opened": false}))
    }

    /// Atomically checkpoint the latest diagnostic fields, preserving the last checkpoint if killed.
    ///
    /// # Errors
    /// Returns `CALL_HISTORY_UNWRITABLE` if the checkpoint cannot be saved.
    pub fn checkpoint(&self, start_ms: u64, fields: &Value) -> Result<(), RpcError> {
        let save = || -> io::Result<()> {
            let _lock = self.locked()?;
            let pending = self.0.with_extension("pending");
            let bytes = serde_json::to_vec(&json!({"startMs": start_ms, "pid": std::process::id(), "diagnostics": fields}))?;
            replace(&pending, &bytes)
        };
        save().map_err(|_| unwritable())
    }

    /// Append a summary and clear the in-progress marker.
    ///
    /// # Errors
    /// Returns `CALL_HISTORY_UNWRITABLE` when the summary cannot be saved.
    pub fn finish(&self, entry: &Value) -> Result<(), RpcError> {
        self.finish_call(entry).map_err(|_| unwritable())
    }

    fn finish_call(&self, entry: &Value) -> io::Result<()> {
        let _lock = self.locked()?;
        append(&mut JournalFile(&self.0), entry)?;
        self.clear_pending()
    }

    /// Record an unexpected worker exit, with whatever information survived the process.
    ///
    /// # Errors
    /// Returns `CALL_HISTORY_UNWRITABLE` when the crash record cannot be saved.
    pub fn crash(&self, exit_code: Option<i32>, signal: Option<i32>) -> Result<(), RpcError> {
        self.record_crash(exit_code, signal).map_err(|_| unwritable())
    }

    fn record_crash(&self, exit_code: Option<i32>, signal: Option<i32>) -> io::Result<()> {
        let _lock = self.locked()?;
        let now = now_unix_ms();
        let (start, saved) = self.pending()?;
        let already_logged = start
            .is_some_and(|s| self.entries().is_ok_and(|(entries, _)| entries.back().is_some_and(|e| e["startedAt"] == format_utc_ms(s))));
        let (start, saved) = if already_logged { (None, Value::Null) } else { (start, saved) };
        let entry = json!({
            "startedAt": start.map(format_utc_ms), "endedAt": format_utc_ms(now),
            "durationMs": start.map(|s| now.saturating_sub(s)),
            "reason": "worker_crashed", "exitCode": exit_code, "signal": signal,
            "opened": saved["opened"], "timings": saved["timings"], "loop": saved["loop"],
            "transport": saved["transport"], "commands": saved["commands"],
            "error": {"type": "OUTCOME_UNKNOWN", "reason": "WORKER_CRASHED"},
        });
        append(&mut JournalFile(&self.0), &entry)?;
        self.clear_pending()
    }

    fn pending(&self) -> io::Result<(Option<u64>, Value)> {
        let path = self.0.with_extension("pending");
        let raw = match fs::read_to_string(path) {
            Ok(raw) => raw,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok((None, Value::Null)),
            Err(e) => return Err(e),
        };
        // Older workers wrote a plain timestamp.
        let value: Value = serde_json::from_str(&raw).unwrap_or(Value::Null);
        Ok((value["startMs"].as_u64().or_else(|| value.as_u64()), value["diagnostics"].clone()))
    }

    fn clear_pending(&self) -> io::Result<()> {
        match fs::remove_file(self.0.with_extension("pending")) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(()),
            result => result,
        }
    }

    fn entries(&self) -> io::Result<(VecDeque<Value>, bool)> {
        read_entries(JournalFile(&self.0).reader()?)
    }

    /// Read up to `count` completed entries, newest first. A missing journal is empty.
    ///
    /// # Errors
    /// Returns `CALL_HISTORY_UNREADABLE` when the journal cannot be read.
    pub fn newest(&self, count: usize) -> Result<Vec<Value>, RpcError> {
        let (entries, _) = self.entries().map_err(|_| {
            RpcError::new(error_codes::UNAVAILABLE, "cannot read Wifedive call history")
                .with_data("reason", "CALL_HISTORY_UNREADABLE".into())
        })?;
        Ok(entries.into_iter().rev().take(count).collect())
    }
}

trait JournalStorage {
    fn reader(&self) -> io::Result<impl BufRead>;
    fn append(&mut self, bytes: &[u8]) -> io::Result<()>;
    fn replace(&mut self, bytes: &[u8]) -> io::Result<()>;
}

struct JournalFile<'a>(&'a Path);

impl JournalStorage for JournalFile<'_> {
    fn reader(&self) -> io::Result<impl BufRead> {
        let file: Box<dyn Read> = match File::open(self.0) {
            Ok(file) => Box::new(file),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Box::new(io::empty()),
            Err(e) => return Err(e),
        };
        Ok(BufReader::new(file))
    }

    fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
        OpenOptions::new().append(true).create(true).open(self.0)?.write_all(bytes)
    }

    fn replace(&mut self, bytes: &[u8]) -> io::Result<()> {
        replace(self.0, bytes)
    }
}

fn replace(path: &Path, bytes: &[u8]) -> io::Result<()> {
    let temp = path.with_extension(format!("{}.tmp", path.extension().and_then(std::ffi::OsStr::to_str).unwrap_or("")));
    File::create(&temp)?.write_all(bytes)?;
    fs::rename(temp, path)
}

fn append(storage: &mut impl JournalStorage, entry: &Value) -> io::Result<()> {
    let (mut entries, rewrite) = read_entries(storage.reader()?)?;
    let mut bytes = Vec::new();
    if !rewrite && entries.len() < KEEP {
        write_entries(&mut bytes, [entry])?;
        return storage.append(&bytes);
    }
    push_tail(&mut entries, entry.clone());
    write_entries(&mut bytes, &entries)?;
    storage.replace(&bytes)
}

fn read_entries(mut reader: impl BufRead) -> io::Result<(VecDeque<Value>, bool)> {
    let mut entries = VecDeque::new();
    let mut line = Vec::new();
    while (&mut reader).take(MAX_LINE + 1).read_until(b'\n', &mut line)? != 0 {
        if line.len() as u64 > MAX_LINE {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "call history entry exceeds its size limit"));
        }
        if !line.ends_with(b"\n") {
            return Ok((entries, true)); // A process died while appending. Keep the complete entries.
        }
        let entry = serde_json::from_slice(&line)?;
        push_tail(&mut entries, entry);
        line.clear();
    }
    Ok((entries, false))
}

fn push_tail(entries: &mut VecDeque<Value>, entry: Value) {
    if entries.len() == KEEP {
        entries.pop_front();
    }
    entries.push_back(entry);
}

fn write_entries<'a>(mut sink: impl Write, entries: impl IntoIterator<Item = &'a Value>) -> io::Result<()> {
    let mut line = Vec::new();
    for entry in entries {
        serde_json::to_writer(&mut line, entry)?;
        line.push(b'\n');
        sink.write_all(&line)?;
        line.clear();
    }
    Ok(())
}

#[must_use]
pub fn elapsed_ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// A wall-clock timestamp for the journal. In-process durations use a monotonic clock.
#[must_use]
pub fn now_unix_ms() -> u64 {
    elapsed_ms(SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default())
}

#[must_use]
pub fn format_utc_ms(millis: u64) -> String {
    rfc3339(UNIX_EPOCH.checked_add(Duration::from_millis(millis)).unwrap_or(UNIX_EPOCH))
}

fn unwritable() -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, "cannot write Wifedive call history").with_data("reason", "CALL_HISTORY_UNWRITABLE".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct MemoryJournal {
        bytes: Vec<u8>,
        deny_write: bool,
    }

    impl JournalStorage for MemoryJournal {
        fn reader(&self) -> io::Result<impl BufRead> {
            Ok(self.bytes.as_slice())
        }

        fn append(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.deny_write {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.bytes.extend_from_slice(bytes);
            Ok(())
        }

        fn replace(&mut self, bytes: &[u8]) -> io::Result<()> {
            if self.deny_write {
                return Err(io::ErrorKind::PermissionDenied.into());
            }
            self.bytes = bytes.to_vec();
            Ok(())
        }
    }

    #[test]
    fn memory_journal_recovers_a_partial_tail_and_replaces_at_retention() -> io::Result<()> {
        let mut journal = MemoryJournal::default();
        append(&mut journal, &json!(0))?;
        write_entries(&mut journal.bytes, (1..KEEP).map(|n| json!(n)).collect::<Vec<_>>().iter())?;
        journal.bytes.extend_from_slice(b"{");
        journal.deny_write = true;
        assert!(matches!(append(&mut journal, &json!(KEEP)), Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert!(journal.bytes.ends_with(b"{"));
        journal.deny_write = false;
        append(&mut journal, &json!(KEEP))?;
        let (kept, partial) = read_entries(journal.reader()?)?;
        assert!(!partial);
        assert_eq!(std::str::from_utf8(&journal.bytes).map_err(io::Error::other)?.lines().count(), KEEP);
        assert_eq!(kept.front(), Some(&json!(1)));
        assert_eq!(kept.back(), Some(&json!(KEEP)));
        Ok(())
    }

    #[test]
    fn memory_journal_propagates_a_failed_append() {
        let mut journal = MemoryJournal { deny_write: true, ..Default::default() };
        assert!(matches!(append(&mut journal, &json!(0)), Err(e) if e.kind() == io::ErrorKind::PermissionDenied));
        assert_eq!(journal.bytes, Vec::<u8>::new());
    }

    // The write must fail before the test can inspect the error it produced.
    #[allow(clippy::unwrap_used)]
    #[test]
    fn an_unwritable_journal_returns_a_typed_error() {
        let history = CallHistory::in_dir(Path::new("\0"));
        let error = history.finish(&json!({})).unwrap_err();
        assert_eq!(error.kind(), Some("UNAVAILABLE"));
        assert_eq!(error.data.unwrap()["reason"], "CALL_HISTORY_UNWRITABLE");
    }
}
