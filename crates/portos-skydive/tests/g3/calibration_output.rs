//! Output shared by both model calibration runs. The transcript stays in memory for scoring.

use std::io::{self, Write};
use std::path::Path;

use portos_skydive_core::input::bus::CloseReason;
use serde_json::{Value, json};

pub const TRACE_FILE: &str = "client-trace.jsonl";

pub const fn close_label(reason: Option<CloseReason>) -> &'static str {
    match reason {
        None => "none",
        Some(CloseReason::UserStop) => "user_stop",
        Some(CloseReason::Hangup) => "hangup",
        Some(CloseReason::ProtocolError) => "protocol_error",
        Some(CloseReason::ClientOverloaded(_)) => "client_overloaded",
        Some(CloseReason::StoreUnreadable) => "store_unreadable",
        Some(CloseReason::ConnectionLost | CloseReason::TransportOverflow(_)) => "connection_lost",
        Some(CloseReason::HandshakeTimeout(_)) => "handshake_timeout",
        Some(CloseReason::Server(_)) => "server_closed",
    }
}

fn trace_line(line: &Value) -> Option<Value> {
    let data = &line["data"];
    let (kind, measurements) = match (line["signal"].as_str()?, line["type"].as_str()?) {
        ("observation", "inspect_armed") => ("inspect_armed", json!({"request": data["request"].as_u64()})),
        ("observation", "inspect_candidate") => (
            "inspect_candidate",
            json!({
                "request": data["request"].as_u64(), "rtp_time": data["rtp_time"].as_u64(),
                "capture": data["capture"].as_u64(), "idr": data["idr"].as_bool(),
                "w": data["sps"]["w"].as_u64(), "h": data["sps"]["h"].as_u64(), "level": data["sps"]["level"].as_u64(),
            }),
        ),
        ("observation", "video_written") => ("video_written", json!({"rtp_time": data["rtp_time"].as_u64()})),
        ("observation", "wheel") => ("wheel", json!({"delta": data["delta"].as_i64(), "vertical": data["vertical"].as_bool()})),
        ("client_in", "computer.inspect.started") => ("inspect_started", json!({"capture": data["input_video_capture_ntp_ms"].as_u64()})),
        ("client_in", "session.closed") => ("server_closed", json!({})),
        _ => return None,
    };
    Some(json!({"dt_ms": line["dt_ms"].as_f64(), "signal": "calibration", "type": kind, "data": measurements}))
}

/// Checks the exact output and trace before either is written. No raw log data enters the trace.
pub fn emit(
    dir: &Path,
    writer: &mut impl Write,
    summary: &str,
    close: Option<CloseReason>,
    trace: &[Value],
    logs: &[u8],
    secrets: &[&str],
) -> io::Result<()> {
    let lines: Vec<_> = trace.iter().filter_map(trace_line).collect();
    let jsonl = super::jsonl(&lines);
    let output = format!("{summary}\nclose: {}; trace written\n", close_label(close));
    for surface in [output.as_str(), jsonl.as_str(), String::from_utf8_lossy(logs).as_ref()] {
        assert!(!secrets.iter().any(|s| !s.is_empty() && surface.contains(s)), "calibration output contained a secret");
        assert!(!surface.contains("rtc_") && !surface.contains("Bearer"), "calibration output contained a credential marker");
    }
    std::fs::write(dir.join(TRACE_FILE), jsonl)?;
    writer.write_all(output.as_bytes())
}
