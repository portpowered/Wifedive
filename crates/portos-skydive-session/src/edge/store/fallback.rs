//! A new session’s paged history can be refused with a protocol error just after its
//! frames are sent. Eligible items now go in the opening snapshot instead (see
//! `history::for_store`). For paged archives the worker’s bounded retry remains:
//!
//! 1. [`Fallback::WithoutItems`]: the saved items are dropped, the tasks and files kept. The file
//!    no longer holds them, so no later call offers them again.
//! 2. [`Fallback::Fresh`]: that call was refused too. `state.json` is kept aside as
//!    `state.json.refused-<n>`, as an unreadable file is, and the next call starts as a first
//!    install's.
//!
//! The marker is diagnostic only. New items are eligible for the very next call.
//! Keep a complete recovery snapshot for each refusal before removing rejected items.
//! Each step logs one warning with counts only (I13).

use std::fs;
use std::io;
use std::path::Path;

use super::disk::{Disk, DiskStore, Opened, OsDisk, STORE_DIR};

/// The notice of a call that started again because the server refused its saved history: its
/// earlier items, or with them its tasks and files, were dropped. The call goes on.
pub const HISTORY_REFUSED: &str = "SKYDIVE_HISTORY_REFUSED";

/// The empty file in the store folder that says the server refused this computer's items.
pub const REFUSED_MARKER: &str = "history.refused";

/// The step a refused call falls back by.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fallback {
    /// Offer the saved tasks and files with no items; the items are dropped from the store.
    WithoutItems,
    /// Start fresh, as a first install; the saved state is kept aside.
    Fresh,
}

/// Forgets the saved conversation of a store the host holds, keeping its tasks and files, when
/// the owner asks for a fresh one (the `skydive` facade's `fresh_start`). Unlike [`fall_back`] it
/// leaves no [`REFUSED_MARKER`]: the server refused nothing.
///
/// # Errors
/// The file could not be rewritten.
pub fn forget_conversation(store: &mut DiskStore) -> io::Result<()> {
    let state = store.file();
    for result in [fs::remove_dir_all(state.with_file_name("rejected")), fs::remove_file(state.with_file_name(REFUSED_MARKER))] {
        if let Err(err) = result
            && err.kind() != io::ErrorKind::NotFound
        {
            return Err(err);
        }
    }
    if store.state().items.is_empty() {
        return Ok(());
    }
    store.drop_items().map_err(|e| io::Error::other(format!("the store could not be rewritten: {e:?}")))
}

/// Changes the store under `data_dir` for the next call, after the server refused this one's
/// history, and leaves [`REFUSED_MARKER`]. Nothing saved (or a file that cannot be read, which opening keeps aside) leaves the
/// next call fresh anyway.
///
/// # Errors
/// The store could not be opened (a writer still holds it) or written.
pub fn fall_back(data_dir: &Path, step: Fallback) -> io::Result<()> {
    let (mut store, opened) = DiskStore::open(data_dir, OsDisk)?;
    fs::write(data_dir.join(STORE_DIR).join(REFUSED_MARKER), b"")?;
    if opened != Opened::Loaded {
        return Ok(());
    }
    let s = store.state();
    let (tasks, files, items) = (s.tasks.len(), s.files.len(), s.items.len());
    match step {
        Fallback::WithoutItems => {
            if items > 0 {
                let dir = data_dir.join(STORE_DIR).join("rejected");
                let mut builder = fs::DirBuilder::new();
                #[cfg(unix)]
                {
                    use std::os::unix::fs::DirBuilderExt;
                    // Rejected sessions contain private conversations. Only the owner may browse them.
                    const OWNER_ONLY_DIRECTORY: u32 = 0o700;
                    builder.mode(OWNER_ONLY_DIRECTORY);
                }
                builder.recursive(true).create(&dir)?;
                let temp = dir.join("history.tmp");
                OsDisk.write_flushed(&temp, &s.encode())?;
                OsDisk.replace(&temp, &dir.join(format!("{}.json", uuid::Uuid::new_v4())))?;
            }
            store.drop_items().map_err(|e| io::Error::other(format!("the store could not be rewritten: {e:?}")))?;
            tracing::warn!(
                "skydive store: the server refused the saved history; the call starts again with {tasks} tasks and {files} files and without its {items} items"
            );
        }
        Fallback::Fresh => {
            store.set_aside()?;
            tracing::warn!(
                "skydive store: the server refused the saved tasks as well; the call starts fresh and keeps {tasks} tasks and {files} files aside"
            );
        }
    }
    Ok(())
}
