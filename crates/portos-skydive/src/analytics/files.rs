//! W21's files, in the instance's data directory (`portos wifedive analytics` reads and writes the
//! same ones; keep the names and shapes in step with `crates/portos/src/wifedive/analytics.rs`):
//!
//! | File | What |
//! |---|---|
//! | `analytics-id.json` | `{"client_id": "<uuid>"}`: made on the first start with statistics on, replaced by Delete my data, removed when turned off |
//! | `analytics-sent.jsonl` | the last [`SENT_KEPT`] events exactly as sent, one `{"time", "client_id", "delivered", "event"}` a line (`client_id` `null` for an install or update ping, whose fresh id is not kept) |
//! | `analytics-opt-out.json` | `{"offBy": "DO_NOT_TRACK"}`: the variable that turned statistics off in the daemon's environment, written by the daemon as it starts (absent: none) |
//! | `analytics-practiced` | empty: `wd_setup_complete` has been sent |

use std::io;
use std::path::{Path, PathBuf};
use std::time::SystemTime;

use serde_json::{Value, json};

pub const ID_FILE: &str = "analytics-id.json";
pub const SENT_FILE: &str = "analytics-sent.jsonl";
pub const OPT_OUT_FILE: &str = "analytics-opt-out.json";
pub const PRACTICED_FILE: &str = "analytics-practiced";
/// `{"sender": bool}`: whether this worker's build has somewhere to send (the CLI's status says so).
pub const SENDER_FILE: &str = "analytics-sender.json";
/// How many sent events the log keeps.
pub const SENT_KEPT: usize = 100;

/// W21's files in one data directory.
#[derive(Debug, Clone)]
pub struct Files {
    dir: PathBuf,
}

impl Files {
    #[must_use]
    pub fn in_dir(dir: &Path) -> Self {
        Self { dir: dir.to_owned() }
    }

    fn path(&self, name: &str) -> PathBuf {
        self.dir.join(name)
    }

    /// The stored `client_id`, if there is one.
    #[must_use]
    pub fn client_id(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.path(ID_FILE)).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v["client_id"].as_str().filter(|id| !id.is_empty()).map(str::to_owned)
    }

    /// The stored `client_id`, made (and stored) first when there is none.
    pub fn ensure_client_id(&self) -> io::Result<String> {
        if let Some(id) = self.client_id() {
            return Ok(id);
        }
        let id = new_client_id();
        write_atomically(&self.path(ID_FILE), &json!({"client_id": id}).to_string())?;
        Ok(id)
    }

    /// Notes whether this worker can send at all (written at each instance start).
    pub fn note_sender(&self, sender: bool) {
        if write_atomically(&self.path(SENDER_FILE), &json!({"sender": sender}).to_string()).is_err() {
            tracing::debug!("usage statistics: whether this build sends could not be noted");
        }
    }

    /// Deletes the stored `client_id` (statistics were turned off); none is fine.
    pub fn forget_client_id(&self) {
        let _ = std::fs::remove_file(self.path(ID_FILE));
    }

    /// Clear the event list and any interrupted writes. Replace an existing id only when
    /// statistics are allowed. Deletion must never enroll a build or user without one.
    pub(crate) fn reset(&self, allowed: bool, removed: &mut Vec<&'static str>) -> io::Result<()> {
        let events = crate::delete::file(&self.path(SENT_FILE))?;
        if crate::delete::file(&self.path(SENT_FILE).with_extension("tmp"))? || events {
            removed.push("usage event list");
        }
        let temporary = crate::delete::file(&self.path(ID_FILE).with_extension("tmp"))?;
        if crate::delete::file(&self.path(ID_FILE))? {
            if allowed && self.opted_out().is_none() {
                self.ensure_client_id()?;
                removed.push("previous usage statistics ID (replaced)");
            } else {
                removed.push("usage statistics ID");
            }
        } else if temporary {
            removed.push("temporary usage statistics ID");
        }
        Ok(())
    }

    /// The variable the daemon found set, if it found one.
    #[must_use]
    pub fn opted_out(&self) -> Option<String> {
        let text = std::fs::read_to_string(self.path(OPT_OUT_FILE)).ok()?;
        let v: Value = serde_json::from_str(&text).ok()?;
        v["offBy"].as_str().map(str::to_owned)
    }

    /// Whether `wd_setup_complete` has been sent.
    #[must_use]
    pub fn practiced(&self) -> bool {
        self.path(PRACTICED_FILE).is_file()
    }

    pub fn mark_practiced(&self) -> io::Result<()> {
        std::fs::write(self.path(PRACTICED_FILE), b"")
    }

    /// Adds `events` (each `{name, params}` as sent for `client_id`; `None` for a ping's fresh one,
    /// which is not kept) to the log, which keeps the last [`SENT_KEPT`].
    pub fn log_sent(&self, client_id: Option<&str>, events: &[Value], delivered: bool) -> io::Result<()> {
        // A timestamp on the log line, not a deadline.
        let time = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_or(0, |d| d.as_secs());
        let mut lines = self.sent();
        lines.extend(events.iter().map(|e| json!({"time": time, "client_id": client_id, "delivered": delivered, "event": e})));
        let keep = lines.len().saturating_sub(SENT_KEPT);
        let mut text: String = lines[keep..].iter().map(Value::to_string).collect::<Vec<_>>().join("\n");
        text.push('\n');
        write_atomically(&self.path(SENT_FILE), &text)
    }

    /// The log, oldest first.
    #[must_use]
    pub fn sent(&self) -> Vec<Value> {
        let text = std::fs::read_to_string(self.path(SENT_FILE)).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    }
}

/// A random `client_id`: a version 4 UUID, which says nothing about this computer or its user.
#[must_use]
pub fn new_client_id() -> String {
    uuid::Uuid::new_v4().to_string()
}

/// Writes `text` to a file beside `path` and renames it over `path`, so a reader never sees half.
fn write_atomically(path: &Path, text: &str) -> io::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}
