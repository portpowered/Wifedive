mod history;
mod media;
mod memory;

use std::fs::{self, File};
use std::io::{self, BufWriter, Write as _};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::mpsc::Receiver;
use std::time::{Duration, Instant, SystemTime};

use portos_skydive_core::wire::history::decode_frame;
use serde_json::{Value, json};

use super::redact::{Redactor, Secrets};
use super::{Data, Entry, State, View, ns};
use history::History;
use media::Wav;
use memory::{Memory, strip_payload};

const RETAIN_TRACES: usize = 10;
const MS_PER_S: f64 = 1_000.0;
const UTC_SECONDS_WIDTH: usize = 12;
const UTC_NANOS_WIDTH: usize = 9;
const TRACE_SEQUENCE_WIDTH: usize = 5;
#[cfg(feature = "test-util")]
const PARTIAL_INDEX_BYTES: usize = 9;

pub(super) struct Files {
    recording: Option<Recording>,
    trace: Option<Trace>,
}

impl Files {
    pub(super) fn open(dir: &Path, record: bool, trace: bool, cap: u64) -> io::Result<(Self, Option<PathBuf>)> {
        let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH).map_err(io::Error::other)?;
        let trace = trace.then(|| Trace::open(dir, now, cap)).transpose()?;
        let (recording, path) = if record {
            let (rec, path) = Recording::open(dir, now, cap)?;
            (Some(rec), Some(path))
        } else {
            (None, None)
        };
        Ok((Self { recording, trace }, path))
    }

    pub(super) fn run(mut self, rx: &Receiver<Entry>, view: &View, origin: Instant, secrets: Secrets) {
        let mut redact = Redactor::new(secrets);
        for (seq, entry) in rx.iter().enumerate() {
            if let Some(trace) = &mut self.trace
                && !account(trace.append(entry.at, &entry.data, &mut redact), &view.shared.trace, "trace")
            {
                self.finish_trace(view);
            }
            if let Some(rec) = &mut self.recording {
                #[cfg(feature = "test-util")]
                if matches!(&entry.data, Data::Audio { pcm, .. } if !pcm.is_empty())
                    && view.shared.partial_audio_write.swap(false, Ordering::AcqRel)
                {
                    rec.partial_index_write = Some(PARTIAL_INDEX_BYTES);
                }
                let result = rec.append(seq as u64, &entry, origin, &mut redact);
                if !matches!(result, Ok(true)) {
                    // Publish the terminal notice after the WAV is finalized and all files are closed.
                    let finalized = self.recording.take().map_or(Ok(()), |mut rec| rec.finish());
                    account(finalized.and(result), &view.shared.recording, "recording");
                }
            }
            view.shared.queued.fetch_sub(entry.bytes, Ordering::Relaxed);
        }
        self.finish_recording(view);
        self.finish_trace(view);
    }

    fn finish_trace(&mut self, view: &View) {
        if let Some(mut trace) = self.trace.take() {
            finish(trace.file.flush(), &view.shared.trace, "trace");
        }
    }

    fn finish_recording(&mut self, view: &View) {
        if let Some(mut recording) = self.recording.take() {
            finish(recording.finish(), &view.shared.recording, "recording");
        }
    }
}

fn account(result: io::Result<bool>, state: &AtomicU8, kind: &str) -> bool {
    match result {
        Ok(true) => true,
        Ok(false) => {
            state.store(State::SizeLimit as u8, Ordering::Release);
            tracing::warn!("skydive local {kind} reached the size limit");
            false
        }
        Err(e) => {
            finish(Err(e), state, kind);
            false
        }
    }
}

fn finish(result: io::Result<()>, state: &AtomicU8, kind: &str) {
    if let Err(e) = result {
        state.store(State::WriteFailed as u8, Ordering::Release);
        tracing::warn!("skydive local {kind} could not be written: {:?}", e.kind());
    } else {
        let _ = state.compare_exchange(State::Active as u8, State::Finished as u8, Ordering::Release, Ordering::Relaxed);
    }
}

// Sortable UTC Unix timestamp, with nanosecond precision and no Windows-reserved characters.
fn timestamp(now: Duration) -> String {
    format!("{:0UTC_SECONDS_WIDTH$}.{:0UTC_NANOS_WIDTH$}Z", now.as_secs(), now.subsec_nanos())
}

fn jsonl(row: &Value) -> io::Result<Vec<u8>> {
    let mut line = serde_json::to_vec(row)?;
    line.push(b'\n');
    Ok(line)
}

fn direction(incoming: bool) -> &'static str {
    if incoming { "client_in" } else { "client_out" }
}

fn line(at: u64, signal: &str, kind: Value, data: Value) -> Value {
    json!({"dt_ms": Duration::from_nanos(at).as_secs_f64() * MS_PER_S, "signal": signal, "type": kind, "data": data})
}

fn signalling(at: u64, origin: Instant, offer_ns: u64, post: &super::PostStamps) -> Value {
    let stamp = |t: Instant| ns(t.saturating_duration_since(origin));
    let attempts: Vec<_> = post
        .attempts
        .iter()
        .flatten()
        .map(|a| {
            json!({
                "request_ns": stamp(a.sent), "response_ns": a.headers.map(stamp),
                "answer_ns": a.body.map(stamp), "status": a.status,
            })
        })
        .collect();
    line(at, "client_log", json!("signalling"), json!({"offer_ns": offer_ns, "attempts": attempts}))
}

/// Why a recorded frame went out and where its time went (see `VideoSend`).
fn video_send(data: &mut Value, send: &crate::trace::VideoSend) {
    if let Some(reason) = send.reason {
        data["send_reason"] = json!(reason);
    }
    if send.postponed {
        data["postponed"] = json!(true);
    }
    if send.repeat {
        data["repeat"] = json!(true);
    }
    data["composed_mono_ns"] = json!(send.composed_mono_ns);
    if let Some(us) = send.composition_to_send_us {
        data["composition_to_send_us"] = json!(us);
    }
    data["capture_to_send_us"] = json!(send.capture_to_send_us);
    data["capture_to_encoder_us"] = json!(send.capture_to_encoder_us);
    if let Some(us) = send.composed_to_arrived_us {
        data["composed_to_arrived_us"] = json!(us);
    }
    if let Some(us) = send.arrived_to_encoder_us {
        data["arrived_to_encoder_us"] = json!(us);
    }
    data["encode_us"] = json!(send.encode_us);
    if let Some(work) = send.encoder_work_us {
        data["encoder_work_us"] = json!(work);
    }
    data["encoded_to_send_us"] = json!(send.encoded_to_send_us);
}

/// A diagnostic row. Its protocol ids (`command_id`, `update_id`) get the same call-local stand-ins
/// the redacted wire rows give them, so a row joins the message it is about.
fn diagnostic(at: u64, event: &crate::latency::e2e::Event, redact: &mut Redactor) -> Value {
    let mut data = json!(event);
    for key in ["command_id", "update_id"] {
        if let Some(id) = data[key].as_str().and_then(|id| redact.id(key, id)) {
            data[key] = id;
        }
    }
    line(at, "diagnostic", data["event"].clone(), data)
}

fn wire_text(bytes: &[u8], redact: &mut Redactor) -> (Value, Value, Option<Value>) {
    let Ok(mut value @ Value::Object(_)) = serde_json::from_slice(bytes) else {
        return (Value::Null, json!({"unparsed_len": bytes.len()}), None);
    };
    let kind = value.get("type").cloned().unwrap_or(Value::Null);
    let encoded = strip_payload(&kind, &mut value);
    if !redact.scrub(&mut value) {
        return (Value::Null, json!({"unparsed_len": bytes.len()}), None);
    }
    let kind = value.as_object_mut().and_then(|obj| obj.remove("type")).filter(Value::is_string).unwrap_or(Value::Null);
    (kind, value, encoded)
}

struct Trace {
    file: BufWriter<File>,
    bytes: u64,
    cap: u64,
}

impl Trace {
    fn open(dir: &Path, now: Duration, cap: u64) -> io::Result<Self> {
        let dir = dir.join("traces");
        fs::create_dir_all(&dir)?;
        let stamp = timestamp(now);
        for n in 0..=u16::MAX {
            let path = dir.join(format!("{stamp}-{n:0TRACE_SEQUENCE_WIDTH$}.jsonl"));
            match File::create_new(path) {
                Ok(file) => {
                    trim_traces(&dir)?;
                    return Ok(Self { file: BufWriter::new(file), bytes: 0, cap });
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn append(&mut self, at: u64, data: &Data, redact: &mut Redactor) -> io::Result<bool> {
        let row = match data {
            Data::Diagnostic(event) => diagnostic(at, event, redact),
            Data::Text { incoming, bytes } => {
                let (kind, data, _) = wire_text(bytes, redact);
                line(at, direction(*incoming), diagnostic_type(&kind), diagnostic_data(&data, bytes.len()))
            }
            Data::Binary { incoming, bytes } => {
                let data = decode_frame(bytes).map_or_else(|_| json!({"bytes": bytes.len()}), |h| History::metadata(h, bytes.len()));
                line(at, direction(*incoming), json!("data.binary"), data)
            }
            Data::Video { inspect_size: Some(size), .. } => {
                line(at, "client_media_out", json!("inspect_frame"), json!({"inspect_size": size}))
            }
            _ => return Ok(true),
        };
        let bytes = jsonl(&row)?;
        let total = self.bytes + bytes.len() as u64;
        if total > self.cap {
            return Ok(false);
        }
        self.file.write_all(&bytes)?;
        self.bytes = total;
        Ok(true)
    }
}

fn trim_traces(dir: &Path) -> io::Result<()> {
    let mut traces = Vec::new();
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let name = name.to_string_lossy();
        if is_trace_name(&name) && entry.file_type()?.is_file() {
            traces.push(entry.path());
        }
    }
    traces.sort_unstable();
    let remove = traces.len().saturating_sub(RETAIN_TRACES);
    for path in traces.into_iter().take(remove) {
        fs::remove_file(path)?;
    }
    Ok(())
}

fn is_trace_name(name: &str) -> bool {
    let Some((stamp, sequence)) = name.strip_suffix(".jsonl").and_then(|n| n.split_once("Z-")) else { return false };
    let Some((seconds, nanos)) = stamp.split_once('.') else { return false };
    [(seconds, UTC_SECONDS_WIDTH), (nanos, UTC_NANOS_WIDTH), (sequence, TRACE_SEQUENCE_WIDTH)]
        .into_iter()
        .all(|(value, width)| value.len() == width && value.bytes().all(|b| b.is_ascii_digit()))
}

fn diagnostic_type(kind: &Value) -> Value {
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

fn diagnostic_data(data: &Value, bytes: usize) -> Value {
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

struct Recording {
    index: File,
    video: File,
    opus: File,
    index_bytes: u64,
    #[cfg(any(test, feature = "test-util"))]
    partial_index_write: Option<usize>,
    wav: Wav,
    video_bytes: u64,
    opus_bytes: u64,
    bytes: u64,
    cap: u64,
    history: [History; 2],
    memory: [Memory; 2],
}

impl Recording {
    fn open(dir: &Path, now: Duration, cap: u64) -> io::Result<(Self, PathBuf)> {
        let dir = dir.join("recordings");
        fs::create_dir_all(&dir)?;
        for n in 0..=u16::MAX {
            let path = dir.join(timestamp(now + Duration::from_nanos(u64::from(n))));
            match fs::create_dir(&path) {
                Ok(()) => return Self::create(&path, cap).map(|rec| (rec, path)),
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
                Err(e) => return Err(e),
            }
        }
        Err(io::ErrorKind::AlreadyExists.into())
    }

    fn create(path: &Path, cap: u64) -> io::Result<Self> {
        let file = |name| File::create_new(path.join(name));
        let wav = Wav::create(&path.join("mic.wav"))?;
        Ok(Self {
            index: file("index.jsonl")?,
            index_bytes: 0,
            #[cfg(any(test, feature = "test-util"))]
            partial_index_write: None,
            video: file("screen.h264")?,
            opus: file("audio.opus")?,
            bytes: wav.size(),
            wav,
            video_bytes: 0,
            opus_bytes: 0,
            cap,
            history: Default::default(),
            memory: Default::default(),
        })
    }

    fn append(&mut self, seq: u64, entry: &Entry, origin: Instant, redact: &mut Redactor) -> io::Result<bool> {
        let mut row = self.row(seq, entry, origin, redact);
        row["dt_ns"] = json!(entry.at);
        row["seq"] = json!(seq);
        let line = jsonl(&row)?;
        let (video, opus, pcm) = match &entry.data {
            Data::Video { bytes, .. } => (bytes.as_slice(), &[][..], &[][..]),
            Data::Audio { opus, pcm, .. } => (&[][..], opus.as_slice(), pcm.as_slice()),
            _ => (&[][..], &[][..], &[][..]),
        };
        let total = self.bytes + (line.len() + video.len() + opus.len() + pcm.len() * 2) as u64;
        if total > self.cap {
            return Ok(false);
        }
        let wav_bytes = self.wav.size();
        if let Err(error) = self.write(&line, video, opus, pcm) {
            // Try every stream even if one of the truncations fails.
            let rollback = [
                self.index.set_len(self.index_bytes),
                self.video.set_len(self.video_bytes),
                self.opus.set_len(self.opus_bytes),
                self.wav.truncate(wav_bytes),
            ];
            return rollback.into_iter().collect::<io::Result<()>>().and(Err(error));
        }
        self.index_bytes += line.len() as u64;
        self.video_bytes += video.len() as u64;
        self.opus_bytes += opus.len() as u64;
        self.bytes = total;
        Ok(true)
    }

    fn write(&mut self, line: &[u8], video: &[u8], opus: &[u8], pcm: &[f32]) -> io::Result<()> {
        self.video.write_all(video)?;
        self.opus.write_all(opus)?;
        self.wav.append(pcm)?;
        #[cfg(any(test, feature = "test-util"))]
        if let Some(n) = self.partial_index_write {
            self.index.write_all(&line[..n.min(line.len())])?;
            return Err(io::ErrorKind::StorageFull.into());
        }
        self.index.write_all(line)
    }

    fn row(&mut self, seq: u64, entry: &Entry, origin: Instant, redact: &mut Redactor) -> Value {
        let at = entry.at;
        match &entry.data {
            Data::Diagnostic(event) => diagnostic(at, event, redact),
            Data::Text { incoming, bytes } => {
                let (kind, data, encoded) = wire_text(bytes, redact);
                let memory = encoded.and_then(|encoded| self.memory[usize::from(*incoming)].record(seq, &data["chunk"], encoded, redact));
                let mut row = line(at, direction(*incoming), kind, data);
                if let Some((start, chunks)) = memory {
                    row["assembly_seq"] = json!(start);
                    if !chunks.is_empty() {
                        row["memory_chunks"] = json!(chunks);
                    }
                }
                row
            }
            Data::Binary { incoming, bytes } => {
                let data = self.history[usize::from(*incoming)].record(seq, bytes, redact);
                line(at, direction(*incoming), json!("data.binary"), data)
            }
            Data::Video { mark, rtp, bytes, inspect_size, send } => {
                let mut capture =
                    json!({"seq": mark.seq, "epoch": mark.epoch, "ntp_ms": mark.ntp_ms, "mono_ns": mark.mono_ns, "inspect": mark.inspect});
                if let Some(size) = inspect_size {
                    capture["inspect_size"] = json!(size);
                }
                if let Some(display) = mark.display {
                    capture["display"] = json!(display);
                }
                let mut data = json!({
                    "offset": self.video_bytes, "bytes": bytes.len(), "rtp_time": rtp, "stime": mark.ntp_ms, "capture_mark": capture,
                });
                if let Some(send) = send {
                    video_send(&mut data, send);
                }
                line(at, "client_media_out", json!("video.h264"), data)
            }
            Data::Audio { incoming, rtp, opus, pcm } => line(
                at,
                if *incoming { "client_media_in" } else { "client_media_out" },
                json!("audio.opus"),
                json!({"offset": self.opus_bytes, "bytes": opus.len(), "rtp_time": rtp,
                    "wav_offset": (!pcm.is_empty()).then(|| self.wav.size()), "wav_bytes": pcm.len() * 2}),
            ),
            Data::Signal { offer_ns, post } => signalling(at, origin, *offer_ns, post),
            Data::ChannelOpen => line(at, "client_log", json!("data.channel.open"), json!({})),
        }
    }

    fn finish(&mut self) -> io::Result<()> {
        self.wav.finish()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn partial_recording_write_rolls_back_to_complete_media_and_index() -> io::Result<()> {
        let dir = tempfile::tempdir()?;
        let (mut recording, path) = Recording::open(dir.path(), Duration::ZERO, u64::MAX)?;
        let origin = Instant::now();
        let mut redact = Redactor::new(Secrets::default());
        let mark =
            portos_skydive_transport::transport::VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 0, inspect: false, display: None };
        let send = Some(crate::trace::VideoSend {
            reason: Some("change"),
            composition_to_send_us: Some(2_500),
            ..crate::trace::VideoSend::default()
        });
        let video = Entry { at: 0, bytes: 0, data: Data::Video { mark, rtp: 1, inspect_size: None, bytes: vec![0, 0, 1, 5], send } };
        let audio = Entry { at: 1, bytes: 0, data: Data::Audio { incoming: false, rtp: 2, opus: vec![7], pcm: vec![0.5] } };
        assert!(recording.append(0, &video, origin, &mut redact)?);
        assert!(recording.append(1, &audio, origin, &mut redact)?);
        recording.partial_index_write = Some(9);
        assert_eq!(recording.append(2, &video, origin, &mut redact).err().map(|e| e.kind()), Some(io::ErrorKind::StorageFull));
        // Simulate another failed transaction to cover Opus and PCM rollback as well.
        assert_eq!(recording.append(3, &audio, origin, &mut redact).err().map(|e| e.kind()), Some(io::ErrorKind::StorageFull));
        recording.finish()?;
        assert_eq!(fs::read(path.join("screen.h264"))?, [0, 0, 1, 5]);
        assert_eq!(fs::read(path.join("audio.opus"))?, [7]);
        let wav = portos_skydive_audio::wav::read(&fs::read(path.join("mic.wav"))?).map_err(io::Error::other)?;
        assert_eq!(wav.samples, [0.5]);
        let index = fs::read_to_string(path.join("index.jsonl"))?;
        assert!(index.contains(r#""send_reason":"change""#) && index.contains(r#""composition_to_send_us":2500"#), "{index}");
        let mut reader = crate::recording::Recording::open(&path)?;
        assert_eq!(reader.rows().count(), 2);
        reader.play(|_| Ok(()))
    }
}
