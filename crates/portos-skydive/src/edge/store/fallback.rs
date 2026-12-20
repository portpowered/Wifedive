//! What the store falls back to when the server refuses the history a call offered. The live
//! server refuses a continuation whose saved items came from a fresh install's earlier calls: an
//! `error` (`protocol_error`, free text the client never shows or logs) and `session.closed`
//! (`protocol_error`) about 50 to 100 ms after the client's history frames. It accepts the same
//! snapshot offered without its items, and always a fresh store. An older lineage's items are
//! accepted, so a call keeps offering them and falls back only when refused (the worker's
//! `retry`):
//!
//! 1. [`Fallback::WithoutItems`]: the saved items are dropped, the tasks and files kept. The file
//!    no longer holds them, so no later call offers them again.
//! 2. [`Fallback::Fresh`]: that call was refused too. `state.json` is kept aside as
//!    `state.json.refused-<n>`, as an unreadable file is, and the next call starts as a first
//!    install's.
//!
//! Either step leaves the marker [`REFUSED_MARKER`] in the store folder. While it is there, calls
//! offer the saved tasks and files with `remaining_items` 0 and serve no item pages, so they need
//! no retry; the store still saves the items the server sends. Removing the store (Forget history,
//! Delete my data) removes the marker.
//!
//! Each step logs one warning with counts only (I13).

use std::fs;
use std::io;
use std::path::Path;

use super::disk::{DiskStore, Opened, OsDisk, STORE_DIR};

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
