//! `session.created`, the server's `error`, and attachment references.

use super::super::types::{AttachmentRef, HistoryEcho, RejectReason, Rejected, ServerError, SessionCreated};
use super::{Obj, opt_id, opt_text, opt_u64, present, rej, req_id};
use crate::bounded::BumpArena;
use crate::ids::Revision;
use crate::wire::json::Val;

/// `session.created`; a `window_index` that is not a non-negative integer is refused (plan 8.5),
/// and the router turns any field refusal into a close.
pub(super) fn session_created(o: &Obj<'_>) -> Result<SessionCreated, Rejected> {
    let s = present(o, "session").ok_or(rej(RejectReason::MissingField("session")))?;
    let s = s.object().ok_or(rej(RejectReason::BadField("session")))?;
    let s = &s;
    let window_index = opt_u64(s, "window_index", "session.window_index")?
        .map(|w| u32::try_from(w).map_err(|_| rej(RejectReason::BadField("session.window_index"))))
        .transpose()?;
    let (history_id, history_number, history) = match present(s, "history") {
        None => (None, None, None),
        Some(h) => {
            let h = h.object().ok_or(rej(RejectReason::BadField("session.history")))?;
            let h = &h;
            let resume =
                present(h, "resume").map(|v| v.as_bool().ok_or(rej(RejectReason::BadField("session.history.resume")))).transpose()?;
            let retention_days = opt_u64(h, "retention_days", "session.history.retention_days")?;
            let remaining_items = opt_u64(h, "remaining_items", "session.history.remaining_items")?;
            let last_item_sequence = opt_u64(h, "last_item_sequence", "session.history.last_item_sequence")?;
            let echo = resume.zip(retention_days).zip(remaining_items).map(|((resume, retention_days), remaining_items)| HistoryEcho {
                resume,
                retention_days,
                remaining_items,
                last_item_sequence,
            });
            (opt_id(h, "id", "session.history.id")?, opt_u64(h, "number", "session.history.number")?, echo)
        }
    };
    let tools_count = match present(s, "tools") {
        None => 0,
        Some(t) => u32::try_from(t.as_array().ok_or(rej(RejectReason::BadField("session.tools")))?.items().count()).unwrap_or(u32::MAX),
    };
    Ok(SessionCreated {
        session_id: req_id(s, "id", "session.id")?,
        state_revision: opt_u64(s, "state_revision", "session.state_revision")?.map(Revision),
        window_index,
        history_id,
        history_number,
        history,
        tools_count,
    })
}

pub(super) fn server_error<const N: usize>(o: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<ServerError, Rejected> {
    let e = present(o, "error").ok_or(rej(RejectReason::MissingField("error")))?;
    let e = e.object().ok_or(rej(RejectReason::BadField("error")))?;
    let e = &e;
    let param = match present(e, "param").and_then(Val::as_str) {
        Some(p) => Some(p.alloc(arena)?),
        None => None,
    };
    // The reference requires `code` and `message` (plan 8.5).
    let code = req_id(e, "code", "error.code")?;
    let message = opt_text(e, "message", "error.message", arena)?.ok_or(rej(RejectReason::MissingField("error.message")))?;
    Ok(ServerError {
        kind: opt_id(e, "type", "error.type")?,
        code: Some(code),
        message: Some(message),
        param,
        client_event_id: opt_id(e, "client_event_id", "error.client_event_id")?,
    })
}

pub(super) fn attachment_ref(o: &Obj<'_>) -> Result<AttachmentRef, Rejected> {
    Ok(AttachmentRef { transfer_id: req_id(o, "transfer_id", "transfer_id")?, attachment_id: req_id(o, "attachment_id", "attachment_id")? })
}
