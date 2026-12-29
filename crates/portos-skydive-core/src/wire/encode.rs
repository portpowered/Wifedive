//! Encoding: an [`Out`] as the compact JSON the reference client sends, key order included.
//!
//! The JSON is the protocol's: each [`Out`] becomes a [`ClientEvent`] of `skydive-protocol`, generated
//! from `api/skydive/asyncapi.json`, which borrows its text from the arena and the stack. Writing one
//! allocates nothing.

use core::fmt::Write;
use std::borrow::Cow;
use std::io;

use skydive_protocol::{
    AttachmentUnavailable, ClientErrorReport, ClientEvent, CommandOutput, CommandRecord, CommandResults, CommandTimings, GuardianRecord,
    GuardianTimings, InputTextAppend, ReviewOutput, Seconds, SessionClose, StartupRecord, StartupTimings, TelemetryReport,
    ToolResultSubmit,
};

use super::types::{HeldKeys, Out, TelemetryRecord};
use crate::bounded::{ArenaRead, ArenaRef, BumpArena, SliceWriter};
use crate::time::{MonoTime, NS_PER_US};

/// A new event's buffer: most events fit without growing.
const EVENT_CAPACITY: usize = 160;
/// Room for a refusal's text: its fixed words, the longest scope and two times.
const NACK_MAX: usize = 128;

/// JSON bytes into any `fmt::Write`. `serde_json` writes whole characters at a time.
struct TextSink<'w, W: Write>(&'w mut W);

impl<W: Write> io::Write for TextSink<'_, W> {
    fn write(&mut self, buf: &[u8]) -> io::Result<usize> {
        let text = core::str::from_utf8(buf).map_err(|_| io::ErrorKind::InvalidData)?;
        self.0.write_str(text).map_err(|_| io::ErrorKind::WriteZero)?;
        Ok(buf.len())
    }

    fn flush(&mut self) -> io::Result<()> {
        Ok(())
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
    let id = Cow::Borrowed(event_id);
    let text = |r: ArenaRef| String::from_utf8_lossy(arena.get(r));
    match out {
        Out::Telemetry(rec) => {
            let records = [telemetry(rec)];
            write(w, &ClientEvent::TelemetryReport(TelemetryReport { event_id: id, records: Cow::Borrowed(&records) }))
        }
        Out::MemoryUpdated(m) => write(
            w,
            &ClientEvent::MemoryUpdated(skydive_protocol::MemoryUpdated {
                event_id: id,
                update_id: m.update_id.as_str().into(),
                outcome: m.outcome,
                revision: m.revision.map(|r| r.0),
                reason: m.reason.map(text),
            }),
        ),
        Out::CommandResult(r) => command_result(w, id, r, r.output.map(|o| CommandOutput::Text(text(o)))),
        Out::ReviewResult { result, review } => {
            // The review is the output: a review result carries no other (spec 5.4 rule 6).
            debug_assert!(result.output.is_none(), "a review result has no other output");
            command_result(w, id, result, Some(CommandOutput::Review(ReviewOutput { review: *review })))
        }
        Out::InputNack(n) => nack(w, id, n),
        Out::InputText { text: t, source } => write(
            w,
            &ClientEvent::InputTextAppend(InputTextAppend { submission_id: id.clone(), event_id: id, source: *source, text: text(*t) }),
        ),
        Out::ToolResult { call_id, status, output } => write(
            w,
            &ClientEvent::ToolResultSubmit(ToolResultSubmit {
                event_id: id,
                call_id: call_id.as_str().into(),
                status: *status,
                output: text(*output),
            }),
        ),
        Out::SessionClose => write(w, &ClientEvent::SessionClose(SessionClose { event_id: id })),
        Out::ClientError(e) => write(
            w,
            &ClientEvent::ClientErrorReport(ClientErrorReport {
                event_id: id,
                code: e.code,
                message: text(e.message),
                observed_at_ntp_ms: e.observed_at.0,
                command_id: e.command_id.as_ref().map(|id| id.as_str().into()),
            }),
        ),
        Out::AttachmentUnavailable(a) => write(
            w,
            &ClientEvent::AttachmentUnavailable(AttachmentUnavailable {
                event_id: Some(id),
                transfer_id: a.transfer_id.as_str().into(),
                attachment_id: a.attachment_id.as_str().into(),
            }),
        ),
    }
}

fn write<W: Write>(w: &mut W, event: &ClientEvent<'_>) -> core::fmt::Result {
    serde_json::to_writer(TextSink(w), event).map_err(|_| core::fmt::Error)
}

fn telemetry(rec: &TelemetryRecord) -> skydive_protocol::TelemetryRecord<'_> {
    use skydive_protocol::TelemetryRecord as Record;
    match rec {
        TelemetryRecord::Startup { observed_at, offer_to_data_channel_open_ms, data_channel_open_to_session_created_ms } => {
            Record::Startup(StartupRecord {
                observed_at_ntp_ms: observed_at.0,
                data: StartupTimings {
                    offer_to_data_channel_open_ms: *offer_to_data_channel_open_ms,
                    data_channel_open_to_session_created_ms: *data_channel_open_to_session_created_ms,
                },
            })
        }
        TelemetryRecord::Command { observed_at, command_id, capture, capture_to_ready_ms, ready_to_start_ms, execution_ms } => {
            Record::Command(CommandRecord {
                observed_at_ntp_ms: observed_at.0,
                data: CommandTimings {
                    command_id: command_id.as_str().into(),
                    input_video_capture_ntp_ms: capture.0,
                    capture_to_ready_ms: *capture_to_ready_ms,
                    ready_to_start_ms: *ready_to_start_ms,
                    execution_ms: *execution_ms,
                },
            })
        }
        TelemetryRecord::Guardian { observed_at, check_id, client_wait_ms } => Record::Guardian(GuardianRecord {
            observed_at_ntp_ms: observed_at.0,
            data: GuardianTimings { check_id: check_id.as_str().into(), client_wait_ms: *client_wait_ms },
        }),
    }
}

/// Model-clock seconds, rounded to the microsecond; the wire has six decimals.
const fn seconds(t: MonoTime) -> Seconds {
    Seconds { micros: t.as_ns().saturating_add(NS_PER_US / 2) / NS_PER_US }
}

/// The held keys as the wire names them; the first `held.as_slice().len()` count.
fn held_names(held: &HeldKeys) -> [Cow<'static, str>; HeldKeys::CAP] {
    let mut names = [const { Cow::Borrowed("") }; HeldKeys::CAP];
    for (name, key) in names.iter_mut().zip(held.as_slice()) {
        *name = Cow::Borrowed(key.as_str());
    }
    names
}

fn command_result<W: Write>(
    w: &mut W,
    event_id: Cow<'_, str>,
    r: &super::types::CommandResult,
    output: Option<CommandOutput<'_>>,
) -> core::fmt::Result {
    let names = held_names(&r.held);
    let results = [skydive_protocol::CommandResult {
        command_id: r.command_id.as_str().into(),
        status: r.status,
        code: r.code,
        timestamp: r.timestamp.map(seconds),
        output,
    }];
    let held_modifiers = names.get(..r.held.as_slice().len()).unwrap_or_default().into();
    write(w, &ClientEvent::CommandResults(CommandResults { event_id, held_modifiers, results: Cow::Borrowed(&results) }))
}

fn nack<W: Write>(w: &mut W, event_id: Cow<'_, str>, n: &super::types::InputNack) -> core::fmt::Result {
    let mut buf = [0u8; NACK_MAX];
    let mut text = SliceWriter::new(&mut buf);
    write!(text, "NACK user-input scope={} since={} latest={}", n.scope.as_str(), seconds(n.since), seconds(n.latest))?;
    let nack = core::str::from_utf8(text.as_bytes()).map_err(|_| core::fmt::Error)?;
    let names = held_names(&n.held);
    let held_modifiers = names.get(..n.held.as_slice().len()).unwrap_or_default().into();
    write(w, &ClientEvent::InputNack(skydive_protocol::InputNack { event_id, nack: nack.into(), held_modifiers }))
}
