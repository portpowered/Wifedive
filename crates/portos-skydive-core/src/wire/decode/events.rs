//! The small server events whose fields the reference's decoder requires (plan 8.5, M8): a
//! refusal here is [`RejectReason::BadEvent`], which closes the session `protocol_error`.

use super::super::json::Val;
use super::super::types::{Delivery, In, RejectReason, Rejected};
use super::{Obj, opt_id, opt_text, present, rej, req_id};
use crate::bounded::BumpArena;
use crate::ids::IdStr;
use crate::time::NtpMs;

/// The reference's safety `Outcome` enum.
const OUTCOMES: [&str; 4] = ["allowed", "blocked", "cancelled", "unavailable"];

/// A field rejection of an event the reference decodes strictly becomes [`RejectReason::BadEvent`]
/// (the field is named), and so does an id over 64 bytes, which we cannot keep: both close the
/// session. A full arena and the rest keep their reasons.
pub(super) const fn strict(r: Rejected) -> Rejected {
    match r.reason {
        RejectReason::MissingField(f) | RejectReason::BadField(f) => Rejected::new(RejectReason::BadEvent(f)),
        RejectReason::IdTooLong => Rejected::new(RejectReason::BadEvent("id")),
        RejectReason::InvalidJson
        | RejectReason::UnknownType
        | RejectReason::UnknownOp
        | RejectReason::ArenaFull
        | RejectReason::Oversized
        | RejectReason::BadBatch(_)
        | RejectReason::BadEvent(_) => r,
    }
}

const fn bad(field: &'static str) -> Rejected {
    rej(RejectReason::BadEvent(field))
}

/// The string at `key`, required and one of `allowed`.
fn one_of(o: &Obj<'_>, key: &'static str, allowed: &[&str]) -> Result<IdStr, Rejected> {
    let s = present(o, key).and_then(Val::as_str).ok_or(bad(key))?;
    if !allowed.iter().any(|a| s.eq_str(a)) {
        return Err(bad(key));
    }
    Ok(s.id()?)
}

/// `computer.inspect.started`: the capture time is required; one that is not an integer, or is
/// below 1, is nil and the event is ignored, as in the reference (`_is_strict_int`).
pub(super) fn inspect_started(o: &Obj<'_>) -> Result<In, Rejected> {
    const KEY: &str = "input_video_capture_ntp_ms";
    let t = present(o, KEY).ok_or(bad(KEY))?.as_i64();
    Ok(In::InspectStarted { capture: t.and_then(|t| u64::try_from(t).ok()).filter(|t| *t >= 1).map(NtpMs) })
}

/// `computer.safety.finished`: an outcome from the enum, and an explanation when `blocked`.
pub(super) fn safety_finished(o: &Obj<'_>) -> Result<In, Rejected> {
    let check_id = req_id(o, "check_id", "check_id").map_err(strict)?;
    let outcome = one_of(o, "outcome", &OUTCOMES).map_err(strict)?;
    if outcome.as_str() == "blocked" && present(o, "explanation").is_none_or(|e| e.as_str().is_none()) {
        return Err(bad("explanation"));
    }
    Ok(In::SafetyFinished { check_id, outcome: Some(outcome) })
}

/// `computer.label.updated`: `label_id` is required.
pub(super) fn label_updated<const N: usize>(o: &Obj<'_>, arena: &mut BumpArena<N>) -> Result<In, Rejected> {
    let label_id = req_id(o, "label_id", "label_id").map_err(strict)?;
    Ok(In::LabelUpdated { label_id, title: opt_text(o, "title", "title", arena).map_err(strict)? })
}

/// `session.closed`: a string reason is required, of any length up to the event cap. The
/// reference's `CloseReason` enum is not enforced (controller ruling, review 32): the server's own
/// reasons (`idle_timeout` and others) are shown as fixed labels, and any other as `server` (CX
/// C3). A reason longer than an id is kept as `None`, which is shown as `server` too.
pub(super) fn session_closed(o: &Obj<'_>) -> Result<In, Rejected> {
    let reason = present(o, "reason").and_then(Val::as_str).ok_or(bad("reason"))?;
    Ok(In::SessionClosed { reason: reason.id().ok(), client_event_id: opt_id(o, "client_event_id", "client_event_id").map_err(strict)? })
}

/// `input.accepted`: the reference requires `delivery == "inference_transport"`.
pub(super) fn input_accepted(o: &Obj<'_>) -> Result<In, Rejected> {
    if !present(o, "delivery").and_then(Val::as_str).is_some_and(|d| d.eq_str("inference_transport")) {
        return Err(bad("delivery"));
    }
    Ok(In::InputAccepted {
        delivery: Delivery::InferenceTransport,
        client_event_id: req_id(o, "client_event_id", "client_event_id").map_err(strict)?,
        submission_id: opt_id(o, "submission_id", "submission_id").map_err(strict)?,
    })
}
