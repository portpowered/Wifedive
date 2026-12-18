//! The local tasks view reads the last installed snapshot without taking the writer's lock.

mod pages;

use std::collections::VecDeque;
use std::fs::File;
use std::io::{ErrorKind, Read};
use std::path::{Path, PathBuf};
use std::sync::{Mutex, PoisonError};

use portos_jsonrpc::{RpcError, error_codes};
use serde_json::{Value, json};

use super::STORE_BYTES;
use super::disk::{STATE_FILE, STORE_DIR, STORE_UNREADABLE};
use super::format::{StoreState, Unreadable};
use crate::analytics::{
    Analytics,
    event::{Event, Feature},
};
use crate::deps::ConfigCell;
use crate::session::Refusal;

const UNREADABLE: Refusal =
    Refusal { code: error_codes::UNAVAILABLE, reason: STORE_UNREADABLE, message: "Your saved tasks couldn't be read" };

const BAD_CURSOR: Refusal =
    Refusal { code: error_codes::INVALID_PARAMS, reason: "TASKS_CURSOR_INVALID", message: "Start a new task snapshot without a cursor" };

// Retain no more unfinished reads than the worker's request capacity (plugin.toml).
const MAX_SNAPSHOTS: usize = 4;

// Only display fields survive between requests. A cursor is single-use and independent of store IDs.
#[derive(Default)]
pub(crate) struct Snapshots(Mutex<Cache>);

#[derive(Default)]
struct Cache {
    generation: u64,
    saved: VecDeque<(String, pages::Pages)>,
}

impl Snapshots {
    pub(crate) fn clear(&self) {
        let mut cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        cache.generation = cache.generation.wrapping_add(1);
        cache.saved.clear();
    }

    pub(crate) async fn answer(&self, config: &ConfigCell, body: &Value, stats: &Analytics) -> Result<Value, RpcError> {
        let generation = self.0.lock().unwrap_or_else(PoisonError::into_inner).generation;
        let mut pages = if let Some(cursor) = body.get("cursor") {
            self.resume(cursor)?
        } else {
            if body["menu"] == true {
                stats.record(Event::Feature { name: Feature::TasksAndNotes });
            }
            let dir = config.lock().unwrap_or_else(PoisonError::into_inner).as_ref().and_then(|c| c.data_dir.clone());
            tokio::task::spawn_blocking(move || read(dir).map(|state| pages::project(&state)))
                .await
                .map_err(|_| UNREADABLE.to_rpc_error())?
                .map_err(|Unreadable| UNREADABLE.to_rpc_error())?
        };
        // An in-flight disk read must not put forgotten notes back into the cursor cache.
        let mut cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if cache.generation != generation {
            return Err(BAD_CURSOR.to_rpc_error());
        }
        let mut page = pages.pop_front().unwrap_or_else(|| json!({"tasks": []}));
        if !pages.is_empty() {
            let cursor = uuid::Uuid::new_v4().to_string();
            page["cursor"] = json!(cursor);
            let saved = &mut cache.saved;
            if saved.len() >= MAX_SNAPSHOTS {
                saved.pop_front();
            }
            saved.push_back((cursor, pages));
        }
        Ok(page)
    }

    fn resume(&self, cursor: &Value) -> Result<pages::Pages, RpcError> {
        let mut cache = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        let saved = &mut cache.saved;
        saved
            .iter()
            .position(|(key, _)| cursor.as_str() == Some(key))
            .and_then(|at| saved.remove(at))
            .map(|(_, pages)| pages)
            .ok_or_else(|| BAD_CURSOR.to_rpc_error())
    }
}

fn read(dir: Option<PathBuf>) -> Result<StoreState, Unreadable> {
    let Some(dir) = dir else { return Ok(StoreState::default()) };
    let dir = dir.join(STORE_DIR);
    let mut state = read_file(&dir.join(STATE_FILE))?;
    // A call in progress keeps its updates in the log until the next open folds them in.
    super::log::replay(&dir, &mut state).map_err(|_| Unreadable)?;
    Ok(state)
}

fn read_file(path: &Path) -> Result<StoreState, Unreadable> {
    let file = match File::open(path) {
        Ok(file) => file,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(StoreState::default()),
        Err(_) => return Err(Unreadable),
    };
    let mut bytes = Vec::new();
    file.take(STORE_BYTES as u64 + 1).read_to_end(&mut bytes).map_err(|_| Unreadable)?;
    if bytes.len() > STORE_BYTES {
        return Err(Unreadable);
    }
    StoreState::decode(&bytes)
}
