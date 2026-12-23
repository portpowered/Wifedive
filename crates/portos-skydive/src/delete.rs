//! Delete only the instance's call data. No caller-supplied paths, no traversal of
//! the home, and no changes to settings, credentials or input safety files.

use std::fs::{self, File};
use std::io;
use std::path::Path;
use std::sync::PoisonError;

use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_session::edge::store::{delete_store, disk::STORE_DIR};
use portos_skydive_session::session::Refusal;
use serde_json::{Value, json};

use crate::analytics::{Analytics, files::Files};
use crate::deps::{ConfigCell, NOT_CONFIGURED};

const CONFIRM_REQUIRED: Refusal = Refusal {
    code: error_codes::INVALID_PARAMS,
    reason: "SKYDIVE_DELETE_CONFIRM_REQUIRED",
    message: "Confirm deletion of local Wifedive data, including all recordings, with confirm set to true.",
};

pub(super) const BUSY: Refusal = Refusal { code: error_codes::OVERLOADED, reason: "SKYDIVE_BUSY", message: "End the call first" };
const INCOMPLETE: Refusal = Refusal {
    code: error_codes::OUTCOME_UNKNOWN,
    reason: "SKYDIVE_DELETE_INCOMPLETE",
    message: "Some local data may remain. Close any open files and check before trying again.",
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Scope {
    All,
    History,
}

pub(super) async fn handle(plugin: &super::SkydivePlugin, body: &Value, scope: Scope) -> Result<Value, RpcError> {
    if body.get("confirm").and_then(Value::as_bool) != Some(true) {
        let refusal = match scope {
            Scope::All => CONFIRM_REQUIRED,
            Scope::History => {
                Refusal { message: "Confirm forgetting saved tasks, notes and history with confirm set to true.", ..CONFIRM_REQUIRED }
            }
        };
        return Err(refusal.to_rpc_error());
    }
    let config = plugin.config.clone();
    let stats = plugin.analytics();
    let result = super::blocking(&plugin.session, move |s| s.delete_data(scope, || remove(&config, &stats, scope))).await;
    if result.is_ok() || result.as_ref().is_err_and(|e| e.code == error_codes::OUTCOME_UNKNOWN) {
        plugin.tasks.clear();
    }
    result
}

pub(super) fn remove(config: &ConfigCell, stats: &Analytics, scope: Scope) -> Result<Value, RpcError> {
    let config = config.lock().unwrap_or_else(PoisonError::into_inner).clone().ok_or_else(|| NOT_CONFIGURED.to_rpc_error())?;
    let dir = config.data_dir.as_deref().ok_or_else(|| NOT_CONFIGURED.to_rpc_error())?;
    let mut removed = Vec::new();
    if scope == Scope::History {
        clear_store(dir, &mut removed).map_err(|_| INCOMPLETE.to_rpc_error())?;
        return Ok(json!({"removed": removed}));
    }
    // Stop the old sender before potentially slow recording or report removal. In
    // particular, a pending retry must never run while the data is being cleared.
    stats.discard();
    Files::in_dir(dir).reset(config.analytics, &mut removed).map_err(|_| INCOMPLETE.to_rpc_error())?;
    stats.start(&config);
    clear_call_data(dir, &mut removed).map_err(|_| INCOMPLETE.to_rpc_error())?;
    Ok(json!({"removed": removed}))
}

fn clear_call_data(dir: &Path, removed: &mut Vec<&'static str>) -> io::Result<()> {
    // A store writer past the shutdown deadline still holds state.lock. Never remove
    // its directory out from under it. LOGS uses calls.lock for crash appends too.
    let history_lock = File::options().create(true).truncate(false).write(true).open(dir.join("calls.lock"))?;
    history_lock.try_lock().map_err(io::Error::from)?;
    clear_store(dir, removed)?;
    for name in ["traces", "reports", "recordings", "logs"] {
        if optional(fs::remove_dir_all(dir.join(name)))?.is_some() {
            removed.push(name);
        }
    }
    let mut history = false;
    for name in ["calls.jsonl", "calls.jsonl.tmp", "calls.pending", "calls.pending.tmp"] {
        history |= file(&dir.join(name))?;
    }
    if history {
        removed.push("call and crash history");
    }
    Ok(())
}

fn clear_store(dir: &Path, removed: &mut Vec<&'static str>) -> io::Result<()> {
    let store = dir.join(STORE_DIR);
    if let Some(metadata) = optional(fs::symlink_metadata(&store))? {
        let _writer = if metadata.is_dir() { lock_if_present(&store.join("state.lock"))? } else { None };
        delete_store(dir)?;
        removed.push("tasks, notes and history");
    }
    Ok(())
}

fn lock_if_present(path: &Path) -> io::Result<Option<File>> {
    let lock = optional(File::options().write(true).open(path))?;
    if let Some(file) = &lock {
        file.try_lock().map_err(io::Error::from)?;
    }
    Ok(lock)
}

pub(crate) fn file(path: &Path) -> io::Result<bool> {
    optional(fs::remove_file(path)).map(|result| result.is_some())
}

fn optional<T>(result: io::Result<T>) -> io::Result<Option<T>> {
    match result {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        other => other.map(Some),
    }
}
