#![allow(clippy::unwrap_used, clippy::panic)]

use std::fs;

use portos_skydive_core::ids::Revision;
use portos_skydive_core::wire::history::encode_frames;
use portos_testkit::skydive::FAKE_SECRETS;

use super::*;

fn opts(dir: &tempfile::TempDir, record: bool, trace: bool) -> Options {
    Options { data_dir: Some(dir.path().to_owned()), record, trace, ..Options::default() }
}

#[test]
fn the_full_writer_queue_drops_and_counts_for_both_outputs() {
    let (tx, rx) = sync_channel(SLOTS);
    let view = View { recording: Some("unused".into()), trace: true, shared: Arc::default() };
    let tap = Tap { tx, view, origin: Instant::now(), client: Arc::default() };
    for _ in 0..=SLOTS {
        tap.message(true, false, b"{}");
    }
    assert_eq!(rx.try_iter().count(), SLOTS);
    assert_eq!(tap.view.recording().unwrap().dropped, 1);
    assert_eq!(tap.view.trace_dropped(), Some(1));
}

/// The transport thread hands the recording the frame str0m sends and the samples the audio
/// thread encoded: a reference count each, never a copy. Prints what one frame costs it, against
/// the copy it used to make (`--nocapture`); asserts no timing.
#[test]
fn the_transport_thread_shares_media_with_the_recording() {
    const N: u32 = 500;
    let (tx, rx) = sync_channel(SLOTS);
    let view = View { recording: Some("unused".into()), trace: true, shared: Arc::default() };
    let tap = Tap { tx, view, origin: Instant::now(), client: Arc::default() };
    let frame: Arc<[u8]> = vec![7; 200_000].into();
    let pcm: Arc<[f32]> = vec![0.25; 960].into();
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 0, inspect: false, display: None };
    tap.video(&frame, mark, 0, None);
    tap.audio(false, 0, &[1; 80], Some(&pcm));
    let Data::Video { bytes: Some(bytes), .. } = rx.try_recv().unwrap().data else { panic!("no frame") };
    assert!(Arc::ptr_eq(&bytes, &frame), "the recording keeps the frame str0m sends");
    let Data::Audio { pcm: Some(samples), .. } = rx.try_recv().unwrap().data else { panic!("no packet") };
    assert!(Arc::ptr_eq(&samples, &pcm), "and the samples the audio thread encoded");

    let started = Instant::now();
    for _ in 0..N {
        tap.video(&frame, mark, 0, None);
        drop(rx.try_recv());
    }
    let shared = started.elapsed() / N;
    let started = Instant::now();
    for _ in 0..N {
        std::hint::black_box(frame.to_vec());
    }
    let copied = started.elapsed() / N;
    eprintln!("a 200 kB frame on the transport thread: {shared:?} queued shared; the copy alone was {copied:?}");
}

#[test]
fn a_trace_only_queues_inspect_dimensions_without_screen_bytes() {
    let (tx, rx) = sync_channel(SLOTS);
    let view = View { recording: None, trace: true, shared: Arc::default() };
    let tap = Tap { tx, view, origin: Instant::now(), client: Arc::default() };
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 0, inspect: true, display: None };
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: 0,
        marked: 0,
        arrived: 0,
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
    tap.video(&Arc::from([4; 600]), mark, 0, Some(timing));
    let entry = rx.try_recv().unwrap();
    let Data::Video { bytes, inspect_size, .. } = entry.data else { panic!("missing inspect") };
    assert_eq!(inspect_size, Some([1504, 846]));
    assert_eq!((bytes.map_or(0, |b| b.len()), entry.bytes), (0, 0));
}

#[test]
fn the_cap_keeps_complete_entries_and_finalizes_the_files() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), 600).unwrap();
    let view = output.view();
    let tap = output.tap().unwrap();
    tap.audio(false, 2, &[7; 3], Some(&Arc::from([0.5; 3])));
    tap.video(&Arc::from([4; 600]), VideoMark { seq: 1, epoch: 1, ntp_ms: 0, mono_ns: 0, inspect: false, display: None }, 0, None);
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

#[test]
fn a_frame_sent_before_its_present_target_has_a_negative_composition_and_a_positive_capture_to_send() {
    let ms = |ms: u64| ms * 1_000_000;
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: ms(30),
        marked: ms(12),
        arrived: ms(12),
        submitted: ms(13),
        accepted: Some(ms(14)),
        encoded: ms(17),
        inspect_selected: None,
        inspect_for: None,
        inspect_size: None,
        fresh: true,
        seq: 4,
        reason: Some("change"),
        postponed: false,
    };
    let send = VideoSend::of(&timing, ms(20));
    assert_eq!((send.reason, send.composed_mono_ns), (Some("change"), ms(30)));
    assert_eq!((send.composition_to_send_us, send.repeat), (Some(-10_000), false), "written 10 ms before its composition stamp: signed");
    assert_eq!(send.capture_to_send_us, 8_000);
    assert_eq!(
        (send.capture_to_encoder_us, send.encode_us, send.encoder_work_us, send.encoded_to_send_us),
        (1_000, 4_000, Some(3_000), 3_000)
    );
    let late = VideoSend::of(&timing, ms(33));
    assert_eq!((late.composition_to_send_us, late.capture_to_send_us), (Some(3_000), 21_000));
    // The same picture sent again a second later: its age is not a send delay.
    let again = portos_skydive_transport::timing::VideoTiming {
        fresh: false,
        marked: ms(1_030),
        arrived: ms(1_030),
        submitted: ms(1_031),
        encoded: ms(1_033),
        ..timing
    };
    let again = VideoSend::of(&again, ms(1_035));
    assert_eq!((again.repeat, again.composition_to_send_us, again.composed_mono_ns), (true, None, ms(30)));
    assert_eq!(again.capture_to_send_us, 5_000, "a repeat counts from when it was resent");
    let still = portos_skydive_transport::timing::VideoTiming { inspect_selected: Some(ms(10)), reason: None, accepted: None, ..timing };
    let still = VideoSend::of(&still, ms(20));
    assert_eq!(
        (still.reason, still.capture_to_encoder_us, still.encoder_work_us),
        (None, 3_000, None),
        "an inspect counts from its selection"
    );
}

#[test]
fn a_fresh_frame_splits_its_capture_into_arrival_and_the_wait_for_the_encoder() {
    let ms = |us: u64| us * 1_000;
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: ms(10_000),
        marked: ms(10_000),
        arrived: ms(11_500),
        submitted: ms(14_000),
        accepted: None,
        encoded: ms(17_000),
        inspect_selected: None,
        inspect_for: None,
        inspect_size: None,
        fresh: true,
        seq: 9,
        reason: Some("change"),
        postponed: false,
    };
    let send = VideoSend::of(&timing, ms(20_000));
    assert_eq!((send.composed_to_arrived_us, send.arrived_to_encoder_us), (Some(1_500), Some(2_500)));
    assert_eq!((send.encode_us, send.encoded_to_send_us, send.capture_to_send_us), (3_000, 3_000, 10_000), "the parts add up");
    let early = VideoSend::of(&portos_skydive_transport::timing::VideoTiming { captured: ms(12_000), ..timing }, ms(20_000));
    assert_eq!(early.composed_to_arrived_us, Some(-500), "taken before its composition stamp: signed");
    let again = VideoSend::of(&portos_skydive_transport::timing::VideoTiming { fresh: false, ..timing }, ms(20_000));
    assert_eq!((again.composed_to_arrived_us, again.arrived_to_encoder_us), (None, None), "a repeat's arrival is its picture's");
}

#[test]
fn every_recorded_frame_carries_its_capture_encode_and_send_times() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), 1 << 20).unwrap();
    let tap = output.tap().unwrap();
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: 0,
        marked: 0,
        arrived: 0,
        submitted: 0,
        accepted: None,
        encoded: 0,
        inspect_selected: None,
        inspect_for: None,
        inspect_size: None,
        fresh: false,
        seq: 1,
        reason: None,
        postponed: false,
    };
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 0, inspect: false, display: None };
    tap.video(&Arc::from([0, 0, 0, 1, 0x65, 1]), mark, 0, Some(timing));
    drop(tap);
    let path = output.view().recording().unwrap().path;
    drop(output);
    let index = fs::read_to_string(path.join("index.jsonl")).unwrap();
    let row = index.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).find(|r| r["type"] == "video.h264").unwrap();
    for key in ["composed_mono_ns", "capture_to_send_us", "capture_to_encoder_us", "encode_us", "encoded_to_send_us"] {
        assert!(row["data"][key].is_number(), "{key} on a frame without a send reason");
    }
    assert_eq!(row["data"]["repeat"], true, "the picture was not fresh");
    assert!(row["data"]["composition_to_send_us"].is_null(), "a repeat has no composition → send");
    assert!(row["data"]["composed_to_arrived_us"].is_null() && row["data"]["arrived_to_encoder_us"].is_null());
    assert!(row["data"]["send_reason"].is_null() && row["data"]["encoder_work_us"].is_null());
}

#[test]
fn a_fresh_recorded_frame_carries_its_arrival_split() {
    let dir = tempfile::tempdir().unwrap();
    let output = Output::open(opts(&dir, true, false), Instant::now(), 1 << 20).unwrap();
    let tap = output.tap().unwrap();
    let timing = portos_skydive_transport::timing::VideoTiming {
        captured: 1_000_000,
        marked: 1_000_000,
        arrived: 3_000_000,
        submitted: 4_000_000,
        accepted: None,
        encoded: 5_000_000,
        inspect_selected: None,
        inspect_for: None,
        inspect_size: None,
        fresh: true,
        seq: 1,
        reason: Some("change"),
        postponed: false,
    };
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 1, mono_ns: 1_000_000, inspect: false, display: None };
    tap.video(&Arc::from([0, 0, 0, 1, 0x65, 1]), mark, 0, Some(timing));
    drop(tap);
    let path = output.view().recording().unwrap().path;
    drop(output);
    let index = fs::read_to_string(path.join("index.jsonl")).unwrap();
    let row = index.lines().map(|l| serde_json::from_str::<serde_json::Value>(l).unwrap()).find(|r| r["type"] == "video.h264").unwrap();
    assert_eq!((&row["data"]["composed_to_arrived_us"], &row["data"]["arrived_to_encoder_us"]), (&json!(2_000), &json!(1_000)));
}
