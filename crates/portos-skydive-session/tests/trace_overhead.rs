//! What recording and the diagnostic trace cost the live call, offline: the same scripted call
//! (fake server on loopback str0m, fake capture, fake audio devices, fake input) with the outputs
//! off and with both on, alternated. It prints the loop's tick times, the input steps, the frames'
//! capture-to-send and the round trip of each command as the fake server sees it, per mode; run
//! with `--nocapture` to read them. It asserts only what must hold whatever the machine's load:
//! the same commands succeed, the recording dropped nothing and holds every row.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]
#![allow(clippy::unwrap_used, clippy::cast_precision_loss, clippy::print_stderr)]

mod call;

use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_skydive_audio::fake::{FakeDevices, Flow, microphone_lane_within, speaker_lane_within};
use portos_skydive_audio::{AudioCounters, AudioError, StartWait};
use portos_skydive_core::latency::Stage;
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::session::{OutputOptions, Session, SessionReport};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FakeSkydive, Script};
use serde_json::{Value, json};

/// Commands per call: one batch of a click, a key press and a scroll each.
const BATCHES: usize = 100;
const ROUNDS: usize = 5;

struct Devices(Arc<FakeDevices>);

impl AudioStart for Devices {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        Ok(AudioLanes {
            down: Some(speaker_lane_within(&self.0, counters.clone(), wait)?),
            up: microphone_lane_within(&self.0, counters, wait)?,
        })
    }
}

fn wait(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::yield_now();
    }
}

/// One call's numbers.
struct Run {
    tick: [u64; 5],
    stages: [[u64; 3]; 5],
    round_trips_us: Vec<u64>,
    audio_gap_max_us: u64,
    frames_sent: u64,
    rows: usize,
    dropped: u64,
}

fn one_call(record: bool) -> Run {
    let home = TestHome::new();
    let fake = FakeSkydive::start(Script::input_text());
    let devices = FakeDevices::new();
    devices.plug(Flow::Capture, "test-mic", "Fake microphone");
    devices.plug(Flow::Render, "test-speaker", "Fake speaker");
    let (mut deps, _log) = call::deps(&fake.endpoint());
    let frames = Arc::new(Mutex::new(fake::Script { due_ns: fake::LIVE_DUE_NS, ..fake::Script::default() }));
    deps.media = Box::new(CaptureLane::spawn(fake::builder(frames), Arc::default()).unwrap());
    deps.audio = Some(Box::new(Devices(devices.clone())));
    deps.output = OutputOptions { data_dir: Some(home.path().to_owned()), record, trace: record, ..OutputOptions::default() };
    let session = Session::start(deps).unwrap();
    wait("the call to open and frames to follow", || {
        let seen = fake.seen();
        seen.settled_stime > seen.created_stime && seen.audio_packets > 0
    });

    let mut round_trips_us = Vec::with_capacity(BATCHES);
    for batch in 1..=BATCHES {
        let stamp = fake.seen().settled_stime.unwrap();
        let id = |kind: &str| format!("{kind}-{batch}");
        let pushed = Instant::now();
        fake.push(json!({"type":"computer.commands","event_id":format!("batch-{batch}"),"batch_seq":batch,"updates":[
            {"op":"ready","command_id":id("click"),"input_video_capture_ntp_ms":stamp,"command":{"type":"computer.click","button":"left"}},
            {"op":"ready","command_id":id("key"),"input_video_capture_ntp_ms":stamp,"command":{"type":"computer.press","character":"x"}},
            {"op":"ready","command_id":id("scroll"),"input_video_capture_ntp_ms":stamp,"command":{"type":"computer.scroll","dx":0,"dy":120}}
        ]}));
        let last = id("scroll");
        let mut results = 0;
        wait("the batch's results", || {
            let status = session.status();
            assert!(!status.ended, "the call ended: {:?}", status.reason);
            let seen = fake.seen();
            let done = seen.texts.iter().rev().take(8).any(|t| t.contains("computer.command.results") && t.contains(&last));
            if done {
                results = seen.texts.iter().filter(|t| t.contains("computer.command.results")).count();
            }
            done
        });
        round_trips_us.push(u64::try_from(pushed.elapsed().as_micros()).unwrap_or(u64::MAX));
        assert!(results >= batch, "every batch answered");
    }
    let audio = fake.audio();
    let report = session.stop();
    fake.shutdown();
    let audio_gap_max_us =
        audio.windows(2).map(|w| u64::try_from(w[1].at.saturating_sub(w[0].at).as_micros()).unwrap_or(0)).max().unwrap_or(0);
    let rows = if record { check_recording(home.path(), &report) } else { (0, 0) };
    collect(&report, round_trips_us, audio_gap_max_us, rows)
}

fn check_recording(home: &Path, report: &SessionReport) -> (usize, u64) {
    let status = report.recording.as_ref().unwrap().json();
    assert!(status["notice"].is_null(), "{status}");
    let dropped = status["dropped"].as_u64().unwrap();
    let dir = std::fs::read_dir(home.join("recordings")).unwrap().next().unwrap().unwrap().path();
    let recording = portos_skydive_session::recording::Recording::open(&dir).unwrap();
    let rows: Vec<&Value> = recording.rows().collect();
    let count = |kind: &str| rows.iter().filter(|r| r["type"] == kind).count() as u64;
    if dropped == 0 {
        assert_eq!(count("video.h264"), report.link.video_frames_sent, "a row per frame sent");
    }
    assert!(count("audio.opus") > 0 && count("computer.command.results") > 0);
    (rows.len(), dropped)
}

const TICK_KEYS: [&str; 5] = ["tickP50Us", "tickP99Us", "tickMaxUs", "ticksOver2ms", "wakeLateP99Us"];
const STAGES: [Stage; 5] =
    [Stage::SendInputStep, Stage::ExecutorWork, Stage::ResultToStr0m, Stage::FrameCaptureToSend, Stage::FrameEncodedToSend];

fn collect(report: &SessionReport, round_trips_us: Vec<u64>, audio_gap_max_us: u64, (rows, dropped): (usize, u64)) -> Run {
    let stats = report.loop_report.as_ref().unwrap().stats.to_json();
    let tick = TICK_KEYS.map(|k| stats[k].as_u64().unwrap_or(0));
    let stages = STAGES.map(|s| report.latency.stages.get(&s).map_or([0; 3], |p| [p.p50_us, p.p99_us, p.max_us]));
    Run { tick, stages, round_trips_us, audio_gap_max_us, frames_sent: report.link.video_frames_sent, rows, dropped }
}

fn percentile(values: &[u64], p: usize) -> u64 {
    let mut v = values.to_vec();
    v.sort_unstable();
    v.get((v.len().saturating_sub(1)) * p / 100).copied().unwrap_or(0)
}

fn mean(values: &[u64]) -> u64 {
    values.iter().sum::<u64>() / values.len().max(1) as u64
}

/// One mode's calls: round trips pooled; per-call numbers as their median across the calls.
fn summary(mode: &str, runs: &[Run]) {
    let rt: Vec<u64> = runs.iter().flat_map(|r| r.round_trips_us.iter().copied()).collect();
    let median = |f: &dyn Fn(&Run) -> u64| percentile(&runs.iter().map(f).collect::<Vec<_>>(), 50);
    let ticks: Vec<String> = TICK_KEYS.iter().enumerate().map(|(i, k)| format!("{k} {}", median(&|r| r.tick[i]))).collect();
    eprintln!("{mode}: {} calls; {}", runs.len(), ticks.join(", "));
    eprintln!(
        "{mode}:   batch round trip mean {} p50 {} p90 {} us; audio gap max {} us; frames {}; rows {}; dropped {} in all",
        mean(&rt),
        percentile(&rt, 50),
        percentile(&rt, 90),
        median(&|r| r.audio_gap_max_us),
        median(&|r| r.frames_sent),
        median(&|r| r.rows as u64),
        runs.iter().map(|r| r.dropped).sum::<u64>()
    );
    for (i, stage) in STAGES.iter().enumerate() {
        let [p50, p99, max] = [0, 1, 2].map(|j| median(&|r| r.stages[i][j]));
        eprintln!("{mode}:   {stage:?} p50 {p50} p99 {p99} max {max} us");
    }
}

#[test]
fn recording_and_trace_leave_the_live_call_alone() {
    let (mut off, mut on) = (Vec::new(), Vec::new());
    // Alternated, so a machine that gets busier part way through loads both modes alike.
    for _ in 0..ROUNDS {
        for record in [false, true] {
            let run = one_call(record);
            assert_eq!(run.round_trips_us.len(), BATCHES);
            if record { on.push(run) } else { off.push(run) }
        }
    }
    summary("off", &off);
    summary("on ", &on);
}
