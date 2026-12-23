//! The worker checkpoints and finishes call diagnostics on blocking threads outside the fixed-step loop.

use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Mutex, PoisonError};
use std::time::Instant;

use portos_computer_use::call_history::{CallHistory, elapsed_ms, format_utc_ms, now_unix_ms};
use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_session::edge::ui::timings_json;
use portos_skydive_transport::connect::ConnectTimings;
use portos_skydive_transport::transport::LinkStats;
use serde_json::{Value, json};

use super::{CallStatus, SessionReport, SessionStatus, Watch};

pub(super) struct Attempt {
    writer: Mutex<Option<(CallHistory, Receiver<()>)>>,
    started_at: u64,
    start: Instant,
}

impl Attempt {
    pub(super) fn begin(history: Option<CallHistory>) -> (Self, Option<SyncSender<()>>) {
        let (started_at, start) = (now_unix_ms(), Instant::now());
        // The loop only requests a snapshot. One slot coalesces changes while the watcher writes.
        let (tx, rx) = sync_channel(1);
        let writer = history.map(|history| {
            note_write(history.begin(started_at));
            (history, rx)
        });
        let checkpoint = writer.as_ref().map(|_| tx);
        (Self { writer: Mutex::new(writer), started_at, start }, checkpoint)
    }

    pub(super) fn checkpoint(&self, watch: &Watch, initial: bool) {
        let writer = self.writer.lock().unwrap_or_else(PoisonError::into_inner);
        let Some((history, pending)) = &*writer else { return };
        if pending.try_recv().is_err() && !initial {
            return;
        }
        let status = watch.status();
        let mut fields = json!({"opened": status.opened, "timings": timings_json(&status.timings)});
        add_counts(&mut fields, Some(&status), &SessionReport::default(), &watch.link_stats());
        note_write(history.checkpoint(self.started_at, &fields));
    }

    fn summary(&self, reason: Option<&str>, opened: bool, timings: &ConnectTimings, error: Option<&RpcError>) -> Value {
        json!({
            "startedAt": format_utc_ms(self.started_at), "endedAt": format_utc_ms(now_unix_ms()),
            "durationMs": elapsed_ms(self.start.elapsed()), "reason": reason, "opened": opened,
            "timings": timings_json(timings), "error": error.map(error_fields),
        })
    }

    pub(super) fn failed(&self, error: &RpcError, timings: &ConnectTimings) {
        if let Some((history, _)) = self.writer.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let mut entry = self.summary(error_reason(error), false, timings, Some(error));
            add_counts(&mut entry, None, &SessionReport::default(), &LinkStats::default());
            note_write(history.finish(&entry));
        }
    }

    pub(super) fn finish(&self, status: &SessionStatus, report: &SessionReport) {
        if let Some((history, _)) = self.writer.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let error = if report.loop_report.is_none() { Some(loop_failed()) } else { super::end_refusal(status) };
            let mut entry = self.summary(CallStatus::reason(status), status.opened, &status.timings, error.as_ref());
            add_counts(&mut entry, Some(status), report, &report.link);
            note_write(history.finish(&entry));
        }
    }
}

fn loop_failed() -> RpcError {
    RpcError::new(error_codes::OUTCOME_UNKNOWN, "the Wifedive loop ended unexpectedly").with_data("reason", "CALL_LOOP_FAILED".into())
}

fn add_counts(entry: &mut Value, status: Option<&SessionStatus>, report: &SessionReport, l: &LinkStats) {
    entry["loop"] = status.map_or_else(|| portos_skydive_session::run_loop::LoopStats::default().to_json(), |s| s.stats.to_json());
    let t = status.map_or(&report.transport, |s| &s.transport);
    entry["transport"] = json!({
        "textsSent": t.texts_sent, "framesSent": t.frames_sent, "framesMissing": t.frames_missing,
        "afterClose": t.after_close, "forwarded": t.forwarded, "kept": t.kept, "ringFull": t.ring_full,
        "memoryUpdates": t.server.memory_updates, "spokenUpdates": t.server.spoken_updates,
        "commandBatches": t.server.command_batches, "stopBatches": t.server.stop_batches,
        "datagramsSent": l.datagrams_sent, "datagramsSendFailed": l.datagrams_send_failed,
        "datagramsReceived": l.datagrams_received, "rtpPacketsReceived": l.rtp_packets_received,
        "videoFramesSent": l.video_frames_sent, "videoFramesDropped": l.video_frames_dropped,
        "audioPacketsSent": l.audio_packets_sent, "audioPacketsReceived": l.audio_packets_received,
        "audioPacketsDropped": l.audio_packets_dropped, "messagesSent": l.messages_sent, "messagesReceived": l.messages_received,
    });
    entry["commands"] = json!({
        "succeeded": t.results_succeeded, "failed": t.results_failed,
        "skipped": t.results_skipped, "interrupted": t.results_interrupted,
    });
    entry["media"] = json!({"setup": status.map_or(&report.media, |s| &s.media).setup_json()});
}

fn error_reason(error: &RpcError) -> Option<&str> {
    error.data.as_ref().and_then(|d| d["reason"].as_str())
}

fn error_fields(error: &RpcError) -> Value {
    // Local typed labels only. Error messages and ancillary data can contain untrusted text.
    json!({"type": error.kind(), "reason": error_reason(error)})
}

fn note_write(result: Result<(), RpcError>) {
    if let Err(error) = result {
        tracing::warn!(kind = error.kind(), reason = error_reason(&error), "{}", error.message);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_missing_loop_report_keeps_only_the_typed_error_fields() {
        let err = loop_failed().with_data("context", json!("a detail to omit"));
        assert_eq!(error_fields(&err), json!({"type": "OUTCOME_UNKNOWN", "reason": "CALL_LOOP_FAILED"}));
    }

    #[test]
    fn an_entry_without_a_loop_has_every_loop_field_at_zero() {
        let mut entry = json!({});
        add_counts(&mut entry, None, &SessionReport::default(), &LinkStats::default());
        let fields = [
            "ticks",
            "lateTicks",
            "missedBoundaries",
            "wokenTicks",
            "tickP50Us",
            "tickP99Us",
            "tickMaxUs",
            "ticksOver2ms",
            "ticksOver5ms",
            "wakeLateP99Us",
            "wakeLateMaxUs",
            "wakesLateOver1ms",
            "timerFallbacks",
        ];
        let mut got: Vec<&str> = entry["loop"].as_object().unwrap().keys().map(String::as_str).collect();
        got.sort_unstable();
        let mut want = fields.to_vec();
        want.sort_unstable();
        assert_eq!(got, want);
        assert!(fields.iter().all(|f| entry["loop"][f] == 0), "{entry}");
        // No pipeline: no encoders, nothing raised.
        assert_eq!(
            entry["media"]["setup"],
            json!({"context": null, "inspect": null, "gpuPriority": null, "capture": null, "thread": {"aboveNormal": false, "unthrottled": false}})
        );
    }
}
