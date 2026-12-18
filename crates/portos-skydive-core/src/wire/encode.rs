//! Encoding: an [`Out`] as the compact JSON the reference client sends, key order included.

use core::fmt::Write;

use super::types::{ClientError, CommandResult, HeldKeys, InputNack, MemoryUpdated, Out, ReviewOutcome, TelemetryRecord, UpdateOutcome};
use crate::bounded::{ArenaRead, ArenaRef, BumpArena};
use crate::time::{MonoTime, NS_PER_S, NS_PER_US};

/// Below this a character is a control character JSON must escape (RFC 8259 §7).
const FIRST_UNESCAPED: u32 = 0x20;
/// Microseconds in a second.
const US_PER_S: u64 = NS_PER_S / NS_PER_US;
/// The most bytes one character takes in UTF-8.
const UTF8_MAX: usize = 4;
/// A new event's buffer: most events fit without growing.
const EVENT_CAPACITY: usize = 160;

/// Writes JSON to any `fmt::Write`; the first failed write is remembered and the rest are skipped.
struct Json<'w, W: Write> {
    s: &'w mut W,
    ok: bool,
}

impl<W: Write> Json<'_, W> {
    fn raw(&mut self, s: &str) {
        self.ok = self.ok && self.s.write_str(s).is_ok();
    }

    fn ch(&mut self, c: char) {
        self.ok = self.ok && self.s.write_char(c).is_ok();
    }

    fn fmt(&mut self, args: core::fmt::Arguments<'_>) {
        self.ok = self.ok && self.s.write_fmt(args).is_ok();
    }

    /// A JSON string as Python's `json.dumps(..., ensure_ascii=False)` writes it.
    fn str(&mut self, v: &str) {
        self.ch('"');
        for ch in v.chars() {
            match ch {
                '"' => self.raw("\\\""),
                '\\' => self.raw("\\\\"),
                '\n' => self.raw("\\n"),
                '\r' => self.raw("\\r"),
                '\t' => self.raw("\\t"),
                '\u{8}' => self.raw("\\b"),
                '\u{c}' => self.raw("\\f"),
                c if u32::from(c) < FIRST_UNESCAPED => {
                    self.fmt(format_args!("\\u{:04x}", u32::from(c)));
                }
                c => self.ch(c),
            }
        }
        self.ch('"');
    }

    fn key(&mut self, k: &str) {
        self.raw(",\"");
        self.raw(k);
        self.raw("\":");
    }

    fn key_str(&mut self, k: &str, v: &str) {
        self.key(k);
        self.str(v);
    }

    fn key_u64(&mut self, k: &str, v: u64) {
        self.key(k);
        self.fmt(format_args!("{v}"));
    }

    fn arena_str(&mut self, arena: ArenaRead<'_>, r: ArenaRef) {
        self.str(&String::from_utf8_lossy(arena.get(r)));
    }

    /// Model-clock seconds with six decimals (Python `%.6f`), rounded to the microsecond.
    fn secs(&mut self, t: MonoTime) {
        let us = t.as_ns().saturating_add(NS_PER_US / 2) / NS_PER_US;
        self.fmt(format_args!("{}.{:06}", us / US_PER_S, us % US_PER_S));
    }

    fn held(&mut self, held: &HeldKeys) {
        self.ch('[');
        for (i, k) in held.as_slice().iter().enumerate() {
            if i > 0 {
                self.ch(',');
            }
            match (k.name(), k.char()) {
                (Some(name), _) => self.str(name),
                (None, Some(c)) => self.str(c.encode_utf8(&mut [0; UTF8_MAX])),
                (None, None) => self.str(""),
            }
        }
        self.ch(']');
    }
}

/// Encodes `out` as the reference does: compact JSON, `type` and `event_id` first, then the
/// fields in the order the service's other clients send them. Text referenced by `out` is read from `arena`.
#[must_use]
pub fn encode<const N: usize>(out: &Out, event_id: &str, arena: &BumpArena<N>) -> String {
    let mut s = String::with_capacity(EVENT_CAPACITY);
    // Writing to a String cannot fail.
    let _ = encode_into(out, event_id, arena.read(), &mut s);
    s
}

/// [`encode`] into any writer, such as the outbox's text arena (no allocation).
///
/// # Errors
/// The writer's error, when it runs out of room.
pub fn encode_into<W: Write>(out: &Out, event_id: &str, arena: ArenaRead<'_>, w: &mut W) -> core::fmt::Result {
    let mut j = Json { s: w, ok: true };
    j.raw("{\"type\":");
    j.str(out.type_name());
    j.key_str("event_id", event_id);
    match out {
        Out::Telemetry(rec) => telemetry(&mut j, rec),
        Out::MemoryUpdated(m) => memory_updated(&mut j, m, arena),
        Out::CommandResult(r) => command_result(&mut j, r, None, arena),
        Out::ReviewResult { result, review } => {
            // The review is the output: a review result carries no other (spec 5.4 rule 6).
            debug_assert!(result.output.is_none(), "a review result has no other output");
            command_result(&mut j, result, Some(*review), arena);
        }
        Out::InputNack(n) => nack(&mut j, n),
        Out::InputText { text, source } => {
            j.key_str("submission_id", event_id);
            j.key_str("source", source.as_str());
            j.key("text");
            j.arena_str(arena, *text);
        }
        Out::ToolResult { call_id, status, output } => {
            j.key_str("call_id", call_id.as_str());
            j.key_str("status", status.as_str());
            j.key("output");
            j.arena_str(arena, *output);
        }
        Out::SessionClose => {}
        Out::ClientError(e) => client_error(&mut j, e, arena),
        Out::AttachmentUnavailable(a) => {
            j.key_str("transfer_id", a.transfer_id.as_str());
            j.key_str("attachment_id", a.attachment_id.as_str());
        }
    }
    j.raw("}");
    if j.ok { Ok(()) } else { Err(core::fmt::Error) }
}

fn telemetry<W: Write>(j: &mut Json<'_, W>, rec: &TelemetryRecord) {
    let (kind, observed_at) = match rec {
        TelemetryRecord::Startup { observed_at, .. } => ("startup", observed_at),
        TelemetryRecord::Command { observed_at, .. } => ("command", observed_at),
        TelemetryRecord::Guardian { observed_at, .. } => ("guardian", observed_at),
    };
    j.raw(",\"records\":[{\"type\":");
    j.str(kind);
    j.key_u64("observed_at_ntp_ms", observed_at.0);
    j.raw(",\"data\":{");
    match rec {
        TelemetryRecord::Startup { offer_to_data_channel_open_ms, data_channel_open_to_session_created_ms, .. } => {
            j.fmt(format_args!("\"offer_to_data_channel_open_ms\":{offer_to_data_channel_open_ms}"));
            j.key_u64("data_channel_open_to_session_created_ms", *data_channel_open_to_session_created_ms);
        }
        TelemetryRecord::Command { command_id, capture, capture_to_ready_ms, ready_to_start_ms, execution_ms, .. } => {
            j.raw("\"command_id\":");
            j.str(command_id.as_str());
            j.key_u64("input_video_capture_ntp_ms", capture.0);
            j.key_u64("capture_to_ready_ms", *capture_to_ready_ms);
            j.key_u64("ready_to_start_ms", *ready_to_start_ms);
            j.key_u64("execution_ms", *execution_ms);
        }
        TelemetryRecord::Guardian { check_id, client_wait_ms, .. } => {
            j.raw("\"check_id\":");
            j.str(check_id.as_str());
            j.key_u64("client_wait_ms", *client_wait_ms);
        }
    }
    j.raw("}}]");
}

fn memory_updated<W: Write>(j: &mut Json<'_, W>, m: &MemoryUpdated, arena: ArenaRead<'_>) {
    j.key_str("update_id", m.update_id.as_str());
    j.key_str(
        "outcome",
        match m.outcome {
            UpdateOutcome::Committed => "committed",
            UpdateOutcome::Rejected => "rejected",
        },
    );
    if let Some(r) = m.revision {
        j.key_u64("revision", r.0);
    }
    if let Some(reason) = m.reason {
        j.key("reason");
        j.arena_str(arena, reason);
    }
}

fn command_result<W: Write>(j: &mut Json<'_, W>, r: &CommandResult, review: Option<ReviewOutcome>, arena: ArenaRead<'_>) {
    j.key("held_modifiers");
    j.held(&r.held);
    j.raw(",\"results\":[{\"command_id\":");
    j.str(r.command_id.as_str());
    j.key_str("status", r.status.as_str());
    if let Some(code) = r.code {
        j.key_str("code", code.as_str());
    }
    if let Some(t) = r.timestamp {
        j.key("timestamp");
        j.secs(t);
    }
    if let Some(review) = review {
        j.raw(",\"output\":{\"review\":");
        j.str(review.as_str());
        j.ch('}');
    } else if let Some(o) = r.output {
        j.key("output");
        j.arena_str(arena, o);
    }
    j.raw("}]");
}

fn nack<W: Write>(j: &mut Json<'_, W>, n: &InputNack) {
    j.raw(",\"nack\":\"NACK user-input scope=");
    j.raw(n.scope.as_str());
    j.raw(" since=");
    j.secs(n.since);
    j.raw(" latest=");
    j.secs(n.latest);
    j.raw("\"");
    j.key("held_modifiers");
    j.held(&n.held);
}

fn client_error<W: Write>(j: &mut Json<'_, W>, e: &ClientError, arena: ArenaRead<'_>) {
    j.key_str("code", e.code.as_str());
    j.key("message");
    j.arena_str(arena, e.message);
    j.key_u64("observed_at_ntp_ms", e.observed_at.0);
    if let Some(id) = e.command_id {
        j.key_str("command_id", id.as_str());
    }
}
