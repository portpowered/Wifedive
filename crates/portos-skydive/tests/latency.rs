//! G2 latency budget on the real worker, fake input, synthetic frames and loopback str0m.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::indexing_slicing)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;

use std::io::Write;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use portos_skydive::worker::{Desktop, Session};
use portos_skydive_core::latency::CommandKind;
use portos_skydive_input::executor::DEFAULT_STEP;
use portos_skydive_session::latency::{LatencySummary, Stage};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::json;
use tracing_subscriber::util::SubscriberInitExt;

const MARKER: &str = "private-latency-probe";
const COMMANDS: usize = 3;
const SMOKE_CEILING_US: u64 = 3_000_000;

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct Interactive;

impl Desktop for Interactive {
    fn interactive(&self) -> bool {
        true
    }
}

fn script() -> Script {
    Script {
        steps: vec![
            Step::SessionCreated,
            Step::AwaitClient { type_: "input.text.append".into(), timeout: call::LIMIT },
            Step::Send(json!({"type":"memory.update","event_id":"private-ack-event",
                "update":{"update_id":"private-update","base_revision":0,"next_task_id":1,
                    "tasks":[],"delete_task_ids":[],"files":[],"delete_file_ids":[]}})),
            Step::SendFresh(json!({"type":"computer.commands","event_id":"private-command-event","batch_seq":1,"updates":[
                {"op":"ready","command_id":"private-click","command":{"type":"computer.click","button":"left"}},
                {"op":"ready","command_id":"private-key","command":{"type":"computer.press","character":"x"}},
                {"op":"ready","command_id":"private-scroll","command":{"type":"computer.scroll","dx":0,"dy":1440}}
            ]})),
        ],
        accept_text: false,
    }
}

fn assert_batch(summary: &LatencySummary) {
    for (stage, stats) in &summary.stages {
        assert!(stats.p50_us <= stats.p95_us && stats.p95_us <= stats.max_us, "{stage:?}: {stats:?}");
    }
    for stage in [Stage::ReceiveToTick, Stage::DecodeToStaged, Stage::InFlightWait, Stage::EncoderQueue, Stage::EncoderWorkEstimate] {
        assert!(summary.stages.contains_key(&stage), "missing stage {stage:?}");
    }
    for stage in [Stage::EndToEnd, Stage::VisualEndToEnd] {
        assert_eq!(summary.stages[&stage].count, u64::try_from(COMMANDS).unwrap());
        assert!(summary.stages[&stage].max_us <= SMOKE_CEILING_US);
    }
    assert_eq!(summary.stages[&Stage::AckToStr0m].count, 1);
    assert_eq!(summary.stages[&Stage::SendInputStep].count, 7);
    let scroll = summary.slowest.iter().find(|a| a.kind == CommandKind::Scroll).unwrap();
    assert_eq!(scroll.input_steps, 4);
    assert_eq!(scroll.timings_us[&Stage::InputPacingRequested], u64::try_from((DEFAULT_STEP * 3).as_micros()).unwrap());
    assert!(scroll.ticks_waited >= 2);
}

fn wait_status(worker: &Session, stage: Stage, ready: impl Fn(&serde_json::Value) -> bool) -> serde_json::Value {
    let deadline = Instant::now() + call::LIMIT;
    loop {
        let status = worker.status().to_json();
        if ready(&status) {
            return status;
        }
        assert!(
            Instant::now() < deadline,
            "the fake call did not produce {stage:?}; phase: {}, stages: {}",
            status["phase"],
            status["latency"]["stages"]
        );
        std::thread::park_timeout(Duration::from_millis(2));
    }
}

fn assert_inspect(worker: &Session, peer: &FakeSkydive) {
    let frames = peer.video_frames();
    let stamp = frames.last().and_then(|frame| frame.stime).unwrap();
    peer.push(json!({"type":"computer.commands","event_id":"private-inspect-event","batch_seq":2,"updates":[
        {"op":"ready","command_id":"private-inspect","command":{"type":"computer.inspect"},"input_video_capture_ntp_ms":stamp}
    ]}));
    let deadline = Instant::now() + call::LIMIT;
    let still = loop {
        if let Some(still) = peer.video_frames().iter().find(|f| f.idr && f.stime.is_some_and(|t| t > stamp)).and_then(|f| f.stime) {
            break still;
        }
        assert!(Instant::now() < deadline, "the inspect did not send a synthetic still");
        std::thread::park_timeout(Duration::from_millis(2));
    };
    peer.push(json!({"type":"computer.inspect.started","input_video_capture_ntp_ms":still}));
    let status = wait_status(worker, Stage::InspectWriteToCompletion, |status| {
        status["latency"]["stages"]["inspect_write_to_completion"]["count"] == 1
    });
    let summary: LatencySummary = serde_json::from_value(status["latency"].clone()).unwrap();
    let inspect = summary.slowest.iter().find(|a| a.kind == CommandKind::Inspect).unwrap();
    assert!(inspect.timings_us[&Stage::InspectToCompletion] <= SMOKE_CEILING_US);
    assert_eq!(summary.stages[&Stage::InspectSettle].count, 1);
    assert_eq!(summary.last_inspect_size, Some([1024, 660]));
    assert_eq!(inspect.inspect_size, summary.last_inspect_size);
    assert!(status["latency"]["estimates"]["speech_to_first_event"].as_str().unwrap().contains("estimate"));
    assert!(status["latency"]["estimates"]["ice_rtt"].as_str().unwrap().contains("estimate"));
}

#[test]
fn a_scripted_input_batch_reports_end_to_end_latency_on_loopback() {
    let log = Log::default();
    tracing_subscriber::fmt()
        .without_time()
        .with_ansi(false)
        .with_writer({
            let log = log.clone();
            move || log.clone()
        })
        .finish()
        .try_init()
        .unwrap();
    let peer = FakeSkydive::start(script());
    let endpoint = peer.endpoint();
    let worker = Session::new(
        Box::new(move || {
            let (mut deps, _) = call::deps(&endpoint);
            deps.slow_action_threshold_ms = 1;
            Ok(deps)
        }),
        Box::new(Interactive),
    );
    worker.say(MARKER.into()).unwrap();
    let live = wait_status(&worker, Stage::VisualEndToEnd, |status| status["latency"]["stages"]["visual_end_to_end"]["count"] == COMMANDS);
    assert_batch(&serde_json::from_value(live["latency"].clone()).unwrap());
    assert_inspect(&worker, &peer);
    let report = worker.end().unwrap();
    let status = worker.status().to_json();
    peer.shutdown();
    assert_eq!(portos_skydive::worker::unjoined_threads(), 0);
    assert_eq!(serde_json::from_value::<LatencySummary>(status["latency"].clone()).unwrap(), report.latency);
    eprintln!("latency budget samples: {:?}", report.latency.stages);
    let output = String::from_utf8(log.0.lock().unwrap().clone()).unwrap();
    assert!(output.contains("skydive slow action"));
    for secret in
        FAKE_SECRETS.into_iter().chain([MARKER, "private-click", "private-key", "private-scroll", "private-update", "private-inspect"])
    {
        assert!(
            !output.contains(secret) && !live.to_string().contains(secret) && !status.to_string().contains(secret),
            "diagnostics leaked private data"
        );
    }
}
