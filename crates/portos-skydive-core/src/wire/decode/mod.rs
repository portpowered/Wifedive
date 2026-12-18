//! Decoding: one server text message into a typed [`In`](super::types::In).
//!
//! This file routes on `type` and holds the field readers every family shares; the families live
//! beside it: [`session`] (session, server errors, attachment refs), [`memory`] (memory updates and
//! chunks, which keep spans into the text), [`commands`] (`computer.commands` batches), [`ink`]
//! (ink and the update previews) and [`events`] (the small events the reference decodes strictly).
//!
//! An event the reference's closed decoder refuses for a missing or malformed field closes the
//! session (`BadEvent`, plan 8.5, M8); a malformed command fails only itself.
//!
//! Nothing here allocates (spec 3.4): the text is read in place ([`super::json`]), ids and numbers
//! are inline, and text that is kept is copied once into the caller's arena, unescaped.

mod commands;
mod events;
mod ink;
mod memory;
mod session;

pub(crate) use memory::decode_task_changes;
pub use memory::decode_update_header;

use super::json::{self, Fields, JStr, Val};
use super::types::{HistoryRequest, HistoryStream, In, RejectReason, Rejected};
use crate::bounded::{ArenaRef, BumpArena};
use crate::ids::{IdStr, Revision};
use crate::time::NtpMs;

/// A JSON object of the text being decoded.
type Obj<'a> = Fields<'a>;

const fn rej(reason: RejectReason) -> Rejected {
    Rejected::new(reason)
}

/// Decodes one server text message. Text, points and command records go into `arena`; on a
/// rejection the arena is left as it was.
///
/// # Errors
/// [`Rejected`] with the first problem found.
pub fn decode_text<const N: usize>(text: &str, arena: &mut BumpArena<N>) -> Result<In, Rejected> {
    let mark = arena.used();
    let result = decode_inner(text, arena);
    if result.is_err() {
        arena.truncate(mark);
    }
    result
}

/// The reference's cap on every data-channel event (decoder error `oversized`, "Skydive event
/// exceeds 65,536 bytes."), whatever its type: large updates arrive as chunks of at most 32 KiB
/// (spec 3.2).
pub const EVENT_MAX: usize = 65_536;

fn decode_inner<const N: usize>(text: &str, arena: &mut BumpArena<N>) -> Result<In, Rejected> {
    // The reference checks the size first: an oversized text is `oversized`, whatever else it is.
    if text.len() > EVENT_MAX {
        return Err(rej(RejectReason::Oversized));
    }
    let o = Val::parse(text).ok().and_then(Val::object).ok_or(rej(RejectReason::InvalidJson))?;
    let o = &o;
    let ty = o.field("type").ok_or(rej(RejectReason::MissingField("type")))?;
    let mut buf = [0u8; json::text::SHORT];
    let ty = ty.as_str().ok_or(rej(RejectReason::BadField("type")))?.short(&mut buf);
    Ok(match ty {
        "session.created" => In::SessionCreated(session::session_created(o).map_err(events::strict)?),
        "computer.commands" => In::Commands(commands::commands(o, arena).map_err(commands::batch_rejected)?),
        "computer.inspect.started" => events::inspect_started(o)?,
        "computer.safety.started" => In::SafetyStarted { check_id: req_id(o, "check_id", "check_id").map_err(events::strict)? },
        "computer.safety.finished" => events::safety_finished(o)?,
        "computer.label.updated" => events::label_updated(o, arena)?,
        "memory.update" => In::MemoryUpdate(memory::memory_update(o, arena.generation()).map_err(events::strict)?),
        "memory.history.request" => In::HistoryRequest(HistoryRequest {
            origin: Revision(req_u64(o, "origin_revision", "origin_revision")?),
            page: req_u64(o, "page_index", "page_index")?,
            stream: if is_str(o, "stream", "gzip-binary-v1") {
                HistoryStream::GzipBinaryV1
            } else if o.field("stream").is_none() {
                HistoryStream::Legacy
            } else {
                HistoryStream::Other
            },
        }),
        "memory.attachment.request" => {
            In::AttachmentRequest { transfer: session::attachment_ref(o)?, update_id: opt_id(o, "update_id", "update_id")? }
        }
        "memory.attachment.chunk" => In::AttachmentChunk(memory::attachment_chunk(o, arena.generation())?),
        "memory.attachment.unavailable" => In::AttachmentUnavailable(session::attachment_ref(o)?),
        "tool.call" => {
            let name = match opt_text(o, "name", "name", arena)? {
                Some(n) => Some(n),
                None => opt_text(o, "tool", "tool", arena)?,
            };
            In::ToolCall { call_id: req_id(o, "call_id", "call_id")?, name }
        }
        "input.accepted" => events::input_accepted(o)?,
        "telemetry.frame" => In::TelemetryFrame { frame_id: present(o, "frame_id").and_then(Val::as_u64), capture: capture(o) },
        "error" => In::Error(session::server_error(o, arena).map_err(events::strict)?),
        "session.closed" => events::session_closed(o)?,
        "audio_clear" => In::AudioClear,
        _ => return Err(rej(RejectReason::UnknownType)),
    })
}

/// The value at `key`, treating `null` as absent.
fn present<'a>(o: &Obj<'a>, key: &str) -> Option<Val<'a>> {
    o.field(key)
}

/// Whether the value at `key` is the string `want`.
fn is_str(o: &Obj<'_>, key: &str, want: &str) -> bool {
    present(o, key).and_then(Val::as_str).is_some_and(|s| s.eq_str(want))
}

/// The string at `key`: `Ok(None)` when absent, `BadField(name)` when not a string.
fn opt_jstr<'a>(o: &Obj<'a>, key: &str, name: &'static str) -> Result<Option<JStr<'a>>, Rejected> {
    present(o, key).map(|v| v.as_str().ok_or(rej(RejectReason::BadField(name)))).transpose()
}

fn req_id(o: &Obj<'_>, key: &str, name: &'static str) -> Result<IdStr, Rejected> {
    let v = present(o, key).ok_or(rej(RejectReason::MissingField(name)))?;
    Ok(v.as_str().ok_or(rej(RejectReason::BadField(name)))?.id()?)
}

fn opt_id(o: &Obj<'_>, key: &str, name: &'static str) -> Result<Option<IdStr>, Rejected> {
    Ok(opt_jstr(o, key, name)?.map(JStr::id).transpose()?)
}

fn req_u64(o: &Obj<'_>, key: &str, name: &'static str) -> Result<u64, Rejected> {
    present(o, key).ok_or(rej(RejectReason::MissingField(name)))?.as_u64().ok_or(rej(RejectReason::BadField(name)))
}

fn opt_u64(o: &Obj<'_>, key: &str, name: &'static str) -> Result<Option<u64>, Rejected> {
    present(o, key).map(|v| v.as_u64().ok_or(rej(RejectReason::BadField(name)))).transpose()
}

fn req_u32(o: &Obj<'_>, key: &str, name: &'static str) -> Result<u32, Rejected> {
    u32::try_from(req_u64(o, key, name)?).map_err(|_| rej(RejectReason::BadField(name)))
}

fn opt_text<const N: usize>(o: &Obj<'_>, key: &str, name: &'static str, arena: &mut BumpArena<N>) -> Result<Option<ArenaRef>, Rejected> {
    Ok(opt_jstr(o, key, name)?.map(|s| s.alloc(arena)).transpose()?)
}

/// `input_video_capture_ntp_ms`: absent unless an integer of at least 1 (a time below 1 is nil in
/// the reference).
fn capture(o: &Obj<'_>) -> Option<NtpMs> {
    present(o, "input_video_capture_ntp_ms").and_then(Val::as_u64).filter(|t| *t >= 1).map(NtpMs)
}
