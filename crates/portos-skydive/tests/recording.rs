//! G2 recording through the worker and str0m, entirely on loopback with fake capture and audio.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]
#![allow(clippy::unwrap_used)]

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::Instant;

use portos_skydive::worker::{Desktop, Session};
use portos_skydive_audio::fake::{FakeDevices, Flow, microphone_lane_within, speaker_lane_within};
use portos_skydive_audio::{AudioCounters, AudioError, FRAME, StartWait, wav};
use portos_skydive_core::sim::{Note, Sent};
use portos_skydive_core::wire::history::{FRAME_HEADER_LEN, decode_frame, inflate_page};
use portos_skydive_core::wire::{base64_decoded_len, decode_base64};
use portos_skydive_media::nal::{nal_type, nal_units};
use portos_skydive_media::stime::Stime;
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::recording::{Destination, Packet, Recording};
use portos_skydive_session::session::OutputOptions;
use portos_skydive_transport::synthetic::OPUS_SILENCE;
use portos_testkit::TestHome;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::{Value, json};

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
#[path = "../../portos-skydive-core/tests/support/checks.rs"]
mod checks;
#[path = "recording/display.rs"]
mod display;
#[path = "recording/e2e.rs"]
mod e2e;
#[path = "recording/g1.rs"]
mod g1;
#[path = "../../portos-skydive-core/tests/support/golden.rs"]
mod golden;
#[path = "recording/media.rs"]
mod media;
#[path = "../../portos-skydive-core/tests/support/norm.rs"]
mod norm;
#[path = "../../portos-skydive-core/tests/support/private_goldens.rs"]
mod private_goldens;
#[path = "recording/scenarios.rs"]
mod scenarios;
#[path = "../../portos-skydive-session/tests/support/mod.rs"]
mod support;
#[path = "../../portos-skydive-core/tests/support/timing.rs"]
mod timing;

#[path = "recording/playback.rs"]
mod playback;

const HISTORY: &str = "fake-history-private";
const DEVICE: &str = "fake-device-private";
const SNAPSHOT: &str = "fake-snapshot-account";

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

struct Devices(Arc<FakeDevices>);

impl AudioStart for Devices {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        Ok(AudioLanes {
            down: Some(speaker_lane_within(&self.0, counters.clone(), wait)?),
            up: microphone_lane_within(&self.0, counters, wait)?,
        })
    }
}

#[track_caller]
fn wait_until(mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "the offline call did not reach the expected state");
        thread::yield_now();
    }
}

fn jsonl(path: &Path) -> Vec<Value> {
    let bytes = fs::read(path).unwrap();
    no_secrets(&bytes);
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|l| {
            let row = serde_json::from_str(l).unwrap();
            scan_encoded(&row);
            row
        })
        .collect()
}

fn no_secrets(bytes: &[u8]) {
    for secret in FAKE_SECRETS.into_iter().chain([HISTORY, DEVICE, SNAPSHOT, "fake-cookie-private", "fake-sdp-private"]) {
        assert!(!bytes.windows(secret.len()).any(|candidate| candidate == secret.as_bytes()), "a recording contained a secret");
    }
}

fn recorded_session(fake: &FakeSkydive, dir: &Path, devices: &Arc<FakeDevices>, frames: fake::Shared) -> Session {
    let endpoint = fake.endpoint();
    let data_dir = dir.to_owned();
    let devices = devices.clone();
    let make = Box::new(move || {
        let (mut deps, _) = call::deps(&endpoint);
        deps.init.history.id = HISTORY.into();
        deps.init.dot_id = DEVICE.into();
        deps.init.state_snapshot = json!({"account_id": SNAPSHOT});
        deps.media = Box::new(CaptureLane::spawn(fake::builder(frames.clone()), Arc::default()).unwrap());
        deps.audio = Some(Box::new(Devices(devices.clone())));
        deps.output =
            OutputOptions { data_dir: Some(data_dir.clone()), trace: true, record: false, client: portos_skydive::build_info::json() };
        Ok(deps)
    });
    Session::new(make, Box::new(Interactive))
}

#[test]
fn a_recorded_fake_call_replays_and_keeps_media_in_sync() {
    let dir = TestHome::new();
    let script = recording_script();
    let fake = FakeSkydive::start(script);
    let devices = FakeDevices::new();
    devices.plug(Flow::Capture, "test-mic", "Fake microphone");
    devices.plug(Flow::Render, "test-speaker", "Fake speaker");
    let frames = Arc::new(Mutex::new(fake::Script { h264: fake::H264::Decodable, ..fake::Script::default() }));
    let session = recorded_session(&fake, dir.path(), &devices, frames.clone());
    session.say_with_recording(format!("typed test words {} {}", FAKE_SECRETS[1], FAKE_SECRETS[2]), true).unwrap();
    let active = session.status().to_json();
    assert_eq!(active["recording"]["active"], true);
    let path = Path::new(active["recording"]["path"].as_str().unwrap());
    assert_eq!(path.parent().unwrap(), dir.path().join("recordings"));

    fake.send_audio([OPUS_SILENCE; 3].map(|p| p.to_vec()));
    let page = json!([{"history_id": HISTORY, "message": "incoming history fixture",
        "encoding": "base64", "data": golden::b64(FAKE_SECRETS[1].as_bytes())}]);
    fake.send_binary(
        portos_skydive_core::wire::history::encode_frames(portos_skydive_core::ids::Revision(1), 1, &serde_json::to_vec(&page).unwrap())
            .unwrap(),
    );
    wait_until(|| {
        fake.received().iter().any(|m| m["type"] == "input.text.append")
            && fake.script_finished()
            && !fake.seen().binaries.is_empty()
            && fake.audio().len() >= 3
            && session.status().session.and_then(|s| s.audio).is_some_and(|a| a.counts.received >= 3)
    });
    wait_until(|| fake.video_frames().len() >= 4);
    send_stale_frame(&fake, &frames);
    let report = session.end().unwrap();
    assert!(report.media.stale_frames > 0);
    assert_eq!(session.status().to_json()["recording"]["active"], false);
    assert_eq!(session.status().to_json()["recording"]["dropped"], 0);
    assert_eq!(devices.running(), 0);

    let index = jsonl(&path.join("index.jsonl"));
    assert!(index.windows(2).all(|w| w[0]["seq"].as_u64() < w[1]["seq"].as_u64()));
    let sign = index.iter().find(|l| l["type"] == "signalling").unwrap();
    let post = &sign["data"]["attempts"][0];
    assert_eq!(post["status"], 201);
    check_build(&sign["data"]["client"]);
    assert!(post["request_ns"].as_u64() <= post["response_ns"].as_u64() && post["response_ns"].as_u64() <= post["answer_ns"].as_u64());
    let spoken = index.iter().find(|l| l["type"] == "computer.label.updated").unwrap();
    assert_eq!(spoken["data"]["transcript"], "spoken test words");
    assert!(index.iter().any(|l| l["data"]["text"] == "typed test words <account> <redacted>"));
    let early = index.iter().position(|row| row["type"] == "error").unwrap();
    let created = index.iter().position(|row| row["type"] == "session.created").unwrap();
    assert!(early < created);
    assert!(index[early]["data"]["error"]["message"].as_str().unwrap().contains("hist:1 <device> <account> <account>"));
    check_sanitized(&index);
    check_video(path, &index);
    check_audio(path, &index);
    check_trace(dir.path(), &index);
    assert_eq!(count(&index, "client_media_out", "video.h264"), report.link.video_frames_sent);
    assert_eq!(count(&index, "client_media_out", "audio.opus"), report.link.audio_packets_sent);
    assert_eq!(count(&index, "client_media_in", "audio.opus"), report.link.audio_packets_received);
    let mut reader = Recording::open(path).unwrap();
    let wire = check_playback(&mut reader);
    replay(wire);
    g1::check_fake(&mut reader, path);
    playback::against_fake(&mut reader);
}

/// The recording says which build made it.
fn check_build(client: &Value) {
    assert_eq!(client["version"], env!("CARGO_PKG_VERSION"), "{client}");
    assert!(client["sha"].is_string() && client["dirty"].is_boolean() && client["built_unix"].is_u64(), "{client}");
}

fn check_sanitized(index: &[Value]) {
    let blob = index.iter().find_map(|row| row["data"].get("blob")).unwrap();
    assert!(blob["image_base64"]["encoded_bytes"].is_u64());
    assert!(blob["unsupported"]["data"]["encoded_bytes"].is_u64());
    assert_eq!(blob["echo"], golden::b64(b"<redacted>"));
    assert_eq!(blob["wrapped"], golden::b64(b"<redacted>"));
    assert_eq!(blob["inline"], "<redacted>");
    let safe = json!({"account_id":"<account>", "title":"safe title"}).to_string();
    assert_eq!(blob["data"], golden::b64(safe.as_bytes()));
}

#[test]
fn a_partial_write_stops_the_writer_while_the_call_continues() {
    let dir = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    let devices = FakeDevices::new();
    devices.plug(Flow::Capture, "test-mic", "Fake microphone");
    devices.plug(Flow::Render, "test-speaker", "Fake speaker");
    let session = recorded_session(&fake, dir.path(), &devices, Arc::default());
    session.say_with_recording("before the write failure".into(), true).unwrap();
    wait_until(|| fake.audio().len() >= 3);
    let status = session.status().to_json();
    let path = Path::new(status["recording"]["path"].as_str().unwrap());
    wait_until(|| fs::metadata(path.join("mic.wav")).is_ok_and(|m| m.len() > 44));
    session.fail_next_mic_write();
    wait_until(|| session.status().to_json()["recording"]["notice"]["reason"] == "SKYDIVE_RECORDING_WRITE_FAILED");
    assert_eq!(session.status().to_json()["recording"]["active"], false);
    let sizes = || ["index.jsonl", "screen.h264", "audio.opus", "mic.wav"].map(|name| fs::metadata(path.join(name)).unwrap().len());
    let stopped = sizes();
    let packets = fake.audio().len();
    session.say("after the write failure".into()).unwrap();
    wait_until(|| fake.received().iter().any(|msg| msg["text"] == "after the write failure") && fake.audio().len() > packets);
    session.end().unwrap();
    assert_eq!(sizes(), stopped);
    assert_eq!(session.status().to_json()["recording"]["notice"]["reason"], "SKYDIVE_RECORDING_WRITE_FAILED");
    let mut reader = Recording::open(path).unwrap();
    let mut pcm = 0;
    reader
        .play(|event| {
            if let Packet::Audio { pcm: samples, .. } = event.packet {
                pcm += samples.len();
            }
            Ok(())
        })
        .unwrap();
    assert!(pcm > 0);
    assert_eq!(u64::try_from(pcm).unwrap() + 44, stopped[3]);
    assert_eq!(wav::read(&fs::read(path.join("mic.wav")).unwrap()).unwrap().samples.len() * 2, pcm);
}

fn recording_script() -> Script {
    let echo = format!("{HISTORY} {DEVICE} {SNAPSHOT} {} {}", FAKE_SECRETS[1], FAKE_SECRETS[2]);
    let mut script = Script::input_text();
    script.steps.insert(0, Step::Send(json!({"type":"error", "error":{"code":"test_echo", "message":echo}})));
    script.steps.push(Step::AwaitClient { type_: "input.text.append".into(), timeout: call::LIMIT });
    let encoded = golden::b64(format!(r#"{{"title":"safe title","account_id":"{}"}}"#, FAKE_SECRETS[1]).as_bytes());
    let unpadded = golden::b64(FAKE_SECRETS[2].as_bytes());
    let wrapped = format!("{}\n{}", &unpadded[..4], unpadded[4..].trim_end_matches('='));
    script.steps.push(Step::Send(json!({"type":"telemetry.frame", "blob": {
        "encoding":"base64", "data":encoded, "echo":golden::b64(FAKE_SECRETS[2].as_bytes()),
        "wrapped":wrapped, "inline":format!("DATA:application/octet-stream;BASE64,{unpadded}"),
        "image_base64": "%%%=", "unsupported": {"encoding":"gzip", "data": encoded}
    }})));
    let body = json!({"update_id":"roundtrip", "base_revision":0, "next_task_id":1,
        "history_id":HISTORY, "access_token":FAKE_SECRETS[2], "memo":"synthetic update text",
        "ciphertext":golden::b64(FAKE_SECRETS[1].as_bytes()),
        "encoded": {"encoding":"base64","data":encoded},
        "upsert_files":[],"delete_task_ids":[],"delete_file_ids":[],
        "upsert_tasks":[{"id":1,"name":"test task","history_id":HISTORY,"account_id":FAKE_SECRETS[1]}]})
    .to_string();
    for (i, bytes) in body.as_bytes().chunks(body.len().div_ceil(2)).enumerate() {
        script.steps.push(Step::Send(json!({"type":"memory.update", "chunk":{
            "update_id":"roundtrip", "index":i, "count":2, "data":golden::b64(bytes)}})));
    }
    script.steps.push(Step::Send(json!({
        "type": "computer.label.updated", "label_id": "test-label", "title": "test caption", "transcript": "spoken test words",
        "session_id": FAKE_SECRETS[0], "history": {"id": HISTORY},
        "headers": {"cookie": "fake-cookie-private"}, "sdp": "fake-sdp-private",
    })));
    script.steps.push(Step::Send(json!({"type":"memory.attachment.chunk", "transfer_id":"transfer", "attachment_id":"file",
        "index":0, "count":1, "data":golden::b64(FAKE_SECRETS[2].as_bytes())})));
    script.steps.push(Step::AwaitClient { type_: "memory.updated".into(), timeout: call::LIMIT });
    script.steps.push(Step::Send(json!({"type":"memory.history.request", "event_id":"history-request",
        "origin_revision":1, "page_index":0, "stream":"gzip-binary-v1"})));
    script.steps.push(Step::SendFresh(json!({"type":"computer.commands", "event_id":"example-command", "batch_seq":1,
        "updates":[{"op":"ready","command_id":"test-press","command":{"type":"computer.press","character":"a"}}]})));
    script.steps.push(Step::AwaitClient { type_: "computer.command.results".into(), timeout: call::LIMIT });
    script
}

fn send_stale_frame(server: &FakeSkydive, frames: &fake::Shared) {
    let changed = {
        let mut script = fake::lock(frames);
        script.epoch = 2;
        script.display = (1280, 720);
        script.seq
    };
    // The first frame's display is only old once the lane has sent one of the new display, which it
    // has when the source makes another. What the server has seen does not tell: many frames of the
    // first display can still be on their way to it.
    wait_until(|| fake::lock(frames).seq >= changed + 2);
    let before_stale = server.video_frames().len();
    fake::lock(frames).lagging = Some(1);
    wait_until(|| fake::lock(frames).lagging.is_none() && server.video_frames().len() >= before_stale + 3);
}

fn count(rows: &[Value], signal: &str, kind: &str) -> u64 {
    rows.iter().filter(|row| row["signal"] == signal && row["type"] == kind).count() as u64
}

fn scan_encoded(value: &Value) {
    match value {
        Value::String(encoded) => {
            let mut normalized = encoded.replace('-', "+").replace('_', "/");
            normalized.retain(|c| !c.is_ascii_whitespace());
            if !normalized.contains('=') {
                normalized.extend(std::iter::repeat_n('=', (4 - normalized.len() % 4) % 4));
            }
            if let Some(len) = base64_decoded_len(normalized.as_bytes()).filter(|n| *n > 0) {
                let mut bytes = vec![0; len];
                if decode_base64(&normalized, &mut bytes).is_some() {
                    no_secrets(&bytes);
                    if let Ok(body @ (Value::Object(_) | Value::Array(_) | Value::String(_))) = serde_json::from_slice(&bytes) {
                        scan_encoded(&body);
                    }
                }
            }
        }
        Value::Object(fields) => {
            for (key, value) in fields {
                scan_encoded(&json!(key));
                scan_encoded(value);
            }
        }
        Value::Array(values) => values.iter().for_each(scan_encoded),
        _ => {}
    }
}

fn check_playback(reader: &mut Recording) -> Vec<Value> {
    let mut wire = Vec::new();
    let mut update = Vec::new();
    let mut history = [Vec::new(), Vec::new()];
    let mut previous = std::time::Duration::ZERO;
    reader
        .play(|event| {
            assert!(event.at >= previous);
            previous = event.at;
            let signal = if event.destination == Destination::Client { "client_in" } else { "client_out" };
            match event.packet {
                Packet::Text(mut data) => {
                    if let Some(encoded) = data["chunk"]["data"].as_str() {
                        let len = base64_decoded_len(encoded.as_bytes()).unwrap();
                        let offset = update.len();
                        update.resize(offset + len, 0);
                        decode_base64(encoded, &mut update[offset..]).unwrap();
                    }
                    let kind = data["type"].take();
                    wire.push(json!({"dt_ms":event.at.as_secs_f64() * 1000.0, "signal":signal, "type":kind, "data":data}));
                }
                Packet::History(bytes) => {
                    let history = &mut history[usize::from(event.destination == Destination::Server)];
                    let header = decode_frame(&bytes).unwrap();
                    history.extend_from_slice(&bytes[FRAME_HEADER_LEN..]);
                    if header.chunk_index + 1 == header.chunk_count {
                        let page = inflate_page(history, 8 * 1024 * 1024).unwrap();
                        no_secrets(&page);
                        let page: Value = serde_json::from_slice(&page).unwrap();
                        scan_encoded(&page);
                        if event.destination == Destination::Client {
                            assert_eq!(header.page, 1);
                            assert!(page[0]["message"] == "incoming history fixture" && page[0]["history_id"] == "hist:1");
                            assert!(page[0]["data"].as_str().is_some_and(|data| data == golden::b64(b"<account>")));
                        }
                        history.clear();
                        wire.push(json!({"dt_ms":event.at.as_secs_f64() * 1000.0, "signal":signal, "type":"data.binary", "data":{}}));
                    }
                }
                Packet::Video { .. } | Packet::Audio { .. } => assert!(event.rtp_time.is_some()),
                Packet::ChannelOpen => {}
            }
            Ok(())
        })
        .unwrap();
    no_secrets(&update);
    let update: Value = serde_json::from_slice(&update).unwrap();
    assert_eq!(update["memo"], "synthetic update text");
    assert_eq!(update["history_id"], "hist:1");
    assert_eq!(update["access_token"], "<redacted>");
    scan_encoded(&update);
    assert!(history.iter().all(Vec::is_empty));
    assert_eq!(count(&wire, "client_in", "data.binary"), 1);
    assert!(count(&wire, "client_out", "data.binary") >= 1);
    wire
}

fn check_video(path: &Path, index: &[Value]) {
    let video = fs::read(path.join("screen.h264")).unwrap();
    no_secrets(&video);
    let frames: Vec<_> = index.iter().filter(|line| line["type"] == "video.h264").collect();
    assert_ne!(frames.len(), 0);
    assert!(frames.windows(2).any(|w| w[0]["data"]["capture_mark"]["epoch"] == 2 && w[1]["data"]["capture_mark"]["epoch"] == 1));
    assert_eq!(nal_units(&video).filter(|nal| nal_type(nal) == 5).count(), frames.len());
    let mut offset = 0;
    for frame in frames {
        let data = &frame["data"];
        assert_eq!(data["offset"].as_u64().unwrap(), offset as u64);
        let len = usize::try_from(data["bytes"].as_u64().unwrap()).unwrap();
        let stime = nal_units(&video[offset..offset + len]).find_map(Stime::parse_nal).unwrap();
        assert!(stime.ntp_ms().0.abs_diff(data["stime"].as_u64().unwrap()) <= 1);
        assert_eq!(data["capture_mark"]["ntp_ms"], data["stime"]);
        assert!(data["capture_mark"]["seq"].is_u64());
        offset += len;
    }
    assert_eq!(offset, video.len());
}

fn check_audio(path: &Path, index: &[Value]) {
    let opus = fs::read(path.join("audio.opus")).unwrap();
    let wav_bytes = fs::read(path.join("mic.wav")).unwrap();
    no_secrets(&opus);
    no_secrets(&wav_bytes);
    let pcm = wav::read(&wav_bytes).unwrap();
    assert_eq!((pcm.rate, pcm.channels), (48_000, 1));
    let mut offsets = (0, 44);
    let mut up = 0;
    let mut down = 0;
    for row in index.iter().filter(|line| line["type"] == "audio.opus") {
        let d = &row["data"];
        assert_eq!(d["offset"], offsets.0);
        let n = d["bytes"].as_u64().unwrap();
        assert!(n > 0);
        if row["signal"] == "client_media_out" {
            assert_eq!(d["wav_offset"], offsets.1);
            assert_eq!(d["wav_bytes"], FRAME * 2);
            offsets.1 += d["wav_bytes"].as_u64().unwrap();
            up += 1;
        } else {
            assert_eq!(d["wav_bytes"], 0);
            assert_eq!(opus[usize::try_from(offsets.0).unwrap()..usize::try_from(offsets.0 + n).unwrap()], OPUS_SILENCE);
            down += 1;
        }
        offsets.0 += n;
    }
    assert!(up >= 3 && down >= 3);
    assert_eq!(offsets, (opus.len() as u64, wav_bytes.len() as u64));
    assert_eq!(pcm.samples.len(), up * FRAME);
}

fn check_trace(dir: &Path, index: &[Value]) {
    let trace = fs::read_dir(dir.join("traces")).unwrap().next().unwrap().unwrap().path();
    let raw = fs::read(&trace).unwrap();
    assert!(!raw.windows(15).any(|s| s == b"typed test word"), "typed text in the diagnostic trace");
    assert!(!raw.windows(16).any(|s| s == b"spoken test word"), "spoken text in the diagnostic trace");
    let mut trace = jsonl(&trace);
    for name in ["e2e.clock_origin", "e2e.text_sent", "e2e.input_accepted", "e2e.finish"] {
        assert!(trace.iter().any(|row| row["type"] == name), "missing {name}");
    }
    trace.retain(|r| r["signal"] != "diagnostic");
    let wire = |l: &&Value| matches!(l["signal"].as_str(), Some("client_in" | "client_out"));
    assert!(trace.iter().map(|l| (&l["signal"], &l["type"])).eq(index.iter().filter(wire).map(|l| (&l["signal"], &l["type"]))));
    // The public synthetic golden of a typed request: its message types, in the recorder's shape.
    let shape = fs::read_to_string(
        private_goldens::synthetic_dir().join("synthetic-click").join("recordings").join("synthetic-click-1").join("client-trace.jsonl"),
    )
    .unwrap();
    let types: Vec<Value> = shape.lines().map(|line| serde_json::from_str::<Value>(line).unwrap()["type"].clone()).collect();
    assert_eq!(trace[0]["type"], "error");
    assert_eq!(trace[1]["type"], types[0]);
    assert!(types.contains(&json!("input.text.append")) && trace.iter().any(|l| l["type"] == "input.text.append"));
}

fn replay(index: Vec<Value>) {
    let checks = ["input.text.append", "memory.updated", "computer.command.results"]
        .map(|kind| json!({"op":"count", "signal":"client_out", "type":kind, "equals":1}));
    let recording = golden::Recording {
        scenario: "recording".into(),
        id: "offline-recording".into(),
        lines: index.into_iter().filter(|row| row["type"] != "data.binary").collect(),
        checks: checks.to_vec(),
        metrics: json!({}),
        server: Vec::new(),
    };
    score(&checks, &recording.lines);
    // The live loop runs an extra tick when input arrives (core spec 3.3), so the fake server's
    // answers can come back within one 5 ms tick: the replay runs on the fine grid to keep them
    // in order.
    for options in [golden::Opts::CORE, golden::Opts::SCORED] {
        let run = golden::run(&recording, golden::Opts { tick_ns: golden::TICK_FINE, ..options });
        assert!(run.replay.notes().iter().any(|(_, note)| *note == Note::TextAccepted));
        let lines: Vec<_> = run
            .replay
            .sim
            .sent()
            .iter()
            .filter_map(|(_, sent)| match sent {
                Sent::Wire { text, .. } => {
                    let mut msg: Value = serde_json::from_str(text).unwrap();
                    let kind = msg["type"].take();
                    Some(json!({"signal":"client_out", "type":kind, "data":msg}))
                }
                _ => None,
            })
            .collect();
        score(&checks, &lines);
        assert!(run.replay.sim.sent().iter().any(|(_, e)| matches!(e, Sent::Effect(portos_skydive_core::effects::Effect::WireHistory(_)))));
    }
}

#[track_caller]
fn score(assertions: &[Value], client: &[Value]) {
    for check in assertions {
        let result = checks::eval_raw(check, checks::Traces { client, server: &[] }, &json!({}));
        assert!(
            matches!(result, checks::Outcome::Pass(_)),
            "recorded or replayed event count did not match {} (got {})",
            check["type"],
            count(client, "client_out", check["type"].as_str().unwrap_or_default()),
        );
    }
}
