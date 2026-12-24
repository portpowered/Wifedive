//! The saved state used for a call's initial request and subsequent history pages.

use std::path::Path;

use portos_jsonrpc::RpcError;
use portos_skydive_core::ids::Revision;
use portos_skydive_core::input::{FrameRange, InputKind};
use portos_skydive_core::wire::RejectReason;
use portos_skydive_core::wire::history::encode_history;
use portos_skydive_transport::Profile;
use portos_skydive_transport::profile::{HistoryRef, MAX_SESSION_BODY, SessionInit, Size, first_run_state_snapshot};
use serde_json::{Value, json};

use super::disk::{DiskStore, Opened, OsDisk, UnavailableStore};
use super::format::{HistoryKey, StoreState};
use super::{StoreNotice, StoreStart};
use crate::edge::pool::FramePool;
use crate::session::Refusal;

const HISTORY_EXHAUSTED: Refusal = Refusal {
    code: portos_jsonrpc::error_codes::UNAVAILABLE,
    reason: super::disk::STORE_UNREADABLE,
    message: "the saved history number cannot be advanced",
};

/// Opens the store and builds the call request under the same writer lock. The saved state is
/// offered exactly as the server's updates left it (see [`super::retention`]).
///
/// # Errors
/// The history number cannot be advanced.
pub fn for_call(data_dir: &Path, profile: &Profile, first_number: u64) -> Result<(SessionInit, StoreStart), RpcError> {
    match DiskStore::open(data_dir, OsDisk) {
        Ok((store, opened)) => for_store(store, &opened, profile, first_number),
        Err(e) => {
            tracing::warn!("skydive store: the store could not be opened ({:?}); the first save will fail", e.kind());
            Ok((profile.first_run_init(first_number), StoreStart { store: Box::new(UnavailableStore), notice: None }))
        }
    }
}

/// As [`for_call`], for a store the host opened itself and holds the lock of (the `skydive`
/// facade's `Store`), with what opening it found: it is not opened again, so no other run can
/// take it in between.
///
/// # Errors
/// The history number cannot be advanced.
pub fn for_store(
    mut store: DiskStore,
    opened: &Opened,
    profile: &Profile,
    first_number: u64,
) -> Result<(SessionInit, StoreStart), RpcError> {
    let mut init = match opened {
        Opened::Loaded => continue_call(&mut store, profile, first_number)?,
        Opened::Empty | Opened::Unreadable(_) => {
            let init = profile.first_run_init(first_number);
            store.begin(StoreState::starting(&init.state_snapshot, history_key(&init)));
            init
        }
    };
    // The service accepts native records in state_snapshot.items even for a
    // new history with no deferred tasks or files. With those same records
    // in an otherwise empty paged archive it can close with protocol_error.
    // The count is the number still to be fetched, not the total on disk.
    if let Some(items) = store.stage_session() {
        init.state_snapshot["items"] = Value::Array(items.to_vec());
        init.history.remaining_items = 0;
    }
    let notice = matches!(opened, Opened::Unreadable(_)).then_some(StoreNotice::Unreadable);
    if notice.is_some() {
        tracing::warn!("skydive store: the saved tasks could not be read; they are kept aside and the call starts fresh");
    }
    Ok((init, StoreStart { store: Box::new(store), notice }))
}

fn continue_call(store: &mut DiskStore, profile: &Profile, first_number: u64) -> Result<SessionInit, RpcError> {
    let state = store.state_mut();
    let key = if state.history.is_some() {
        state.next_history().ok_or_else(|| HISTORY_EXHAUSTED.to_rpc_error())?
    } else {
        history_key(&profile.first_run_init(first_number))
    };
    state.history = Some(key.clone());
    Ok(continuation(profile, state, key))
}

/// The M5 probe reopens the last accepted history under the writer lock, without
/// staging the number increment of a normal continuation.
#[cfg(feature = "test-util")]
#[must_use]
pub fn resume_probe(data_dir: &Path, profile: &Profile) -> Option<(SessionInit, StoreStart)> {
    let (store, Opened::Loaded) = DiskStore::open(data_dir, OsDisk).ok()? else { return None };
    let state = store.on_disk()?;
    let key = state.history.clone()?;
    let prefix = format!("session{}/window0/item", key.number);
    let last = state.items.iter().filter_map(|i| i["id"].as_str()?.strip_prefix(&prefix)?.parse::<u64>().ok()).max().unwrap_or(0);
    let mut init = continuation(profile, state, key);
    (init.history.resume, init.history.last_item_sequence) = (true, Some(last));
    Some((init, StoreStart { store: Box::new(store), notice: None }))
}

fn continuation(profile: &Profile, state: &StoreState, key: HistoryKey) -> SessionInit {
    let mut snapshot = first_run_state_snapshot();
    snapshot["revision"] = json!(state.revision);
    if let Some(next) = state.next_task_id {
        snapshot["next_task_id"] = json!(next);
    }
    if let Some(last) = &state.last_update_id {
        snapshot["last_update_id"] = json!(last);
    }
    let (tasks, files) = state.lists(false);
    snapshot["tasks"] = Value::Array(tasks);
    snapshot["files"] = Value::Array(files);
    snapshot["deferred_files"] = json!(state.deferred_files);
    if let Some(tasks) = &state.deferred_tasks {
        snapshot["deferred_tasks"] = tasks.clone();
    }
    let history =
        HistoryRef { id: key.id, number: key.number, resume: false, remaining_items: state.items.len() as u64, last_item_sequence: None };
    profile.continuation_init(snapshot, history)
}

/// Check the same session object the transport measures. Reserve all decimal digits for
/// display sizes and the history number, so later calls can still advance or change screens.
fn offer_len(profile: &Profile, state: &StoreState) -> usize {
    let id = state.history.as_ref().map_or_else(|| uuid::Uuid::nil().to_string(), |h| h.id.clone());
    let init = continuation(profile, state, HistoryKey { id, number: u64::MAX });
    let largest = Size { width: u32::MAX, height: u32::MAX };
    profile.session_body(&profile.with_sizes(init, largest, largest)).to_string().len()
}

/// The file already contains the lists, revision, update id and history id. The empty
/// offer bounds everything else, including the default fields of older snapshots.
fn limits() -> Option<&'static (Profile, usize)> {
    static LIMITS: std::sync::OnceLock<Option<(Profile, usize)>> = std::sync::OnceLock::new();
    LIMITS
        .get_or_init(|| {
            let profile = Profile::macos_recorded().ok()?;
            // Allow for the decimal item count in addition to the empty offer.
            let overhead = offer_len(&profile, &StoreState::default()).saturating_add(u64::MAX.to_string().len());
            Some((profile, overhead))
        })
        .as_ref()
}

pub(super) fn fits_bound(bound: usize) -> bool {
    limits().is_some_and(|(_, overhead)| bound.saturating_add(*overhead) <= MAX_SESSION_BODY.min(super::STORE_BYTES))
}

/// Close to either limit, measure the actual next offer. The file must also have room
/// to write the incremented number, or a fresh UUID and number for a pre-history file.
pub(super) fn fits(state: &StoreState, len: usize) -> bool {
    if fits_bound(len) {
        return true;
    }
    let growth = match &state.history {
        Some(h) => u64::MAX.to_string().len().saturating_sub(h.number.to_string().len()),
        None => json!({"id": uuid::Uuid::nil().to_string(), "number": u64::MAX}).to_string().len().saturating_sub("null".len()),
    };
    len.saturating_add(growth) <= super::STORE_BYTES && limits().is_some_and(|(profile, _)| offer_len(profile, state) <= MAX_SESSION_BODY)
}

fn history_key(init: &SessionInit) -> HistoryKey {
    HistoryKey { id: init.history.id.clone(), number: init.history.number }
}

pub(super) fn reply(pool: &FramePool, origin: Revision, page: u64, legacy: bool, pages: &[Vec<u8>]) -> Vec<InputKind> {
    let empty = || vec![InputKind::HistoryFrames(FrameRange { first: pool.end(), count: 0 })];
    let mut ids = portos_skydive_core::ids::EventIds::new(uuid::Uuid::new_v4().as_u128());
    let packets = match encode_history(origin, page, legacy, pages, &mut ids) {
        Ok(packets) => packets,
        Err(error) if error.reason == RejectReason::InvalidJson => return empty(),
        Err(_) => return vec![InputKind::HistoryRefused],
    };
    // Publish no indices until the entire response has been admitted to the pool.
    let lengths: Vec<_> = packets.iter().filter(|_| legacy).map(|p| u32::try_from(p.bytes().len()).unwrap_or(u32::MAX)).collect();
    let Ok(range) = pool.push_packets(packets) else { return empty() };
    if legacy {
        (range.first..).zip(lengths).map(|(index, bytes)| InputKind::HistoryJson { index, bytes }).collect()
    } else {
        vec![InputKind::HistoryFrames(range)]
    }
}
