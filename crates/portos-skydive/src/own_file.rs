//! The droid's own windows across a worker restart (wire Task 19, C1): the last `own_windows` and
//! `own_processes` the droid sent (with `start-call` or `say`) are kept in
//! `<data>/skydive-own.json` and read when the worker starts, so a call a CLI or MCP `say` starts
//! after a restart still keeps its keys and clicks off the droid. Window handles and process ids
//! that went stale only refuse more, never less. The file holds those numbers only.

use std::fs;
use std::io;
use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use portos_skydive_session::edge::store::disk::retried;

/// The file's name in the instance's data directory.
pub const FILE_NAME: &str = "skydive-own.json";

/// The droid's windows (as the unsigned form of their handles) and processes.
pub type OwnTargets = (Vec<u64>, Vec<u32>);

/// Where one instance keeps the droid's last lists.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OwnFile {
    path: PathBuf,
}

impl OwnFile {
    /// The file in `data_dir`.
    #[must_use]
    pub fn in_dir(data_dir: &Path) -> Self {
        Self { path: data_dir.join(FILE_NAME) }
    }

    /// The lists last saved; `None` without a file or with one that is not the lists (logged, by
    /// label only: never a path, a handle or a process id).
    #[must_use]
    pub fn read(&self) -> Option<OwnTargets> {
        let text = fs::read_to_string(&self.path).ok()?;
        let own = parse(&text);
        if own.is_none() {
            tracing::warn!("skydive: the saved list of the droid's windows is corrupt; it is ignored until the droid sends one");
        }
        own
    }

    /// Saves the lists (through a temporary file renamed over it).
    ///
    /// # Errors
    /// The file could not be written.
    pub fn write(&self, (windows, processes): (&[u64], &[u32])) -> io::Result<()> {
        let tmp = self.path.with_extension("json.tmp");
        let text = json!({"own_windows": windows, "own_processes": processes}).to_string();
        retried(|| {
            fs::write(&tmp, &text)?;
            fs::rename(&tmp, &self.path)
        })
    }
}

/// The lists in a saved file's text, if it is them.
fn parse(text: &str) -> Option<OwnTargets> {
    let v: Value = serde_json::from_str(text).ok()?;
    let list = |k: &str| v.get(k)?.as_array().cloned();
    let windows = list("own_windows")?.iter().map(Value::as_u64).collect::<Option<Vec<_>>>()?;
    let processes = list("own_processes")?.iter().map(|p| p.as_u64().and_then(|p| u32::try_from(p).ok())).collect::<Option<Vec<_>>>()?;
    Some((windows, processes))
}
