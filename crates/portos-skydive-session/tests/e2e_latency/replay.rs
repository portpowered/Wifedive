use super::{CommandKind, call, scene, voice};
use portos_skydive_audio::{AudioCounters, AudioDown, AudioError, AudioUp, StartWait, WavEnd, WavSource};
use portos_skydive_input::fake::SinkEvent;
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart};
use portos_skydive_session::edge::capture::{CaptureLane, fake};
use portos_skydive_session::recording::Recording;
use portos_skydive_session::session::{OutputOptions, Session};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;
use std::sync::{Arc, Mutex};
use std::time::Instant;

struct Audio;
impl AudioStart for Audio {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, _: &StartWait) -> Result<AudioLanes, AudioError> {
        let src = WavSource::new(voice::clip(), WavEnd::Silence, true);
        Ok(AudioLanes { up: AudioUp::new(Box::new(src), counters.clone())?, down: Some(AudioDown::with_tap(counters)?.0) })
    }
}

fn wait(mut condition: impl FnMut() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !condition() {
        assert!(Instant::now() < deadline, "offline fixture deadline");
        std::thread::yield_now();
    }
}

pub fn check() {
    let home = TestHome::new();
    let fake = FakeSkydive::start(Script { steps: vec![Step::SessionCreated], accept_text: false });
    let (mut deps, log) = call::deps(&fake.endpoint());
    let frames = Arc::new(Mutex::new(fake::Script { change: Some(portos_skydive_media::change::Change::default()), ..Default::default() }));
    deps.media = Box::new(CaptureLane::spawn(fake::builder(frames.clone()), Arc::default()).unwrap());
    deps.audio = Some(Box::new(Audio));
    deps.output = OutputOptions { data_dir: Some(home.path().to_owned()), trace: true, record: true, ..OutputOptions::default() };
    let handle = Session::start(deps).unwrap();
    // 35 packets to speech end, then the configured 100 ms decision interval.
    wait(|| fake.audio().len() >= 40 && fake.script_finished() && !fake.video_frames().is_empty());
    let stamp = fake.video_frames().last().unwrap().stime.unwrap();
    fake.push(json!({"type":"computer.commands","event_id":"private-batch","batch_seq":1,"updates":[{
        "op":"ready","input_video_capture_ntp_ms":stamp,"command_id":"private-scroll",
        "command":{"type":"computer.scroll","dx":0,"dy":123}}]}));
    wait(|| log.events().iter().any(|e| matches!(e, SinkEvent::Wheel(..))));
    let before = fake::lock(&frames).seq;
    wait(|| fake::lock(&frames).seq > before);
    fake::lock(&frames).change = Some(scene::evidence(CommandKind::Scroll));
    wait(|| fake::lock(&frames).change.is_some_and(|c| c.tiles == 0));
    wait(|| fake.audio().len() >= 52 && fake.received().iter().any(|m| m["type"] == "computer.command.results"));
    let report = handle.stop();
    let live = report.latency.e2e.unwrap();
    assert_eq!(live.coverage.measured, 1, "{live:?}");
    assert!(live.last.unwrap().request_to_visible_us.unwrap() < 3_000_000);
    let folder = std::fs::read_dir(home.path().join("recordings")).unwrap().next().unwrap().unwrap().path();
    let mut recording = Recording::open(&folder).unwrap();
    let analysis = recording.e2e_latency().unwrap();
    assert!(!analysis.incomplete);
    assert_eq!(analysis.summary, live);
    let mut rows = 0;
    for row in recording.rows().filter(|r| r["signal"] == "diagnostic") {
        rows += 1;
        let line = row.to_string();
        for secret in FAKE_SECRETS.into_iter().chain(["private-batch", "private-scroll"]) {
            assert!(!line.contains(secret));
        }
    }
    assert!(rows > 10);
    fake.shutdown();
}
