use serde_json::{Value, json};

pub(super) fn diagnostic_type(kind: &Value) -> Value {
    // The event type itself comes from the remote peer. Restrict the diagnostic trace to protocol
    // identifiers, even if a malformed request put something sensitive in its type.
    match kind.as_str() {
        Some(
            "session.created"
            | "session.updated"
            | "session.close"
            | "session.closed"
            | "session.update"
            | "telemetry.report"
            | "memory.history.request"
            | "memory.history.page"
            | "memory.history.delta"
            | "memory.history.done"
            | "memory.update"
            | "memory.updated"
            | "computer.commands"
            | "computer.command.results"
            | "computer.input.nack"
            | "computer.inspect"
            | "computer.inspect.started"
            | "computer.safety.started"
            | "computer.safety.finished"
            | "computer.label.updated"
            | "memory.attachment.request"
            | "memory.attachment.chunk"
            | "memory.attachment.unavailable"
            | "telemetry.frame"
            | "input.text.append"
            | "input.accepted"
            | "input.transcript"
            | "output.transcript"
            | "audio_clear"
            | "client.error"
            | "tool.call"
            | "tool.result.submit"
            | "response.created"
            | "response.done"
            | "error",
        ) => kind.clone(),
        _ => Value::Null,
    }
}

pub(super) fn diagnostic_data(data: &Value, bytes: usize) -> Value {
    let mut safe = diagnostic_fields(data);
    safe["bytes"] = json!(bytes);
    for key in ["results", "updates", "records"] {
        if let Some(values) = data[key].as_array() {
            safe[key] = json!(values.iter().map(diagnostic_fields).collect::<Vec<_>>());
        }
    }
    safe
}

fn diagnostic_fields(data: &Value) -> Value {
    let mut safe = json!({});
    for key in ["event_id", "client_event_id", "submission_id", "command_id", "update_id"] {
        if let Some(id) = data[key].as_str()
            && id.split_once(':').is_some_and(|(prefix, n)| matches!(prefix, "evt" | "cmd" | "upd") && n.parse::<usize>().is_ok())
        {
            safe[key] = json!(id);
        }
    }
    for key in ["batch_seq", "origin_revision", "page_index", "state_revision", "input_video_capture_ntp_ms"] {
        if let Some(n) = data[key].as_u64() {
            safe[key] = json!(n);
        }
    }
    if let Some(status @ ("succeeded" | "failed" | "skipped" | "interrupted")) = data["status"].as_str() {
        safe["status"] = json!(status);
    }
    for key in [
        "offer_to_data_channel_open_ms",
        "data_channel_open_to_session_created_ms",
        "capture_to_ready_ms",
        "ready_to_start_ms",
        "execution_ms",
    ] {
        if let Some(ms) = data["data"][key].as_f64() {
            safe["data"][key] = json!(ms);
        }
    }
    safe
}
