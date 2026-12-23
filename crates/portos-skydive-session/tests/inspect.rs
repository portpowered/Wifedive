//! A fake 1080p display, the real capture lane and the real RTC writer on loopback.
#![allow(clippy::unwrap_used, clippy::expect_used)]

mod call;

use std::fs;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_skydive_media::{Size, nal};
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::session::{OutputOptions, Session, SessionHandle};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FAKE_SECRETS, FAKE_SESSION_ID, FakeSkydive, Script};
use serde_json::{Value, json};

#[track_caller]
fn until<T>(mut read: impl FnMut() -> Option<T>) -> T {
    let deadline = Instant::now() + call::LIMIT;
    loop {
        if let Some(value) = read() {
            return value;
        }
        assert!(Instant::now() < deadline, "offline inspect did not reach the expected state");
        std::thread::yield_now();
    }
}

fn start(peer: &FakeSkydive, script: fake::Shared, record: Option<&Path>) -> (SessionHandle, u64) {
    let (mut deps, _) = call::deps(&peer.endpoint());
    deps.media = Box::new(CaptureLane::spawn(fake::builder(script), Arc::default()).unwrap());
    if let Some(dir) = record {
        deps.output = OutputOptions { data_dir: Some(dir.to_owned()), trace: true, record: true, ..OutputOptions::default() };
    }
    let session = Session::start(deps).unwrap();
    until(|| session.status().opened.then_some(()));
    // A frame from after the opening, whose mark the loop has (see `call::marked_stime`).
    let opened = peer.seen().newest_stime;
    let context = until(|| call::marked_stime(peer, true, opened));
    request(peer, context);
    (session, context)
}

fn request(peer: &FakeSkydive, context: u64) {
    peer.push(json!({"type":"computer.commands","event_id":"batch","batch_seq":1,"updates":[
        {"op":"ready","command_id":"still","command":{"type":"computer.inspect"},"input_video_capture_ntp_ms":context}
    ]}));
}

fn answer(peer: &FakeSkydive) -> Value {
    until(|| peer.received().into_iter().find(|m| m["type"] == "computer.command.results").map(|m| m["results"][0].clone()))
}

fn still_after(peer: &FakeSkydive, script: &fake::Shared, context: u64) -> u64 {
    // A PLI can also force a context IDR. Wait for the fake encoder's inspect stamp at the peer.
    until(|| {
        let stamp = fake::lock(script).inspect_stamp.filter(|t| *t > context)?;
        peer.video_frames().iter().find(|f| f.idr && f.stime == Some(stamp))?.stime
    })
}

#[test]
fn a_stalled_inspect_or_a_stale_start_times_out_despite_fresh_telemetry() {
    for stalled in [true, false] {
        let peer = FakeSkydive::start(Script::input_text());
        let script = fake::Shared::default();
        if stalled {
            fake::lock(&script).stall_inspect();
        }
        let (session, context) = start(&peer, script.clone(), None);
        let after = if stalled { context } else { still_after(&peer, &script, context) };
        let other = until(|| peer.video_frames().last().filter(|f| !f.idr)?.stime.filter(|t| *t > after));
        peer.push(json!({"type":"telemetry.frame","frame_id":7,"input_video_capture_ntp_ms":other}));
        // Stale: more than the reference's 50 ms window before the command.
        let stamp = if stalled { other } else { context - 51 };
        peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":stamp}));
        let result = answer(&peer);
        if stalled {
            until(|| (!fake::lock(&script).inspect).then_some(()));
        }
        let report = session.stop();
        peer.shutdown();
        assert_eq!(result["status"], "failed");
        assert_eq!(result["code"], "inspection_timeout");
        assert_eq!(report.latency.last_inspect_size, (!stalled).then_some([1504, 846]));
    }
}

#[test]
fn persistent_missing_parameter_sets_time_out_without_starving_context_or_the_next_inspect() {
    let peer = FakeSkydive::start(Script::input_text());
    let script = fake::Shared::default();
    fake::lock(&script).encoder.omit_inspect_parameters = true;
    let (session, _) = start(&peer, script.clone(), None);
    let refused_at = until(|| {
        let s = fake::lock(&script);
        (s.refused_stills >= 2).then_some(s.inspect_stamp?)
    });
    let before = until(|| peer.video_frames().last().filter(|f| !f.idr)?.stime.filter(|t| *t > refused_at));
    peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":before}));
    let first = answer(&peer);
    assert_eq!(first["status"], "failed");
    assert_eq!(first["code"], "inspection_timeout");
    assert_eq!(session.status().media.inspects_sent, 0);
    let latest = peer.video_frames().last().unwrap().stime.unwrap();
    assert!(latest > before);
    let context = until(|| call::marked_stime(&peer, true, Some(latest)));
    {
        let mut s = fake::lock(&script);
        assert_eq!((s.refused_stills, s.builds), (2, 1));
        s.encoder.omit_inspect_parameters = false;
    }
    peer.push(json!({"type":"computer.commands","event_id":"retry","batch_seq":2,"updates":[
        {"op":"ready","command_id":"next","command":{"type":"computer.inspect"},"input_video_capture_ntp_ms":context}
    ]}));
    let still = still_after(&peer, &script, context);
    assert!(still > context);
    peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":context}));
    let second =
        until(|| peer.received().into_iter().find(|m| m["type"] == "computer.command.results" && m["results"][0]["command_id"] == "next"));
    let report = session.stop();
    peer.shutdown();
    assert_eq!(second["results"][0]["status"], "succeeded");
    assert_eq!(report.media.inspects_sent, 1);
    assert_eq!(report.latency.last_inspect_size, Some([1504, 846]));
}

fn checked_file(path: &Path) -> Vec<u8> {
    let bytes = fs::read(path).unwrap();
    for secret in FAKE_SECRETS {
        assert!(!bytes.windows(secret.len()).any(|w| w == secret.as_bytes()), "secret in output");
    }
    bytes
}

fn row(path: &Path, kind: &str) -> Value {
    let bytes = checked_file(path);
    std::str::from_utf8(&bytes)
        .unwrap()
        .lines()
        .map(|line| serde_json::from_str::<Value>(line).unwrap())
        .find(|line| line["type"] == kind && (kind != "video.h264" || line["data"]["capture_mark"]["inspect"] == true))
        .expect("written inspect picture")["data"]
        .clone()
}

#[test]
fn the_acknowledged_still_matches_the_recorded_idr_and_latency_dimensions() {
    let home = TestHome::new();
    let peer = FakeSkydive::start(Script::input_text());
    let script = fake::Shared::default();
    let (session, context) = start(&peer, script.clone(), Some(home.path()));
    let still = still_after(&peer, &script, context);
    peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":still}));
    let result = answer(&peer);
    let report = session.stop();
    peer.shutdown();
    assert_eq!(result["status"], "succeeded");
    assert_eq!(report.latency.last_inspect_size, Some([1504, 846]));
    // The inspect is among the slowest actions only when it took long enough to rank; where it is,
    // it carries the same size.
    for action in report.latency.slowest.iter().filter(|a| a.inspect_size.is_some()) {
        assert_eq!(action.inspect_size, report.latency.last_inspect_size);
    }
    let dir = fs::read_dir(home.path().join("recordings")).unwrap().next().unwrap().unwrap().path();
    let data = row(&dir.join("index.jsonl"), "video.h264");
    let trace = fs::read_dir(home.path().join("traces")).unwrap().next().unwrap().unwrap().path();
    assert_eq!(row(&trace, "inspect_frame"), json!({"inspect_size":[1504,846]}));
    assert_eq!(data["stime"], still);
    assert_eq!(data["capture_mark"]["inspect_size"], json!([1504, 846]));
    let bytes = checked_file(&dir.join("screen.h264"));
    let offset = usize::try_from(data["offset"].as_u64().unwrap()).unwrap();
    let len = usize::try_from(data["bytes"].as_u64().unwrap()).unwrap();
    let au = &bytes[offset..offset + len];
    assert_eq!(nal::inspect_picture(au), Some(Size::new(1504, 846)));
    let summary = nal::summarize(au);
    assert_eq!(summary.stime.unwrap().ntp_ms().0, still);
    assert_eq!(summary.sps.unwrap().profile_level_id()[2], nal::INSPECT_LEVEL);
    assert_eq!(nal::nal_units(au).map(nal::nal_type).collect::<Vec<_>>(), [nal::NAL_SEI, nal::NAL_SPS, nal::NAL_PPS, nal::NAL_IDR]);
}

#[test]
fn a_matching_start_cannot_rescue_a_rejected_transport_write() {
    use std::sync::atomic::{AtomicUsize, Ordering};

    let peer = FakeSkydive::start(Script::input_text());
    let (mut deps, _) = call::deps(&peer.endpoint());
    let script = Arc::new(Mutex::new(fake::Script::default()));
    deps.media = Box::new(CaptureLane::spawn(fake::builder(script.clone()), Arc::default()).unwrap());
    let rejected = Arc::new(AtomicUsize::new(0));
    deps.transport.reject_media_writes = Some(rejected.clone());
    let created = json!({"type":"session.created","event_id":"open","session":{
        "id":FAKE_SESSION_ID,"state_revision":0,"window_index":0,
        "history":{"id":deps.init.history.id,"number":deps.init.history.number,"resume":deps.init.history.resume,
            "retention_days":30,"remaining_items":deps.init.history.remaining_items},"computer":{"platform":"macos"}
    }});
    let session = Session::start(deps).unwrap();
    // The scripted peer normally waits for its first video before opening the session.
    until(|| (rejected.load(Ordering::Relaxed) > 0 && peer.seen().channel_open).then_some(()));
    peer.push(created);
    until(|| {
        assert!(!session.status().ended, "session ended before opening");
        session.status().opened.then_some(())
    });
    // The peer sees no frames here, so stamp with the source's last frame. The lane tells the loop
    // its mark before the source steps again: wait for that step, or the command can reach the
    // loop before the mark and be skipped as stale.
    let (stamp, seq) = {
        let source = fake::lock(&script);
        (source.clock.unwrap().ntp_ms(source.last_mono).0, source.seq)
    };
    until(|| (fake::lock(&script).seq > seq).then_some(()));
    request(&peer, stamp);
    let still = until(|| fake::lock(&script).inspect_stamp);
    until(|| (session.status().media.inspects_sent == 1).then_some(()));
    peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":still}));
    let result = answer(&peer);
    let report = session.stop();
    peer.shutdown();
    assert_eq!(result["status"], "failed");
    assert_eq!(result["code"], "inspection_timeout");
    assert_eq!(report.link.video_frames_sent, 0);
    assert!(report.link.video_frames_dropped > 1);
    assert_eq!(report.latency.last_inspect_size, None);
}
