use super::*;
use crate::trace::{Options, Output};
use portos_skydive_media::clock as media;
use serde_json::Value;

/// Records what the collector publishes and returns the `index.jsonl` rows.
fn recorded(run: impl FnOnce(Rig)) -> Vec<Value> {
    recorded_with(|rig, _| run(rig))
}

/// [`recorded`], with the recording's tap for wire rows.
fn recorded_with(run: impl FnOnce(Rig, crate::trace::Tap)) -> Vec<Value> {
    let home = portos_testkit::TestHome::new();
    let mut rig = Rig::new(0);
    let options = Options { data_dir: Some(home.path().to_owned()), record: true, trace: false, ..Options::default() };
    let output = Output::start(options, rig.instant).unwrap().unwrap();
    let (_changes, rx) = observations(8);
    let clock = media::ClockMap { mono0: media::MonoTime(0), ntp0: media::NtpMs(0) }.into();
    rig.collector.e2e.connect(clock, rig.collector.origin, output.tap(), rx);
    run(rig, output.tap().unwrap());
    drop(output);
    let path = std::fs::read_dir(home.path().join("recordings")).unwrap().next().unwrap().unwrap().path();
    let mut recording = crate::recording::Recording::open(&path).unwrap();
    let replay = recording.e2e_latency().unwrap();
    assert_eq!((replay.incomplete, replay.mismatches), (false, 0), "the new rows keep the e2e replay complete");
    recording.rows().cloned().collect()
}

fn row<'a>(rows: &'a [Value], event: &str) -> &'a Value {
    &rows.iter().find(|r| r["type"] == event).unwrap_or_else(|| panic!("no {event} row"))["data"]
}

/// The server's opaque command id, as a `computer.commands` row the recorder redacts.
fn commands(tap: &crate::trace::Tap, ids: &[&str]) {
    let updates: Vec<Value> = ids.iter().map(|id| serde_json::json!({"command_id": id, "op": "ready"})).collect();
    let message = serde_json::json!({"type": "computer.commands", "batch_seq": 1, "updates": updates});
    tap.message(true, false, message.to_string().as_bytes());
}

/// The stand-in the recording gave each command id in its `computer.commands` rows.
fn wire_ids(rows: &[Value]) -> Vec<Value> {
    rows.iter()
        .filter(|r| r["type"] == "computer.commands")
        .flat_map(|r| r["data"]["updates"].as_array().unwrap())
        .map(|u| u["command_id"].clone())
        .collect()
}

#[test]
fn every_action_gets_one_row_with_absolute_stage_stamps() {
    let rows = recorded_with(|mut rig, tap| {
        commands(&tap, &["other", "fill88"]);
        rig.id = IdStr::new("fill88").unwrap();
        rig.capture = Some(NtpMs(1_766_000_000_123));
        let stage_time = |stage| match stage {
            Stage::ReceiveToTick => TICK_US - 1,
            Stage::InputToCapture => FRAME_US,
            Stage::InputPacing => STEP_US,
            _ => 1,
        };
        let finished = rig.action(stage_time);
        let presented = usec(finished + 5);
        rig.collector.mark(Decode::Presented { id: IdStr::new("cmd:9").unwrap(), at: presented, ok: true }, presented);
        rig.collector.mark(Decode::Presented { id: rig.id, at: presented, ok: true }, presented);
        let now = rig.frame(finished, stage_time);
        rig.collector.poll(now, false);
        rig.collector.finish_call(now);
    });
    let data = row(&rows, "e2e.action_stages");
    assert_eq!(rows.iter().filter(|r| r["type"] == "e2e.action_stages").count(), 1);
    let presented = data["stamps"]["presented_ns"].as_u64().unwrap();
    assert_eq!(presented - data["stamps"]["executed_ns"].as_u64().unwrap(), 5 * NS_PER_US, "the overlay presented it 5 µs after");
    assert_eq!((data["version"].as_u64(), data["stages_version"].as_u64()), (Some(1), Some(4)));
    assert_eq!(wire_ids(&rows), ["cmd:1", "cmd:2"]);
    assert_eq!((data["command_id"].as_str(), data["batch_seq"].as_u64(), data["action"].as_u64()), (Some("cmd:2"), Some(1), Some(1)));
    assert_eq!(data["capture_ntp_ms"], 1_766_000_000_123_u64, "the server's input_video_capture_ntp_ms");
    assert!(!rows.iter().any(|r| r.to_string().contains("fill88")), "the server's own id never reaches the file");
    assert_eq!((data["kind"].as_str(), data["outcome"].as_str(), data["frame_seq"].as_u64()), (Some("scroll"), Some("succeeded"), Some(7)));
    assert_eq!((data["ticks_waited"].as_u64(), data["waiting_for"].is_null()), (Some(1), true));
    let order = [
        "received_ns",
        "decoded_ns",
        "staged_ns",
        "selected_ns",
        "dispatched_ns",
        "input_first_ns",
        "input_last_ns",
        "executed_ns",
        "result_queued_ns",
        "result_sent_ns",
    ];
    let stamps: Vec<u64> = order.iter().map(|k| data["stamps"][k].as_u64().unwrap_or_else(|| panic!("{k} missing"))).collect();
    assert!(stamps.windows(2).all(|w| w[0] <= w[1]), "stamps in stage order: {stamps:?}");
    assert_eq!(data["stamps"]["received_ns"], 0);
    assert_eq!(data["stamps"]["staged_ns"], (TICK_US + 2) * NS_PER_US, "the tick, then decode and staging 1 µs apart");
    let composed = data["stamps"]["frame_composed_ns"].as_u64().unwrap();
    assert_eq!(composed, data["stamps"]["input_last_ns"].as_u64().unwrap() + FRAME_US * NS_PER_US);
    assert_eq!(data["stamps"]["frame_captured_ns"].as_u64(), Some(composed), "taken at its composition time");
    assert!(data["stamps"]["frame_sent_ns"].as_u64().unwrap() > composed);
    input_steps(data);
}

/// The rig's two wheel steps, on the row's clock.
fn input_steps(data: &Value) {
    let steps = data["input_steps"].as_array().expect("the executor's steps");
    assert_eq!(steps.len(), 2);
    assert!(data.get("input_steps_omitted").is_none() && data.get("waited_for").is_none(), "nothing omitted, nothing ahead");
    assert_eq!(
        (&steps[0]["kind"], &steps[0]["calls"], &steps[0]["accepted"]),
        (&Value::from("wheel"), &Value::from(1), &Value::from(true))
    );
    assert_eq!(steps[0]["start_ns"], data["stamps"]["input_first_ns"], "on the row's clock");
    assert_eq!(steps[1]["send_end_ns"], data["stamps"]["input_last_ns"]);
    assert!(steps[0].get("hook_entered_ns").is_none(), "no hook stamp when the hook saw nothing");
    assert_eq!((&steps[1]["hook_entered_ns"], &steps[1]["hook_left_ns"]), (&steps[1]["start_ns"], &steps[1]["end_ns"]));
    let gap = steps[1]["start_ns"].as_u64().unwrap() - steps[0]["end_ns"].as_u64().unwrap();
    assert_eq!(gap, STEP_US * NS_PER_US, "the pace between the two steps");
}

#[test]
fn a_queued_action_names_the_command_it_waited_for() {
    let rows = recorded(|mut rig| {
        rig.id = IdStr::new("first").unwrap();
        // Selected at 5 µs, decided at 10 µs.
        let finished = rig.action(|_| 1);
        let second = IdStr::new("second").unwrap();
        let at = usec(finished + 2);
        rig.collector.route(Route::Result(second, [1; RESULT_KEY_BYTES], true, portos_skydive_core::latency::e2e::Outcome::Succeeded), at);
        rig.collector.command(CommandTrace {
            id: second,
            capture: None,
            kind: CommandKind::Click,
            forwarded: usec(finished - 2),
            staged: usec(finished - 1),
            selected: Some(usec(finished + 1)),
            waits_ns: [0; 4],
            ticks_waited: 1,
            decided: usec(finished + 2),
            stale: false,
            review: false,
        });
        rig.collector.poll(usec(finished + 3), false);
        rig.collector.finish_call(usec(finished + 3));
    });
    let queued: Vec<_> =
        rows.iter().filter(|r| r["type"] == "e2e.action_stages").map(|r| &r["data"]).filter(|d| !d["waited_for"].is_null()).collect();
    assert_eq!(queued.len(), 1, "only the second queued");
    assert_eq!(queued[0]["kind"], "click");
    assert_eq!(
        queued[0]["waited_for"],
        serde_json::json!({ "action": 1, "kind": "scroll", "busy_ns": 5 * NS_PER_US, "overlap_ns": NS_PER_US })
    );
}

#[test]
fn a_frame_composed_after_it_was_sent_keeps_capture_before_send() {
    let rows = recorded(|mut rig| {
        rig.id = IdStr::new("fill88").unwrap();
        let finished = rig.action(|stage| if stage == Stage::InputPacing { STEP_US } else { 1 });
        // A composition stamp 16 ms ahead (as the present target was before `stages_version` 4);
        // the capture mark is when it was taken (2 ms after the input), and str0m takes it 6 ms
        // after the input.
        let (marked, composed, written) = (finished + 2_000, finished + 18_000, finished + 6_000);
        let tag = VideoTiming {
            captured: usec(composed).0,
            marked: usec(marked).0,
            arrived: usec(marked + 200).0,
            submitted: usec(marked + 500).0,
            accepted: Some(usec(marked + 700).0),
            encoded: usec(marked + 3_000).0,
            inspect_selected: None,
            inspect_for: None,
            inspect_size: None,
            fresh: true,
            seq: 9,
            reason: Some("change"),
            postponed: false,
        };
        rig.rtc.observe(Timing::VideoWritten { tag, at: rig.instant + Duration::from_micros(written) });
        rig.collector.poll(usec(written + TICK_US), false);
        rig.collector.finish_call(usec(written + TICK_US));
    });
    let stamps = &row(&rows, "e2e.action_stages")["stamps"];
    let at = |k: &str| stamps[k].as_u64().unwrap_or_else(|| panic!("{k} missing"));
    assert!(at("frame_captured_ns") <= at("frame_sent_ns"), "capture → send is never negative");
    assert_eq!(at("frame_sent_ns") - at("frame_captured_ns"), 4_000 * NS_PER_US);
    assert_eq!(at("frame_composed_ns") - at("frame_sent_ns"), 12_000 * NS_PER_US, "the stamps are kept as given");
    let split = [at("frame_arrived_ns") - at("frame_captured_ns"), at("frame_encode_start_ns") - at("frame_arrived_ns")];
    assert_eq!(split, [200 * NS_PER_US, 300 * NS_PER_US], "taken from capture, then the wait for the encoder");
    assert_eq!(at("frame_encoded_ns") - at("frame_encode_start_ns"), 2_500 * NS_PER_US);
    assert_eq!(at("frame_sent_ns") - at("frame_encoded_ns"), 1_000 * NS_PER_US);
}

#[test]
fn an_action_without_a_completion_trace_still_gets_a_row() {
    let rows = recorded(|mut rig| {
        rig.id = IdStr::new("scroll-7").unwrap();
        rig.wire(|_| 1);
        rig.collector.finish_call(MonoTime::from_ms(50));
    });
    let data = row(&rows, "e2e.action_stages");
    assert_eq!(data["command_id"], "cmd:1", "the call's first protocol id");
    assert_eq!(data["waiting_for"], "staged_to_selected");
    assert!(data["stamps"]["staged_ns"].is_u64() && data["stamps"]["result_sent_ns"].is_null());
}

#[test]
fn a_memory_ack_row_follows_the_update_from_receipt_to_the_written_acknowledgement() {
    let rows = recorded(|mut rig| {
        let ms = MonoTime::from_ms;
        let key = event_key(EventIds::new(5).next_id());
        rig.collector.mark(Decode::MemoryApplied { received: ms(10), revision: 202 }, ms(12));
        rig.collector.mark(Decode::MemoryCommitted { committed: ms(15), revision: 202 }, ms(17));
        rig.collector.route(Route::MemoryAck(IdStr::new("mem-update-4").unwrap(), 202, key), ms(18));
        let at = rig.instant + Duration::from_millis(19);
        rig.rtc.observe(Timing::TextWritten { tag: TextTiming::Ack { key, enqueued: at }, at: rig.instant + Duration::from_millis(20) });
        rig.collector.poll(ms(21), false);
        rig.collector.finish_call(ms(30));
    });
    let data = row(&rows, "e2e.memory_ack");
    assert_eq!((data["ack_version"].as_u64(), data["update_id"].as_str(), data["revision"].as_u64()), (Some(1), Some("upd:1"), Some(202)));
    let ms: Vec<u64> = ["received_ns", "applied_ns", "committed_ns", "ack_queued_ns", "ack_sent_ns"]
        .iter()
        .map(|k| data["stamps"][k].as_u64().unwrap() / NS_PER_MS)
        .collect();
    assert_eq!(ms, [10, 12, 15, 18, 20]);
    assert_eq!(rows.iter().filter(|r| r["type"] == "e2e.memory_ack").count(), 1);
}

#[test]
fn a_slow_tick_is_one_row_with_its_inputs_and_effects_by_name() {
    let rows = recorded(|mut rig| {
        let work = crate::run_loop::TickWork { inputs: [3, 0, 1, 0, 2, 0, 1], effects: [4, 1, 0, 2, 1, 0, 1], text_bytes: 40_960 };
        rig.collector.slow_tick(MonoTime::from_ms(40), 2_750_000, &work);
        rig.collector.finish_call(MonoTime::from_ms(50));
    });
    assert_eq!(rows.iter().filter(|r| r["type"] == "e2e.slow_tick").count(), 1);
    let data = row(&rows, "e2e.slow_tick");
    assert_eq!((data["at_ns"].as_u64(), data["duration_us"].as_u64()), (Some(40 * NS_PER_MS), Some(2_750)));
    let inputs = serde_json::json!({"transport": 3, "job": 0, "capture": 1, "hooks": 0, "executor": 2, "store": 0, "ui": 1});
    let effects = serde_json::json!({"transport": 4, "executor": 1, "capture": 0, "overlay": 2, "store": 1, "job": 0, "ui": 1});
    assert_eq!((&data["inputs"], &data["effects"], data["text_bytes"].as_u64()), (&inputs, &effects, Some(40_960)));
}

/// A paced frame captured at `captured` ms: taken from capture 1 ms later, encoded at once 1 ms after.
fn paced(captured: u64, reason: &'static str, postponed: bool) -> VideoTiming {
    let ms = MonoTime::from_ms;
    VideoTiming {
        captured: ms(captured).0,
        marked: ms(captured).0,
        arrived: ms(captured + 1).0,
        submitted: ms(captured + 2).0,
        accepted: None,
        encoded: ms(captured + 2).0,
        inspect_selected: None,
        inspect_for: None,
        inspect_size: None,
        fresh: reason == "change",
        seq: captured,
        reason: Some(reason),
        postponed,
    }
}

#[test]
fn paced_frames_predictions_and_the_receivers_reports_reach_the_summary_and_the_recording() {
    let mut summary = None;
    let rows = recorded(|mut rig| {
        let ms = MonoTime::from_ms;
        let (predictions_tx, predictions) = observations(8);
        rig.collector.e2e.connect_predictions(predictions);
        // A change composed at 10 ms written at 13, a steady frame composed at 20 written at 44
        // (postponed onto a predicted composite).
        rig.rtc.observe(Timing::VideoWritten { tag: paced(10, "change", false), at: rig.instant + Duration::from_millis(13) });
        rig.rtc.observe(Timing::VideoWritten { tag: paced(20, "steady", true), at: rig.instant + Duration::from_millis(44) });
        rig.rtc.observe(Timing::IceRtt(4_000));
        rig.rtc.observe(Timing::IceRtt(5_000));
        rig.rtc.observe(Timing::RemoteCandidate(([192, 0, 2, 7], 3478).into()));
        rig.rtc.observe(Timing::VideoEgress { nacks: 3, plis: 1, firs: 0, packets_lost: Some(5), loss: Some(0.25) });
        let predicted = |hit, offset_ns| portos_skydive_media::pace::Prediction {
            input: portos_skydive_media::clock::MonoTime(ms(30).0),
            composite: portos_skydive_media::clock::MonoTime(ms(63).0),
            hit,
            offset_ns,
            postponed: true,
        };
        predictions_tx.observe(predicted(true, Some(0)));
        predictions_tx.observe(predicted(false, None));
        rig.collector.poll(ms(50), false);
        summary = Some(rig.collector.finish_call(ms(60)));
    });
    let summary = summary.unwrap();
    let video = summary.video.unwrap();
    assert_eq!((video.change_frames, video.steady_frames, video.postponed_frames), (1, 1, 1));
    assert_eq!((video.predictions_hit, video.predictions_missed), (1, 1));
    assert_eq!((video.nacks, video.plis, video.firs, video.packets_lost, video.loss_per_mille), (3, 1, 0, Some(5), Some(250)));
    assert_eq!(summary.stages[&Stage::ChangeToSend].max_us, 3_000, "composition to write");
    assert_eq!(summary.stages[&Stage::SteadyToSend].max_us, 24_000);
    let capture = summary.stages[&Stage::FrameCaptureToSend];
    assert_eq!((capture.count, capture.max_us), (2, 24_000), "every frame, from its capture mark");
    assert!((3_000..3_072).contains(&capture.p50_us) && capture.p99_us == 24_000);
    assert_eq!(summary.stages[&Stage::FrameEncode].count, 2);
    let sent = summary.stages[&Stage::FrameEncodedToSend];
    assert_eq!((sent.count, sent.max_us), (2, 22_000), "every frame, from the encoder's output");
    let (arrival, waited) = (summary.stages[&Stage::FrameArrival], summary.stages[&Stage::FrameArrivedToEncoder]);
    assert_eq!((arrival.count, arrival.max_us, waited.count, waited.max_us), (1, 1_000, 1, 1_000), "the new picture only");
    assert_eq!(summary.stages[&Stage::IceRtt].count, 2);
    let rtt: Vec<_> = rows.iter().filter(|r| r["type"] == "e2e.ice_rtt").map(|r| &r["data"]["rtt_us"]).collect();
    assert_eq!(rtt, [&Value::from(4_000), &Value::from(5_000)], "one row per report");
    assert_eq!(row(&rows, "e2e.remote_candidate")["addr"], "192.0.2.7:3478");
    let outcomes: Vec<_> =
        rows.iter().filter(|r| r["type"] == "e2e.prediction").map(|r| (&r["data"]["hit"], &r["data"]["offset_us"])).collect();
    assert_eq!(outcomes, [(&Value::Bool(true), &Value::from(0)), (&Value::Bool(false), &Value::Null)]);
    assert_eq!(row(&rows, "e2e.prediction")["predicted_ns"].as_u64().map(|ns| ns / NS_PER_MS), Some(63));
}
