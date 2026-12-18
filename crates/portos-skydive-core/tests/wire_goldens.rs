//! Wire codec against the recorded goldens (Task 2): the private recordings when present
//! (`support/private_goldens.rs`; the tests that need them skip with one line otherwise), and the
//! public synthetic set (`tests/goldens-synthetic`) always.
//!
//! * Every `client_in` line is rebuilt as wire JSON (undoing the trace normalizer) and decoded.
//! * Every `client_out` line of a type the core sends is parsed into `Out`, re-encoded, normalized
//!   the way the golden recorder does, and compared as JSON values.
//! * History frames round-trip through gzip for seeded inputs at the frame-size edges.
#![allow(clippy::disallowed_methods, clippy::too_many_lines, clippy::unwrap_used, clippy::panic)]

use std::collections::BTreeMap;
use std::fs;
use std::io::Read as _;
use std::path::{Path, PathBuf};

use portos_skydive_core::bounded::{ArenaRef, BumpArena};
use portos_skydive_core::ids::{IdStr, Revision};
use portos_skydive_core::time::{MonoTime, NtpMs};
use portos_skydive_core::wire::history::{FRAME_CHUNK_MAX, FRAME_HEADER_LEN, decode_frame, encode_frames};
use portos_skydive_core::wire::types::{
    ClientError, ClientErrorCode, Command, CommandResult, DrawForm, HeldKey, HeldKeys, In, InputNack, MemoryUpdated, NackScope, Out,
    ResultCode, ResultStatus, ReviewOutcome, TaskAction, TelemetryRecord, TextSource, ToolStatus, UpdateOutcome,
};
use portos_skydive_core::wire::{decode_text, encode};
use serde_json::{Value, json};

#[path = "support/norm.rs"]
mod norm;
#[path = "support/private_goldens.rs"]
mod private_goldens;
use norm::{NTP, denormalize, normalize_out};

type Arena = BumpArena<65_536>;

fn traces(root: &Path) -> Vec<PathBuf> {
    fn walk(dir: &Path, out: &mut Vec<PathBuf>) {
        for e in fs::read_dir(dir).unwrap().flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(&p, out);
            } else if p.file_name().is_some_and(|n| n == "client-trace.jsonl") {
                out.push(p);
            }
        }
    }
    let mut v = Vec::new();
    walk(root, &mut v);
    v.sort();
    v
}

type Line = (String, String, String, Value);

/// `(trace path, signal, type, data)` for every message line of the traces under `root`.
fn lines(root: &Path) -> Vec<Line> {
    let mut out = Vec::new();
    for p in traces(root) {
        let name = p.to_string_lossy().replace('\\', "/");
        for line in fs::read_to_string(&p).unwrap().lines().filter(|l| !l.trim().is_empty()) {
            let v: Value = serde_json::from_str(line).unwrap();
            let (Some(sig), Some(ty)) = (v["signal"].as_str(), v["type"].as_str()) else { continue };
            if sig == "client_in" || sig == "client_out" {
                out.push((name.clone(), sig.to_string(), ty.to_string(), v["data"].clone()));
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// client_in: undo the normalizer
// ---------------------------------------------------------------------------------------------

fn in_type(m: &In) -> &'static str {
    match m {
        In::SessionCreated(_) => "session.created",
        In::Commands(_) => "computer.commands",
        In::InspectStarted { .. } => "computer.inspect.started",
        In::SafetyStarted { .. } => "computer.safety.started",
        In::SafetyFinished { .. } => "computer.safety.finished",
        In::LabelUpdated { .. } => "computer.label.updated",
        In::MemoryUpdate(_) => "memory.update",
        In::HistoryRequest(_) => "memory.history.request",
        In::AttachmentRequest { .. } => "memory.attachment.request",
        In::AttachmentChunk(_) => "memory.attachment.chunk",
        In::AttachmentUnavailable(_) => "memory.attachment.unavailable",
        In::ToolCall { .. } => "tool.call",
        In::InputAccepted { .. } => "input.accepted",
        In::TelemetryFrame { .. } => "telemetry.frame",
        In::Error(_) => "error",
        In::SessionClosed { .. } => "session.closed",
        In::AudioClear => "audio_clear",
    }
}

/// The wire `type` a decoded command came from.
fn command_type(c: &Command) -> String {
    let s = match c {
        Command::Move { .. } => "computer.move",
        Command::Click { .. } => "computer.click",
        Command::Drag { .. } => "computer.drag",
        Command::Press { .. } => "computer.press",
        Command::Hold { .. } => "computer.hold",
        Command::Release => "computer.release",
        Command::Text { .. } => "computer.text",
        Command::Hotkey { .. } => "computer.hotkey",
        Command::Scroll { .. } => "computer.scroll",
        Command::Sleep { .. } => "computer.sleep",
        Command::Wait { .. } => "computer.wait",
        Command::Stop => "computer.stop",
        Command::Hangup => "computer.hangup",
        Command::Inspect => "computer.inspect",
        Command::Confirm { .. } => "computer.confirm",
        Command::ConfirmCancel => "computer.confirm.cancel",
        Command::Ink(_) => "computer.ink",
        Command::Draw { form, .. } => match form {
            DrawForm::Box => "computer.box",
            DrawForm::Fill => "computer.fill",
            DrawForm::Rect => "computer.rect",
            DrawForm::Line => "computer.line",
            DrawForm::Circle => "computer.circle",
            DrawForm::Arc => "computer.arc",
            DrawForm::Polyline => "computer.polyline",
            DrawForm::Label => "computer.label",
            DrawForm::Canvas => "computer.canvas",
            DrawForm::Platter => "computer.platter",
        },
        Command::Angle { .. } => "computer.angle",
        Command::AnnotationsClear => "computer.annotations.clear",
        Command::CanvasList => "computer.canvas.list",
        Command::Task { action, .. } => match action {
            TaskAction::Activate => "computer.task.activate",
            TaskAction::Dismiss => "computer.task.dismiss",
            TaskAction::Finish => "computer.task.finish",
        },
        Command::Unknown { type_name } | Command::Invalid { type_name } => return type_name.as_str().to_string(),
    };
    s.to_string()
}

/// The private recordings' lines, or `None` (the test skips) when they are absent.
fn private_lines() -> Option<Vec<Line>> {
    let root = private_goldens::require()?;
    assert_eq!(traces(&root).len(), 33, "fixture traces");
    Some(lines(&root))
}

fn synthetic_lines() -> Vec<Line> {
    let root = private_goldens::synthetic_dir();
    assert_eq!(traces(&root).len(), 3, "synthetic traces");
    lines(&root)
}

/// What decoding every `client_in` line found.
struct Decoded {
    counts: BTreeMap<String, usize>,
    unknown: usize,
    invalid: usize,
    chunks: usize,
}

#[test]
fn every_client_in_line_decodes() {
    let Some(lines) = private_lines() else { return };
    let d = decode_all(lines);
    assert_eq!(d.counts.values().sum::<usize>(), 3712, "client_in lines in the fixtures");
    assert_eq!(d.unknown, 1, "computer.not.a.real.command");
    assert_eq!(d.invalid, 0, "no golden command is malformed");
    assert_eq!(d.chunks, 2);
}

#[test]
fn every_synthetic_client_in_line_decodes() {
    let d = decode_all(synthetic_lines());
    assert_eq!(d.counts.values().sum::<usize>(), 19, "client_in lines in the synthetic set");
    assert_eq!((d.unknown, d.invalid, d.chunks), (0, 0, 0));
}

fn decode_all(lines: Vec<Line>) -> Decoded {
    let mut counts: BTreeMap<String, usize> = BTreeMap::new();
    let (mut updates, mut unknown, mut invalid, mut chunks) = (0usize, 0usize, 0usize, 0usize);
    let mut arena = Box::new(Arena::new());
    for (trace, sig, ty, data) in lines {
        if sig != "client_in" {
            continue;
        }
        let mut obj = data.as_object().cloned().unwrap_or_default();
        obj.insert("type".into(), json!(ty));
        let mut v = Value::Object(obj);
        denormalize(&mut v);
        let text = serde_json::to_string(&v).unwrap();
        arena.reset();
        let m = decode_text(&text, &mut *arena).unwrap_or_else(|e| panic!("{trace}: {ty} rejected: {e:?}\n{text}"));
        assert_eq!(in_type(&m), ty, "{trace}");
        match m {
            In::Commands(b) => {
                let want = data["updates"].as_array().unwrap();
                assert_eq!(b.updates.len(), want.len(), "{trace}");
                assert_eq!(b.batch_seq.0, data["batch_seq"].as_u64().unwrap());
                for (u, w) in b.updates.iter(&arena).zip(want) {
                    updates += 1;
                    assert_eq!(u.command_id.as_str(), w["command_id"].as_str().unwrap());
                    assert_eq!(u.capture.is_some(), w.get("has_capture_ts").is_some(), "{trace}");
                    if let Some(c) = &u.command {
                        assert_eq!(command_type(c), w["command"]["type"].as_str().unwrap(), "{trace}: decoded variant");
                    }
                    match u.command {
                        Some(Command::Unknown { type_name }) => {
                            unknown += 1;
                            assert_eq!(type_name.as_str(), w["command"]["type"].as_str().unwrap());
                        }
                        Some(Command::Invalid { type_name }) => {
                            invalid += 1;
                            println!("invalid command in {trace}: {} {}", type_name.as_str(), w["command"]);
                        }
                        Some(_) | None => {}
                    }
                }
            }
            In::MemoryUpdate(mu) => {
                if let Some(c) = mu.chunk {
                    chunks += 1;
                    assert_eq!(c.data.slice(&text, &arena).map(str::len), Some(172), "{trace}");
                }
                if let Some(u) = mu.update {
                    let body: Value = serde_json::from_str(u.body.slice(&text, &arena).unwrap()).unwrap();
                    assert_eq!(body, v["update"], "{trace}: the body span is the update object");
                }
            }
            In::SessionCreated(_)
            | In::InspectStarted { .. }
            | In::SafetyStarted { .. }
            | In::SafetyFinished { .. }
            | In::LabelUpdated { .. }
            | In::HistoryRequest(_)
            | In::AttachmentRequest { .. }
            | In::AttachmentChunk(_)
            | In::AttachmentUnavailable(_)
            | In::ToolCall { .. }
            | In::InputAccepted { .. }
            | In::TelemetryFrame { .. }
            | In::Error(_)
            | In::SessionClosed { .. }
            | In::AudioClear => {}
        }
        *counts.entry(ty).or_default() += 1;
    }
    for (ty, n) in &counts {
        println!("client_in  {ty:<32} {n:>5} decoded");
    }
    println!("client_in  {updates} command updates ({unknown} unknown, {invalid} invalid), {chunks} memory chunks");
    Decoded { counts, unknown, invalid, chunks }
}

// ---------------------------------------------------------------------------------------------
// client_out: golden -> Out -> encode -> normalize -> compare
// ---------------------------------------------------------------------------------------------

fn id(v: &Value) -> Option<IdStr> {
    IdStr::new(v.as_str()?).ok()
}

fn ntp(v: &Value) -> NtpMs {
    NtpMs(v.as_u64().unwrap_or(NTP))
}

fn text(arena: &mut Arena, v: &Value) -> Option<ArenaRef> {
    arena.alloc_str(v.as_str()?).ok()
}

fn held(v: &Value) -> Option<HeldKeys> {
    let mut h = HeldKeys::new();
    for k in v.as_array()? {
        h.push(HeldKey::from_name(k.as_str()?)?).ok()?;
    }
    Some(h)
}

/// Seconds (as the golden prints them) to model-clock nanoseconds.
fn secs(s: &str) -> Option<MonoTime> {
    let (whole, frac) = s.split_once('.').unwrap_or((s, ""));
    let mut frac = frac.to_string();
    if frac.len() > 9 {
        return None;
    }
    while frac.len() < 9 {
        frac.push('0');
    }
    let ns = whole.parse::<u64>().ok()?.checked_mul(1_000_000_000)?.checked_add(frac.parse::<u64>().ok()?)?;
    Some(MonoTime(ns))
}

/// The test's reading of a golden `client_out` line; `None` when it is not a valid message.
fn parse_out(ty: &str, d: &Value, arena: &mut Arena) -> Option<Out> {
    Some(match ty {
        "telemetry.report" => {
            let recs = d["records"].as_array()?;
            let [r] = recs.as_slice() else { return None };
            let data = &r["data"];
            let observed_at = ntp(&r["observed_at_ntp_ms"]);
            Out::Telemetry(match r["type"].as_str()? {
                "startup" => TelemetryRecord::Startup {
                    observed_at,
                    offer_to_data_channel_open_ms: data["offer_to_data_channel_open_ms"].as_u64()?,
                    data_channel_open_to_session_created_ms: data["data_channel_open_to_session_created_ms"].as_u64()?,
                },
                "command" => TelemetryRecord::Command {
                    observed_at,
                    command_id: id(&data["command_id"])?,
                    capture: ntp(&data["input_video_capture_ntp_ms"]),
                    capture_to_ready_ms: data["capture_to_ready_ms"].as_u64()?,
                    ready_to_start_ms: data["ready_to_start_ms"].as_u64()?,
                    execution_ms: data["execution_ms"].as_u64()?,
                },
                "guardian" => TelemetryRecord::Guardian {
                    observed_at,
                    check_id: id(&data["check_id"])?,
                    client_wait_ms: data["client_wait_ms"].as_u64()?,
                },
                _ => return None,
            })
        }
        "memory.updated" => Out::MemoryUpdated(MemoryUpdated {
            update_id: id(&d["update_id"])?,
            outcome: match d["outcome"].as_str()? {
                "committed" => UpdateOutcome::Committed,
                "rejected" => UpdateOutcome::Rejected,
                _ => return None,
            },
            revision: d.get("revision").and_then(Value::as_u64).map(Revision),
            reason: text(arena, &d["reason"]),
        }),
        "computer.command.results" => {
            let [r] = d["results"].as_array()?.as_slice() else { return None };
            let code = match r.get("code").and_then(Value::as_str) {
                None => None,
                Some("stale_context") => Some(ResultCode::StaleContext),
                Some("user_input") => Some(ResultCode::UserInput),
                Some("invalid_command") => Some(ResultCode::InvalidCommand),
                Some("execution_failed") => Some(ResultCode::ExecutionFailed),
                Some("inspection_timeout") => Some(ResultCode::InspectionTimeout),
                Some("inspection_pending") => Some(ResultCode::InspectionPending),
                Some("review_cancelled") => Some(ResultCode::ReviewCancelled),
                Some("no_more_detail") => Some(ResultCode::NoMoreDetail),
                Some(_) => return None,
            };
            let review = match r["output"]["review"].as_str() {
                None => None,
                Some("continued") => Some(ReviewOutcome::Continued),
                Some("elapsed") => Some(ReviewOutcome::Elapsed),
                Some(_) => return None,
            };
            let result = CommandResult {
                held: held(&d["held_modifiers"])?,
                command_id: id(&r["command_id"])?,
                status: match r["status"].as_str()? {
                    "succeeded" => ResultStatus::Succeeded,
                    "failed" => ResultStatus::Failed,
                    "skipped" => ResultStatus::Skipped,
                    "interrupted" => ResultStatus::Interrupted,
                    _ => return None,
                },
                code,
                timestamp: (r.get("has_timestamp") == Some(&Value::Bool(true))).then_some(MonoTime(235_623_577_000)),
                output: if review.is_some() { None } else { text(arena, &r["output"]) },
            };
            match review {
                Some(review) => Out::ReviewResult { result, review },
                None => Out::CommandResult(result),
            }
        }
        "computer.input.nack" => {
            let s = d["nack"].as_str()?.strip_prefix("NACK user-input ")?;
            let mut scope = None;
            let (mut since, mut latest) = (None, None);
            for part in s.split(' ') {
                match part.split_once('=')? {
                    ("scope", "pointer") => scope = Some(NackScope::Pointer),
                    ("scope", "keyboard") => scope = Some(NackScope::Keyboard),
                    ("scope", "all") => scope = Some(NackScope::All),
                    ("since", t) => since = secs(t),
                    ("latest", t) => latest = secs(t),
                    _ => return None,
                }
            }
            Out::InputNack(InputNack { scope: scope?, since: since?, latest: latest?, held: held(&d["held_modifiers"])? })
        }
        "input.text.append" => Out::InputText {
            text: text(arena, &d["text"])?,
            source: match d["source"].as_str()? {
                "typed" => TextSource::Typed,
                "spoken_summary" => TextSource::SpokenSummary,
                _ => return None,
            },
        },
        "tool.result.submit" => Out::ToolResult {
            call_id: id(&d["call_id"])?,
            status: match d["status"].as_str()? {
                "succeeded" => ToolStatus::Succeeded,
                "failed" => ToolStatus::Failed,
                _ => return None,
            },
            output: text(arena, &d["output"])?,
        },
        "session.close" => Out::SessionClose,
        "client.error" => Out::ClientError(ClientError {
            code: match d["code"].as_str()? {
                "command_failed" => ClientErrorCode::CommandFailed,
                _ => return None,
            },
            message: text(arena, &d["message"])?,
            command_id: id(&d["command_id"]),
            observed_at: ntp(&d["observed_at_ntp_ms"]),
        }),
        _ => return None,
    })
}

fn nack_numbers(d: &Value) -> Option<(String, f64, f64)> {
    let s = d["nack"].as_str()?;
    let field = |k: &str| s.split(' ').find_map(|p| p.strip_prefix(k)).map(str::to_string);
    Some((field("scope=")?, field("since=")?.parse().ok()?, field("latest=")?.parse().ok()?))
}

/// What re-encoding every `client_out` line found: matched per type, deviations, review outcomes.
struct Reencoded {
    checked: BTreeMap<String, usize>,
    deviations: BTreeMap<String, usize>,
    reviews: BTreeMap<String, usize>,
}

fn counts(pairs: &[(&str, usize)]) -> BTreeMap<String, usize> {
    pairs.iter().map(|(k, v)| ((*k).to_string(), *v)).collect()
}

#[test]
fn every_client_out_line_reencodes() {
    let Some(lines) = private_lines() else { return };
    let r = reencode_all(lines);
    // model-confirm-hangup-158: one review elapsed, one continued, both as `Out::ReviewResult`.
    assert_eq!(r.reviews, counts(&[("continued", 1), ("elapsed", 1)]));
    let want = counts(&[
        ("client.error", 1),
        ("computer.command.results", 400),
        ("computer.input.nack", 148),
        ("input.text.append", 38),
        ("memory.updated", 2664),
        ("session.close", 32),
        ("telemetry.report", 343),
        ("tool.result.submit", 2),
    ]);
    assert_eq!(r.checked, want);
    assert_eq!(r.deviations.values().sum::<usize>(), 149);
}

#[test]
fn every_synthetic_client_out_line_reencodes() {
    let r = reencode_all(synthetic_lines());
    let want = counts(&[
        ("computer.command.results", 4),
        ("input.text.append", 3),
        ("memory.updated", 6),
        ("session.close", 3),
        ("telemetry.report", 7),
    ]);
    assert_eq!(r.checked, want);
    assert!(r.deviations.is_empty() && r.reviews.is_empty());
}

fn reencode_all(lines: Vec<Line>) -> Reencoded {
    let mut checked: BTreeMap<String, usize> = BTreeMap::new();
    let mut deviations: BTreeMap<String, usize> = BTreeMap::new();
    let mut reviews: BTreeMap<String, usize> = BTreeMap::new();
    let mut arena = Box::new(Arena::new());
    for (trace, sig, ty, data) in lines {
        if sig != "client_out" {
            continue;
        }
        arena.reset();
        if ty == "computer.command.results" && data["results"][0]["output"].is_object() {
            *reviews.entry(data["results"][0]["output"]["review"].as_str().unwrap().to_string()).or_default() += 1;
        }
        let event_id = data["event_id"].as_str().unwrap().to_string();
        let Some(out) = parse_out(&ty, &data, &mut arena) else {
            // memory.updated with null update_id/outcome: a deliberately broken probe the server rejected.
            assert!(trace.contains("failure-modes/recordings/minimal-memory-updated-139"), "{trace}: unparsed {ty} {data}");
            assert_eq!(ty, "memory.updated");
            *deviations.entry(format!("{ty} (null update_id probe, not encodable)")).or_default() += 1;
            continue;
        };
        assert_eq!(out.type_name(), ty);
        let wire = encode(&out, &event_id, &arena);
        let mut got: Value = serde_json::from_str(&wire).unwrap();
        assert_eq!(got["type"], json!(ty));
        got.as_object_mut().unwrap().remove("type");
        normalize_out(&mut got);
        if got != data && ty == "computer.input.nack" {
            // The probe NACKs carry two-decimal times the server refused (invalid_event); the core
            // writes %.6f like the shipped app. Same scope and same instants.
            assert!(trace.contains("failure-modes/recordings/malformed-nack-invalid-event"), "{trace}");
            let (gs, g1, g2) = nack_numbers(&got).unwrap();
            let (ws, w1, w2) = nack_numbers(&data).unwrap();
            assert_eq!(gs, ws);
            assert!((g1 - w1).abs() < 1e-9 && (g2 - w2).abs() < 1e-9, "{trace}: {wire}");
            assert_eq!(got["held_modifiers"], data["held_modifiers"]);
            *deviations.entry(format!("{ty} (since/latest printed %.6f)")).or_default() += 1;
            *checked.entry(ty).or_default() += 1;
            continue;
        }
        assert_eq!(got, data, "{trace}: {ty}\nwire:   {wire}");
        *checked.entry(ty).or_default() += 1;
    }
    for (ty, n) in &checked {
        println!("client_out {ty:<32} {n:>5} re-encoded and matched");
    }
    for (what, n) in &deviations {
        println!("client_out deviation: {what}: {n}");
    }
    Reencoded { checked, deviations, reviews }
}

#[test]
fn parse_out_reads_a_scope_all_nack_and_a_review_result() {
    // No golden has `scope=all` (spec 5.2: a mouse button, drag, wheel or gesture), so this line is ours.
    let mut arena = Box::new(Arena::new());
    let nack = json!({"event_id": "evt:1", "nack": "NACK user-input scope=all since=12.000000 latest=12.533333",
        "held_modifiers": ["shift"]});
    let review = json!({"event_id": "evt:2", "held_modifiers": [],
        "results": [{"command_id": "cmd:1", "status": "succeeded", "has_timestamp": true, "timestamp_class": "positive_float",
            "output": {"review": "continued"}}]});
    for (ty, line) in [("computer.input.nack", nack), ("computer.command.results", review)] {
        let out = parse_out(ty, &line, &mut arena).unwrap();
        match out {
            Out::InputNack(n) => assert_eq!(n.scope, NackScope::All),
            Out::ReviewResult { review, result } => assert_eq!((review, result.output), (ReviewOutcome::Continued, None)),
            _ => panic!("{out:?}"),
        }
        let mut got: Value = serde_json::from_str(&encode(&out, line["event_id"].as_str().unwrap(), &arena)).unwrap();
        got.as_object_mut().unwrap().remove("type");
        normalize_out(&mut got);
        assert_eq!(got, line);
    }
}

// ---------------------------------------------------------------------------------------------
// History frames
// ---------------------------------------------------------------------------------------------

struct SplitMix64(u64);

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^ (z >> 31)
    }
}

fn input(seed: u64, len: usize, compressible: bool) -> Vec<u8> {
    let mut rng = SplitMix64(seed);
    let alphabet = b"{}[]\":,abcdefghij0123456789 ";
    (0..len)
        .map(|_| {
            let r = rng.next();
            if compressible { alphabet[usize::try_from(r % 28).unwrap()] } else { r.to_le_bytes()[0] }
        })
        .collect()
}

#[test]
fn history_frames_round_trip() {
    let mut frames_total = 0;
    for (i, &len) in [0usize, 1, 32_767, 32_768, 32_769, 200_000].iter().enumerate() {
        for compressible in [false, true] {
            let seed = 0x5EED_0000 + u64::try_from(i).unwrap();
            let raw = input(seed, len, compressible);
            let origin = Revision(11_144 + seed);
            let page = u64::try_from(i).unwrap();
            let frames = encode_frames(origin, page, &raw).unwrap();
            let count = frames.len();
            assert!(count >= 1);
            let mut gz = Vec::new();
            for (k, f) in frames.iter().enumerate() {
                let h = decode_frame(f).unwrap();
                assert_eq!((h.origin, h.page), (origin, page));
                assert_eq!(usize::try_from(h.chunk_index).unwrap(), k);
                assert_eq!(usize::try_from(h.chunk_count).unwrap(), count);
                let payload = &f[FRAME_HEADER_LEN..];
                assert_eq!(payload.len(), usize::try_from(h.payload_len).unwrap());
                if k + 1 < count {
                    assert_eq!(payload.len(), FRAME_CHUNK_MAX, "only the last slice is short");
                } else {
                    assert!(!payload.is_empty() && payload.len() <= FRAME_CHUNK_MAX);
                }
                gz.extend_from_slice(payload);
            }
            let mut back = Vec::new();
            flate2::read::GzDecoder::new(gz.as_slice()).read_to_end(&mut back).unwrap();
            assert_eq!(back, raw, "len {len} compressible {compressible}");
            if !compressible && len > FRAME_CHUNK_MAX {
                assert!(count >= len / FRAME_CHUNK_MAX, "random data does not shrink");
            }
            frames_total += count;
        }
    }
    println!("history: 12 inputs round-tripped through {frames_total} frames");
}
