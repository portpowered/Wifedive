#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;

use portos_skydive_core::ids::Revision;
use portos_skydive_core::wire::history::encode_frames;
use portos_testkit::skydive::FAKE_SECRETS;

use super::*;

fn opts(dir: &tempfile::TempDir, record: bool, trace: bool) -> Options {
    Options { data_dir: Some(dir.path().to_owned()), record, trace }
}

#[test]
fn the_full_writer_queue_drops_and_counts_for_both_outputs() {
    let (tx, rx) = sync_channel(SLOTS);
    let view = View { recording: Some("unused".into()), trace: true, shared: Arc::default() };
    let tap = Tap { tx, view, origin: Instant::now() };
    for _ in 0..=SLOTS {
        tap.message(true, false, b"{}");
    }
    assert_eq!(rx.try_iter().count(), SLOTS);
    assert_eq!(tap.view.recording().unwrap().dropped, 1);
    assert_eq!(tap.view.trace_dropped(), Some(1));
}

#[test]
fn a_trace_only_queues_inspect_dimensions_without_screen_bytes() {
    let (tx, rx) = sync_channel(SLOTS);
    let view = View { recording: None, trace: true, shared: Arc::default() };
    let tap = Tap { tx, view, origin: Instant::now() };
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 0, inspect: true, display: None };
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: 0,
        submitted: 0,
        accepted: None,
        encoded: 0,
        inspect_selected: Some(0),
        inspect_for: Some(1),
        inspect_size: Some([1504, 846]),
        fresh: true,
        seq: 1,
        reason: None,
        postponed: false,
    };
    tap.video(&[4; 600], mark, 0, Some(timing));
    let entry = rx.try_recv().unwrap();
    let Data::Video { bytes, inspect_size, .. } = entry.data else { panic!("missing inspect") };
    assert_eq!(inspect_size, Some([1504, 846]));
    assert_eq!((bytes.len(), entry.bytes), (0, 0));
}

#[test]
fn the_cap_keeps_complete_entries_and_finalizes_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), 600).unwrap();
    let view = output.view();
    let tap = output.tap().unwrap();
    tap.audio(false, 2, &[7; 3], &[0.5; 3]);
    tap.video(&[4; 600], VideoMark { seq: 1, epoch: 1, ntp_ms: 0, mono_ns: 0, inspect: false, display: None }, 0, None);
    drop(tap);
    drop(output);

    let status = view.recording().unwrap();
    assert_eq!(status.state, State::SizeLimit as u8);
    let size: u64 = fs::read_dir(&status.path).unwrap().map(|f| f.unwrap().metadata().unwrap().len()).sum();
    assert!(size <= 600);
    let index = fs::read_to_string(status.path.join("index.jsonl")).unwrap();
    assert_eq!(index.lines().count(), 1);
    let pcm = portos_skydive_audio::wav::read(&fs::read(status.path.join("mic.wav")).unwrap()).unwrap();
    assert_eq!(pcm.samples, [0.5; 3]);
    assert_eq!(fs::metadata(status.path.join("screen.h264")).unwrap().len(), 0);
}

#[test]
fn off_by_default_and_the_trace_retains_the_newest_ten() {
    let dir = tempfile::tempdir().unwrap();
    assert!(Output::start(opts(&dir, false, false), Instant::now()).unwrap().is_none());
    assert_eq!(fs::read_dir(dir.path()).unwrap().count(), 0);

    for i in 0..12 {
        let output = Output::start(opts(&dir, false, true), Instant::now()).unwrap().unwrap();
        let message = json!({"type":"session.created","state_revision":i});
        output.tap().unwrap().message(true, false, message.to_string().as_bytes());
    }
    let mut traces: Vec<_> = fs::read_dir(dir.path().join("traces")).unwrap().map(|e| e.unwrap().path()).collect();
    traces.sort();
    assert_eq!(traces.len(), 10);
    assert!(fs::read_to_string(&traces[0]).unwrap().contains(r#""state_revision":2"#));
    assert!(!dir.path().join("recordings").exists());
}

#[test]
fn unavailable_output_has_a_typed_pre_call_error() {
    let result = Output::start(Options { record: true, ..Options::default() }, Instant::now());
    let Err(error) = result else { panic!("requested output must have a data directory") };
    assert_eq!(error.kind(), Some("UNAVAILABLE"));
    assert_eq!(error.data.unwrap()["reason"], "SKYDIVE_RECORDING_UNAVAILABLE");
}

#[test]
fn history_pages_are_redacted_and_opaque_binary_is_only_indexed() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, true), Instant::now(), CAP).unwrap();
    let view = output.view();
    let tap = output.tap().unwrap();
    let [session, account, token] = FAKE_SECRETS;
    let page = json!({"session_id": session, "headers":{"Authorization":token}, "accountId":account,
        "history":{"id":"test-history-value"}, "text":"synthetic history text"});
    for frame in encode_frames(Revision(1), 1, page.to_string().as_bytes()).unwrap() {
        tap.message(false, true, &frame);
    }
    tap.message(true, true, token.as_bytes());
    drop(tap);
    drop(output);

    let path = view.recording().unwrap().path;
    let index = fs::read_to_string(path.join("index.jsonl")).unwrap();
    assert!(index.contains("synthetic history text"));
    let trace = fs::read_dir(dir.path().join("traces")).unwrap().next().unwrap().unwrap().path();
    let trace = fs::read_to_string(trace).unwrap();
    assert!(!trace.contains("synthetic history text"));
    assert_eq!(trace.lines().count(), 2);
    for secret in FAKE_SECRETS.into_iter().chain(["test-history-value"]) {
        assert!(!index.contains(secret) && !trace.contains(secret), "secret leaked");
    }
}

#[test]
fn a_malformed_memory_message_keeps_only_metadata() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), CAP).unwrap();
    let path = output.view().recording().unwrap().path;
    let encoded = redact::base64(FAKE_SECRETS[1].as_bytes());
    let message = json!({"type":"memory.update","chunk":encoded});
    output.tap().unwrap().message(true, false, message.to_string().as_bytes());
    drop(output);

    let index = fs::read_to_string(path.join("index.jsonl")).unwrap();
    let row: Value = serde_json::from_str(&index).unwrap();
    assert_eq!(row["type"], "memory.update");
    assert!(row["data"]["chunk"]["encoded_bytes"].is_u64());
    assert!(!index.contains(&encoded) && !index.contains(FAKE_SECRETS[1]), "secret leaked");
    let mut recording = crate::recording::Recording::open(&path).unwrap();
    let mut replayed = 0;
    recording
        .play(|_| {
            replayed += 1;
            Ok(())
        })
        .unwrap();
    assert_eq!(replayed, 0);
}

#[test]
fn concurrent_enqueue_preserves_the_clock_and_breaks_ties_by_sequence() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), CAP).unwrap();
    let tap = output.tap().unwrap();
    let (ready, first_sampled) = sync_channel(1);
    let (resume, can_enqueue) = sync_channel(1);
    thread::scope(|scope| {
        let early = tap.clone();
        scope.spawn(move || {
            early.offer(0, false, || {
                ready.send(()).unwrap();
                can_enqueue.recv().unwrap();
                Data::ChannelOpen
            });
        });
        first_sampled.recv().unwrap();
        let later = ns(tap.origin.elapsed()) + 1;
        for _ in 0..2 {
            tap.tx.try_send(Entry { at: later, bytes: 0, data: Data::ChannelOpen }).unwrap();
        }
        resume.send(()).unwrap();
    });
    let path = output.view().recording().unwrap().path;
    drop(tap);
    drop(output);
    let rows: Vec<Value> =
        fs::read_to_string(path.join("index.jsonl")).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    assert_eq!(rows.len(), 3);
    assert_eq!(rows[0]["dt_ns"], rows[1]["dt_ns"]);
    assert!(rows[2]["dt_ns"].as_u64() < rows[0]["dt_ns"].as_u64());
    let reader = crate::recording::Recording::open(&path).unwrap();
    assert_eq!(reader.rows().map(|row| row["seq"].as_u64().unwrap()).collect::<Vec<_>>(), [2, 0, 1]);
}

#[test]
fn legacy_history_chunks_keep_only_metadata_in_recordings_and_traces() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, true), Instant::now(), CAP).unwrap();
    let path = output.view().recording().unwrap().path;
    let encoded = redact::base64(FAKE_SECRETS.join(" ").as_bytes());
    let message = json!({"type":"memory.history.page","chunk_index":0,"chunk_count":2,"data":encoded});
    output.tap().unwrap().message(false, false, message.to_string().as_bytes());
    drop(output);
    let index = fs::read_to_string(path.join("index.jsonl")).unwrap();
    let trace_path = fs::read_dir(dir.path().join("traces")).unwrap().next().unwrap().unwrap().path();
    let trace = fs::read_to_string(trace_path).unwrap();
    for text in [&index, &trace] {
        assert!(!text.contains(&encoded) && FAKE_SECRETS.iter().all(|s| !text.contains(s)), "history chunk leaked");
    }
    let row: Value = serde_json::from_str(&index).unwrap();
    assert_eq!(row["data"]["encoded_bytes"], encoded.len());
    assert!(row["data"].get("data").is_none());
}
