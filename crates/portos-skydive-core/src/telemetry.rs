//! Telemetry records (C16): pure builders; the system that has the facts calls them.

use crate::bounded::Full;
use crate::effects::{Effect, OUTBOX_ARENA, OUTBOX_CAP, OUTBOX_RESERVE, OUTBOX_TEXT_RESERVE, Outbox};
use crate::ids::{BatchSeq, IdStr};
use crate::input::bus::Outcome;
use crate::latency::CommandKind;
use crate::time::{MonoTime, NS_PER_MS, Now, NtpMs};
use crate::wire::types::{CommandResult, HeldKeys, Out, ResultStatus, TelemetryRecord};

/// Whole milliseconds from `from` to `to`, truncated as the reference's `int(...)` does; zero when
/// `to` is earlier.
#[must_use]
pub const fn ms_between(from: MonoTime, to: MonoTime) -> u64 {
    to.saturating_since(from) / NS_PER_MS
}

/// The startup record (`msg_telemetry_startup`, spec F8): offer to data channel open, and data
/// channel open to `session.created`.
#[must_use]
pub const fn startup(observed_at: NtpMs, offer: MonoTime, dc_open: MonoTime, created: MonoTime) -> TelemetryRecord {
    TelemetryRecord::Startup {
        observed_at,
        offer_to_data_channel_open_ms: ms_between(offer, dc_open),
        data_channel_open_to_session_created_ms: ms_between(dc_open, created),
    }
}

/// When a command became ready, started and ended (spec 3.3, `msg_telemetry_command`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandTimes {
    /// Its capture time (`input_video_capture_ntp_ms`).
    pub capture: NtpMs,
    /// Ready: its batch arrived. On both clocks, so `capture_to_ready` is NTP to NTP.
    pub ready: MonoTime,
    pub ready_ntp: NtpMs,
    pub start: MonoTime,
    pub end: MonoTime,
}

/// What a queued command knows of its own timing until it ends (spec 3.3).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CommandClock {
    /// Its capture time; a command without one is never timed.
    pub capture: Option<NtpMs>,
    pub ready: MonoTime,
    pub ready_ntp: NtpMs,
    pub start: MonoTime,
}

impl CommandClock {
    /// Ready when its batch arrived at `at` (now is `now`); it starts no earlier.
    #[must_use]
    pub const fn ready(capture: Option<NtpMs>, at: MonoTime, now: Now) -> Self {
        let ready_ntp = NtpMs(now.ntp.0.saturating_sub(now.mono.saturating_since(at) / NS_PER_MS));
        Self { capture, ready: at, ready_ntp, start: at }
    }

    /// Its times when it ends at `end`; an inspect's are all zero (it reports when the frame was
    /// seen, not a run).
    #[must_use]
    pub fn ended(&self, end: MonoTime, inspect: bool) -> Option<CommandTimes> {
        let c = self.capture?;
        Some(if inspect {
            CommandTimes { capture: c, ready: end, ready_ntp: c, start: end, end }
        } else {
            CommandTimes { capture: c, ready: self.ready, ready_ntp: self.ready_ntp, start: self.start, end }
        })
    }
}

/// The command record that follows a command's `succeeded` result (F1, O3): capture to ready,
/// ready to start and execution, each in whole milliseconds and never negative.
#[must_use]
pub const fn command(observed_at: NtpMs, command_id: IdStr, t: &CommandTimes) -> TelemetryRecord {
    TelemetryRecord::Command {
        observed_at,
        command_id,
        capture: t.capture,
        capture_to_ready_ms: t.ready_ntp.saturating_since(t.capture),
        ready_to_start_ms: ms_between(t.ready, t.start),
        execution_ms: ms_between(t.start, t.end),
    }
}

/// A command's answer (spec 5.4, F1, O3): its result (a timestamp only on success, the code only
/// on anything else), then its command record when it succeeded and has `times`.
#[must_use]
pub fn answer(
    observed_at: NtpMs,
    command_id: IdStr,
    held: HeldKeys,
    o: Outcome,
    end: MonoTime,
    times: Option<CommandTimes>,
) -> (Out, Option<Out>) {
    let ok = o.status == ResultStatus::Succeeded;
    let result =
        CommandResult { held, command_id, status: o.status, code: o.code.filter(|_| !ok), timestamp: ok.then_some(end), output: None };
    let out = match o.review {
        Some(review) => Out::ReviewResult { result, review },
        None => Out::CommandResult(result),
    };
    (out, times.filter(|_| ok).map(|t| Out::Telemetry(command(observed_at, command_id, &t))))
}

/// The most effects one command's start and answer emit: `ReleaseAll` or its start effect, the
/// result, its record and a `client.error`.
pub const ANSWER_EFFECTS: usize = 4;
/// Text room one answer's encoded result, record and `client.error` take at most.
pub const ANSWER_TEXT: usize = 2_048;
/// The most text a command may carry: more could never be copied out with its answer, and fails.
pub const COMMAND_TEXT_MAX: usize = OUTBOX_ARENA - OUTBOX_TEXT_RESERVE - ANSWER_TEXT;
// The outbox holds its reserve for later systems and one command's answer.
const _: () = assert!(OUTBOX_CAP >= OUTBOX_RESERVE + ANSWER_EFFECTS && OUTBOX_ARENA >= OUTBOX_TEXT_RESERVE + ANSWER_TEXT);

/// How a command ended, decided before its answer goes out: the outcome, the end stamp, and the
/// `client.error` message that follows the result, if any.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Decided {
    pub outcome: Outcome,
    pub end: MonoTime,
    pub error: Option<&'static str>,
}

/// Queues a command's answer: its result, then (on success, with `times`) its record, then any
/// `client.error` (spec 5.4, F1, O3).
///
/// # Errors
/// [`Full`] when the outbox or its text arena runs out (the caller checks room first).
pub fn send_answer(now: Now, id: IdStr, held: HeldKeys, times: Option<CommandTimes>, d: Decided, outbox: &mut Outbox) -> Result<(), Full> {
    let (result, record) = answer(now.ntp, id, held, d.outcome, d.end, times);
    outbox.push(Effect::Wire(result))?;
    if let Some(record) = record {
        outbox.push(Effect::Wire(record))?;
    }
    d.error.map_or(Ok(()), |m| outbox.command_error(now.ntp, id, m))
}

/// The guardian record (`msg_telemetry_guardian`): how long the client waited between a safety
/// check's `started` and its `finished`.
#[must_use]
pub const fn guardian(observed_at: NtpMs, check_id: IdStr, started: MonoTime, finished: MonoTime) -> TelemetryRecord {
    TelemetryRecord::Guardian { observed_at, check_id, client_wait_ms: ms_between(started, finished) }
}

#[derive(Clone, Copy)]
pub enum Decode {
    InputAccepted {
        received: MonoTime,
        event: IdStr,
    },
    SpokenSummary {
        received: MonoTime,
    },
    Interrupted {
        at: MonoTime,
    },
    Start {
        received: MonoTime,
        tick: MonoTime,
    },
    End {
        batch: Option<(BatchSeq, MonoTime)>,
        ready: bool,
    },
    Admit {
        id: IdStr,
        kind: CommandKind,
        batch: BatchSeq,
        forwarded: MonoTime,
    },
    Selected {
        id: IdStr,
        forwarded: MonoTime,
        ticks_waited: u64,
    },
    Stamp,
    InspectSettled {
        elapsed_ns: u64,
    },
    // Memory applied `revision`; `received` is when its input reached the transport (or the loop).
    MemoryApplied {
        received: MonoTime,
        revision: u64,
    },
    // The store reported `revision` committed; `committed` is the store lane's stamp.
    MemoryCommitted {
        committed: MonoTime,
        revision: u64,
    },
    /// The overlay presented the drawing `id` at `at` (`ok`), or could not. Measured only.
    Presented {
        id: IdStr,
        at: MonoTime,
        ok: bool,
    },
}

#[derive(Clone, Copy)]
pub enum WaitReason {
    Outbox,
    InFlight,
    Quiet,
    Sleep,
}

impl WaitReason {
    const COUNT: usize = Self::Sleep as usize + 1;
    pub const ALL: [Self; Self::COUNT] = [Self::Outbox, Self::InFlight, Self::Quiet, Self::Sleep];
}

pub type WaitDurations = [u64; WaitReason::ALL.len()];

/// Only the driver consumes this record. The correlation key stays inside the process.
#[derive(Clone, Copy)]
pub struct CommandTrace {
    pub id: IdStr,
    /// The command's `input_video_capture_ntp_ms`, as the server sent it.
    pub capture: Option<NtpMs>,
    pub kind: CommandKind,
    pub forwarded: MonoTime,
    pub staged: MonoTime,
    pub selected: Option<MonoTime>,
    pub waits_ns: WaitDurations,
    pub ticks_waited: u64,
    pub decided: MonoTime,
    pub stale: bool,
    pub review: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn command_record_measures_each_stretch_and_clamps_at_zero() {
        let id = IdStr::new("cmd:2").unwrap();
        let t = CommandTimes {
            capture: NtpMs(1_000),
            ready: MonoTime::from_ms(50),
            ready_ntp: NtpMs(1_720),
            start: MonoTime::from_ms(50),
            end: MonoTime(353_999_999),
        };
        let want = TelemetryRecord::Command {
            observed_at: NtpMs(9),
            command_id: id,
            capture: NtpMs(1_000),
            capture_to_ready_ms: 720,
            ready_to_start_ms: 0,
            execution_ms: 303,
        };
        assert_eq!(command(NtpMs(9), id, &t), want);
        let early = CommandTimes { ready_ntp: NtpMs(900), ..t };
        assert!(matches!(command(NtpMs(9), id, &early), TelemetryRecord::Command { capture_to_ready_ms: 0, .. }));
    }

    #[test]
    fn guardian_record_counts_the_wait() {
        let id = IdStr::new("chk").unwrap();
        let r = guardian(NtpMs(1), id, MonoTime::from_ms(10), MonoTime::from_ms(260));
        assert_eq!(r, TelemetryRecord::Guardian { observed_at: NtpMs(1), check_id: id, client_wait_ms: 250 });
    }

    #[test]
    fn startup_offsets_truncate_to_whole_ms_and_never_go_negative() {
        let r = startup(NtpMs(9), MonoTime(1_000_000_000), MonoTime(1_131_999_999), MonoTime(1_131_999_999));
        assert_eq!(
            r,
            TelemetryRecord::Startup {
                observed_at: NtpMs(9),
                offer_to_data_channel_open_ms: 131,
                data_channel_open_to_session_created_ms: 0
            }
        );
        assert_eq!(ms_between(MonoTime(5_000_000), MonoTime(1)), 0);
    }
}
