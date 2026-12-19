use serde_json::{Value, json};

use super::model::Model;
use super::stats::{Spread, Tables, page, tables};

const MS: u64 = 1_000_000;

/// The clock origin: diagnostic `at_ns` is 1 ms behind `dt_ns`.
fn origin() -> Value {
    json!({"signal": "diagnostic", "type": "e2e.clock_origin", "dt_ns": 0,
           "data": {"event": "e2e.clock_origin", "at_ns": 0, "mono_ns": 2 * MS, "rec_ns": MS}})
}

fn diagnostic(at_ms: u64, data: Value) -> Value {
    let mut data = data;
    data["at_ns"] = json!(at_ms * MS);
    json!({"signal": "diagnostic", "type": data["event"], "dt_ns": (at_ms + 1) * MS, "data": data})
}

fn message(dir: &str, at_ms: u64, kind: &str, data: Value) -> Value {
    json!({"signal": dir, "type": kind, "dt_ns": at_ms * MS, "data": data})
}

fn stages(id: &str, kind: &str, received: u64, result: u64, visible: Option<u64>) -> Value {
    let mut stamps = json!({"received_ns": received * MS, "selected_ns": (received + 2) * MS, "result_sent_ns": result * MS});
    if let Some(v) = visible {
        stamps["frame_captured_ns"] = json!(v * MS);
    }
    diagnostic(
        result + 5,
        json!({"event": "e2e.action_stages", "command_id": id, "kind": kind, "batch_seq": 1, "action": 1,
        "outcome": "succeeded", "ticks_waited": 0, "stamps": stamps}),
    )
}

#[test]
fn a_change_is_visible_at_its_composition_time_from_stages_version_2() {
    let mut v2 = stages("cmd:1", "click", 10, 30, Some(48));
    v2["data"]["stages_version"] = json!(2);
    v2["data"]["stamps"]["frame_composed_ns"] = json!(50 * MS);
    let model = Model::read(vec![origin(), v2, stages("cmd:2", "click", 100, 140, Some(160))]);
    assert_eq!(model.actions[0].visible(), Some(51.0), "the composition time, not the earlier capture mark");
    assert_eq!(model.actions[0].at("frame_captured"), Some(49.0));
    assert_eq!(model.actions[1].visible(), Some(161.0), "version 1 wrote the composition time as frame_captured");
}

#[test]
fn version_3_rows_bring_the_frames_split_the_input_steps_and_what_an_action_queued_behind() {
    let mut v3 = stages("cmd:1", "click", 10, 30, Some(48));
    v3["data"]["stages_version"] = json!(3);
    for (k, ms) in [("frame_composed_ns", 48), ("frame_arrived_ns", 50), ("frame_encode_start_ns", 53), ("frame_encoded_ns", 56)] {
        v3["data"]["stamps"][k] = json!(ms * MS);
    }
    let steps = json!([{"kind": "button_down", "start_ns": 20 * MS, "send_start_ns": 20 * MS, "send_end_ns": 21 * MS, "end_ns": 21 * MS,
                        "calls": 1, "accepted": true}]);
    v3["data"]["input_steps"] = steps.clone();
    v3["data"]["waited_for"] = json!({"action": 0, "kind": "move", "busy_ns": 4 * MS, "overlap_ns": MS});
    let model = Model::read(vec![origin(), v3]);
    let a = &model.actions[0];
    assert_eq!((a.at("frame_arrived"), a.at("frame_encode_start"), a.at("frame_encoded")), (Some(51.0), Some(54.0), Some(57.0)));
    assert_eq!((&a.extra["input_steps"], &a.extra["waited_for"]["kind"]), (&steps, &json!("move")), "for the detail view");
}

#[test]
fn an_app_specific_change_gets_its_own_rows_next_to_any_new_composite() {
    // The stage row's frame is the cursor's composite at 48 ms; the click's own region changed at 80.
    let mut click = stages("cmd:1", "click", 10, 30, None);
    click["data"]["stamps"]["frame_composed_ns"] = json!(48 * MS);
    click["data"]["stamps"]["input_first_ns"] = json!(20 * MS);
    click["data"]["stamps"]["input_last_ns"] = json!(22 * MS);
    let evidence = diagnostic(
        90,
        json!({"event": "e2e.visual_evidence", "action": 1, "first_frame_ns": 48 * MS, "first_change_ns": 60 * MS, "first_region_ns": 80 * MS}),
    );
    let model = Model::read(vec![origin(), click, evidence]);
    let a = &model.actions[0];
    assert_eq!((a.visible(), a.app_change), (Some(49.0), Some(81.0)));
    assert_eq!(a.extra["evidence"], json!({"first_frame": 49.0, "first_change": 61.0, "first_region": 81.0}), "for the detail view");
    let t = tables(&model);
    let names: Vec<&str> = t.visible.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["click", "click: app-specific change"]);
    assert_eq!((t.visible[0].spread.unwrap().max, t.visible[1].spread.unwrap().max), (38.0, 70.0), "from received");
    assert_eq!(t.visible_input[1].spread.unwrap().max, 60.0, "from input_first");
}

#[test]
fn spread_is_the_mean_and_nearest_rank_percentiles() {
    let s = Spread::of(&(1..=20).rev().map(f64::from).collect::<Vec<_>>()).unwrap();
    assert_eq!((s.count, s.avg, s.median, s.p90, s.p95, s.max), (20, 10.5, 10.0, 18.0, 19.0, 20.0));
    let s = Spread::of(&[10.0, 20.0, 30.0, 40.0, 1000.0, f64::NAN]).unwrap();
    assert_eq!((s.count, s.avg, s.median, s.p90, s.p95, s.max), (5, 220.0, 30.0, 1000.0, 1000.0, 1000.0), "NaN is dropped");
    assert_eq!(Spread::of(&[4.0]).unwrap(), Spread { count: 1, avg: 4.0, median: 4.0, p90: 4.0, p95: 4.0, p99: 4.0, max: 4.0 });
    assert_eq!(Spread::of(&[]), None);
}

/// The row named `name` of a table.
fn row<'a>(rows: &'a [super::stats::Row], name: &str) -> &'a super::stats::Row {
    rows.iter().find(|r| r.name.starts_with(name)).unwrap_or_else(|| panic!("no {name}"))
}

#[test]
fn stage_and_ack_rows_give_the_summary_on_the_recording_axis() {
    let rows = vec![
        origin(),
        stages("cmd:1", "click", 10, 30, Some(50)),
        stages("cmd:2", "click", 100, 140, None),
        stages("cmd:3", "type_text", 200, 210, Some(260)),
        diagnostic(
            400,
            json!({"event": "e2e.memory_ack", "update_id": "upd:1", "revision": 3,
            "stamps": {"received_ns": 300 * MS, "applied_ns": 301 * MS, "committed_ns": 320 * MS, "ack_queued_ns": 321 * MS, "ack_sent_ns": 322 * MS}}),
        ),
        diagnostic(500, json!({"event": "e2e.speech_start", "turn": 1})),
        diagnostic(900, json!({"event": "e2e.speech_end", "turn": 1})),
        json!({"signal": "client_in", "type": "memory.update"}),
    ];
    let model = Model::read(rows);
    assert!(!model.legacy);
    assert_eq!(model.skipped, 1, "a row without a time is skipped");
    assert_eq!(model.actions[0].at("received"), Some(11.0), "at_ns + mono_ns - rec_ns");
    assert_eq!(model.speech, [(1, 501.0, Some(901.0))]);
    let Tables { ack, visible, .. } = tables(&model);
    let names: Vec<&str> = ack.iter().map(|r| r.name.as_str()).collect();
    assert_eq!(names, ["click", "type_text", "all commands", "memory.update → memory.updated"]);
    assert_eq!(ack[0].values, [20.0, 40.0]);
    assert_eq!(ack[0].spread.unwrap().avg, 30.0);
    assert_eq!(row(&ack, "all commands").spread.unwrap().count, 3);
    assert_eq!(row(&ack, "memory").spread.unwrap().median, 22.0);
    assert_eq!(visible[0].spread.unwrap(), Spread { count: 1, avg: 40.0, median: 40.0, p90: 40.0, p95: 40.0, p99: 40.0, max: 40.0 });
}

#[test]
fn an_older_recording_pairs_messages_and_e2e_rows() {
    let rows = vec![
        origin(),
        message("client_in", 10, "computer.commands", json!({"batch_seq": 4, "updates": [{"command_id": "cmd:9", "op": "begin"}]})),
        message("client_in", 20, "computer.commands", json!({"batch_seq": 5, "updates": [{"command_id": "cmd:9", "op": "ready"}]})),
        diagnostic(19, json!({"event": "e2e.batch_received", "batch": 2})),
        diagnostic(21, json!({"event": "e2e.command_ready", "batch": 2, "action": 1, "kind": "click"})),
        diagnostic(30, json!({"event": "e2e.input_first", "action": 1})),
        diagnostic(35, json!({"event": "e2e.input_last", "action": 1})),
        diagnostic(40, json!({"event": "e2e.result", "action": 1, "outcome": "succeeded"})),
        diagnostic(60, json!({"event": "e2e.visible_change", "action": 1})),
        message("client_out", 45, "computer.command.results", json!({"results": [{"command_id": "cmd:9", "status": "succeeded"}]})),
        message("client_in", 100, "memory.update", json!({"update": {"update_id": "upd:2"}})),
        message("client_out", 130, "memory.updated", json!({"update_id": "upd:2", "revision": 8})),
    ];
    let model = Model::read(rows);
    assert!(model.legacy);
    let a = &model.actions[0];
    assert_eq!((a.command_id.as_deref(), a.batch_seq, a.outcome.as_deref()), (Some("cmd:9"), Some(5), Some("succeeded")));
    assert_eq!((a.at("received"), a.result(), a.visible()), (Some(20.0), Some(45.0), Some(61.0)));
    assert_eq!((a.at("input_first"), a.at("input_last"), a.at("executed")), (Some(31.0), Some(36.0), Some(41.0)));
    assert_eq!((model.acks[0].revision, model.acks[0].stamps[0], model.acks[0].stamps[4]), (Some(8), Some(100.0), Some(130.0)));
    let t = tables(&model);
    assert_eq!(t.ack[0].spread.unwrap().max, 25.0);
    assert_eq!(t.visible[0].spread.unwrap().max, 41.0);
}

fn ready(at_ms: u64, batch_seq: u64, id: &str, kind: &str) -> Value {
    let update = json!({"command_id": id, "op": "ready", "command": {"type": kind}, "input_video_capture_ntp_ms": 0});
    message("client_in", at_ms, "computer.commands", json!({"batch_seq": batch_seq, "updates": [update]}))
}

/// Two move+click cycles, 500 ms apart, in an older recording with telemetry and video rows.
fn clicker() -> Vec<Value> {
    let mut rows = vec![origin()];
    for (n, start) in [(1u64, 1000u64), (2, 1500), (3, 2000)] {
        let (b, move_id, click_id) = (2 * n - 1, format!("cmd:{}", 2 * n - 1), format!("cmd:{}", 2 * n));
        rows.push(ready(start, b, &move_id, "computer.move"));
        rows.push(ready(start + 2, b + 1, &click_id, "computer.click"));
        for (batch, action, kind, at) in [(b, b, "move", start - 1), (b + 1, b + 1, "click", start + 1)] {
            rows.push(diagnostic(at, json!({"event": "e2e.batch_received", "batch": batch})));
            rows.push(diagnostic(at, json!({"event": "e2e.command_ready", "batch": batch, "action": action, "kind": kind})));
        }
        rows.push(message("client_out", start + 10, "computer.command.results", json!({"results": [{"command_id": move_id}]})));
        rows.push(message("client_out", start + 30, "computer.command.results", json!({"results": [{"command_id": click_id}]})));
        // Frame `ntp` 5000 + start was captured 300 ms before the click arrived; the server took 298 ms.
        let capture = start - 300;
        let mark = json!({"ntp_ms": 5000 + capture, "mono_ns": (capture * MS) + MS});
        rows.push(
            json!({"signal": "client_media_out", "type": "video.h264", "dt_ns": (capture + 20) * MS, "data": {"capture_mark": mark}}),
        );
        let record = json!({"type": "command", "data": {"command_id": click_id, "input_video_capture_ntp_ms": 5000 + capture, "capture_to_ready_ms": 298}});
        rows.push(message("client_out", start + 40, "telemetry.report", json!({"records": [record]})));
    }
    // The first click's change only showed after the second click started: not its own.
    rows.push(diagnostic(1600, json!({"event": "e2e.visible_change", "action": 2})));
    rows.push(diagnostic(1560, json!({"event": "e2e.visible_change", "action": 4})));
    rows
}

#[test]
fn the_server_side_and_the_cycle_come_from_telemetry_and_results() {
    let model = Model::read(clicker());
    let types: Vec<&str> = model.actions.iter().map(super::model::Action::label).collect();
    assert_eq!(types[..2], ["computer.move", "computer.click"], "ids by batch ordinal, though both rows are 2 ms apart");
    assert_eq!(model.actions[1].visible(), None, "a change after the next click is not this click's");
    assert_eq!(model.actions[3].visible(), Some(1561.0));
    let d = &model.decisions[0];
    assert_eq!((d.command_id.as_str(), d.capture, d.ready), ("cmd:2", 700.0, 998.0));
    let t = tables(&model);
    assert_eq!(row(&t.decision, "computer.click").spread.unwrap().median, 298.0);
    assert_eq!(row(&t.frame, "computer.click").spread.unwrap().median, 302.0, "captured 302 ms before the click arrived");
    let gap = row(&t.gap, "all commands").spread.unwrap();
    assert_eq!((gap.count, gap.median, gap.max), (4, 470.0, 472.0), "our click result at +30, the next move at +500 and click at +502");
    let cycle = row(&t.cycles, "computer.click");
    assert_eq!((cycle.spread.unwrap().count, cycle.spread.unwrap().median), (2, 500.0));
    // We hold the move 0 → 10 and the click 2 → 30 (from the move's arrival): 30 ms of 500.
    assert!((cycle.share.unwrap() - 6.0).abs() < 1e-9, "{:?}", cycle.share);
}

#[test]
fn the_page_inlines_its_data_without_closing_the_script() {
    let rows = vec![message("client_in", 1, "</script><b>", json!({}))];
    let html = super::render(&page(&Model::read(rows), "call"), "<!--TIMELINE_REPORT-->/*TIMELINE_SCRIPT*/");
    assert!(!html.contains("/*TIMELINE_DATA*/"));
    assert_eq!(html.matches("/*TIMELINE_SCRIPT*/").count(), 1, "a mark in the report is the report's text, not a mark");
    assert!(html.contains("function draw()"), "the script is inlined");
    assert_eq!(html.matches("</script>").count(), 1);
    assert!(html.contains(r"\u003c/script>\u003cb>"));
    assert_eq!(html.matches("http").count(), html.matches("http://www.w3.org/2000/svg").count(), "nothing loads from the network");
}

#[test]
fn a_missing_recording_or_an_unwritable_page_is_a_typed_failure() {
    let dir = tempfile::tempdir().unwrap();
    let out = crate::output::Out { json: true };
    let reason = |f: crate::exit::Failure| (f.code, f.error.unwrap()["reason"].as_str().unwrap().to_owned());
    let missing = super::run(&dir.path().join("none"), None, out).unwrap_err();
    assert_eq!(reason(missing), (crate::exit::FAILURE, "WIFEDIVE_RECORDING_UNREADABLE".to_owned()));

    std::fs::write(dir.path().join("index.jsonl"), "{\"signal\":\"client_in\",\"dt_ns\":1,\"type\":\"x\",\"data\":{}}\n{\"cut").unwrap();
    let unwritable = super::run(dir.path(), Some(dir.path().join("no-such-dir").join("t.html")), out).unwrap_err();
    assert_eq!(reason(unwritable), (crate::exit::FAILURE, "WIFEDIVE_TIMELINE_UNWRITABLE".to_owned()));
    super::run(dir.path(), None, out).unwrap();
    assert!(std::fs::read_to_string(dir.path().join("timeline.html")).unwrap().contains("\"type\":\"x\""), "a cut last line is skipped");
}

#[test]
fn messages_split_into_lanes_by_direction_and_category() {
    let rows = vec![
        message("client_in", 1, "computer.commands", json!({})),
        message("client_in", 2, "input.accepted", json!({})),
        message("client_in", 3, "memory.update", json!({})),
        message("client_in", 4, "session.created", json!({})),
        message("client_out", 5, "computer.command.results", json!({})),
        message("client_out", 6, "computer.input.nack", json!({})),
        message("client_out", 7, "memory.updated", json!({})),
        message("client_out", 8, "telemetry.report", json!({})),
        message("client_out", 9, "session.close", json!({})),
        message("client_log", 10, "data.channel.open", json!({})),
    ];
    let data = page(&Model::read(rows), "call");
    let lanes: Vec<(&str, &str, u64)> = data["message_lanes"]
        .as_array()
        .unwrap()
        .iter()
        .map(|l| (l["dir"].as_str().unwrap(), l["cat"].as_str().unwrap(), l["count"].as_u64().unwrap()))
        .collect();
    assert_eq!(
        lanes,
        [
            ("in", "commands", 2),
            ("in", "memory", 1),
            ("in", "control", 1),
            ("out", "commands", 2),
            ("out", "memory", 1),
            ("out", "telemetry", 1),
            ("out", "control", 2)
        ],
        "empty lanes are left out; a log row is ours"
    );
    let open = &data["messages"][9];
    assert_eq!((open["cat"].as_str(), open["log"].as_bool(), open["in"].as_bool()), (Some("control"), Some(true), Some(false)));
}

/// A recording with clicks that showed and moves that did not.
fn clicks_and_moves() -> Model {
    let mut rows = vec![origin()];
    for (n, ack) in (0u64..).zip([10u64, 20, 30, 40, 50, 60, 70, 80, 90, 1000]) {
        let start = 100 * n + 100;
        rows.push(stages(&format!("cmd:c{n}"), "click", start, start + ack, Some(start + 2 * ack)));
        rows.push(stages(&format!("cmd:m{n}"), "move", start + 50, start + 55, None));
    }
    Model::read(rows)
}

#[test]
fn the_ack_and_visible_tables_are_separate_and_visible_omits_what_never_showed() {
    let html = super::report::html(&tables(&clicks_and_moves()));
    let (ack, rest) = html.split_once(r#"<table id="visible-table">"#).unwrap();
    let ack = ack.split_once(r#"<table id="ack-table">"#).unwrap().1;
    let visible = rest.split_once("</table>").unwrap().0;
    assert!(html.contains("<h3>Ack / result latency</h3>") && html.contains(r#"<h3 id="visible-latency">Visible latency</h3>"#));
    for column in ["count", "avg (ms)", "median (ms)", "p90 (ms)", "p95 (ms)", "p99 (ms)", "max (ms)"] {
        assert!(
            ack.contains(&format!("<th>{column}</th>")) && (column == "count" || visible.contains(&format!("<th>{column}</th>"))),
            "{column}"
        );
    }
    assert!(visible.contains("from command received (received → visible)") && visible.contains("from first input (input_first → visible)"));
    assert!(
        ack.contains("<td>click</td><td>10</td><td>145.0</td><td>50.0</td><td>90.0</td><td>1000.0</td><td>1000.0</td><td>1000.0</td>"),
        "{ack}"
    );
    assert!(ack.contains("<td>move</td><td>10</td><td>5.0</td>"), "{ack}");
    assert!(
        visible.contains(
            "<td>click</td><td>10</td><td>290.0</td><td>100.0</td><td>180.0</td><td>2000.0</td><td>2000.0</td><td>2000.0</td><td colspan"
        ),
        "{visible}"
    );
    assert!(!visible.contains("<td>move</td>"), "moves never showed: {visible}");
    assert!(rest.contains("no visible measurement: move (cursor not captured)"), "moves are listed, not dropped");
    assert!(!html.contains("<td>–</td>") && !html.contains("<td></td>"), "no empty cells");
    assert!(html.contains(r#"<table id="cycle-table">"#) && html.contains("<th>our share (%)</th>"), "the server's side has its own table");
}

#[test]
fn each_distribution_marks_avg_median_p90_and_p95() {
    let t = tables(&clicks_and_moves());
    let html = super::report::html(&t);
    let charts = html.as_str();
    let figures = charts.matches("<figure>").count();
    let rows = [&t.ack, &t.wait, &t.visible, &t.frame, &t.decision, &t.gap, &t.react];
    assert_eq!(figures, rows.iter().map(|r| r.len()).sum::<usize>(), "one chart per operation and metric");
    for marker in ["avg", "median", "p90", "p95"] {
        assert_eq!(charts.matches(&format!(r#"data-marker="{marker}""#)).count(), figures, "{marker}");
    }
    let click = charts.split_once("<figure><figcaption>click ").unwrap().1.split_once("</figure>").unwrap().0;
    assert!(click.contains(">avg 145.0</text>") && click.contains(">p90 90.0</text>") && click.contains(">p95 1000.0</text>"), "{click}");
    assert!(click.contains("ms (log scale)"), "10 to 1000 ms has a long tail: {click}");
    assert!(click.matches(" ms: ").count() > 1, "the values fall in more than one bin");
}

#[test]
fn the_page_holds_the_report_and_the_script() {
    let model = clicks_and_moves();
    let html = super::render(&page(&model, "call"), &super::report::html(&tables(&model)));
    assert!(html.contains(r#"<table id="ack-table">"#) && html.contains(r#"<table id="visible-table">"#));
    assert!(html.contains("function draw()") && html.contains(r#""message_lanes":"#));
    assert!(!html.contains("<!--TIMELINE_REPORT-->") && !html.contains("/*TIMELINE_SCRIPT*/"));
}

#[test]
fn ink_is_visible_when_the_overlay_presented_it_and_types_without_evidence_are_listed() {
    let mut rows = vec![origin()];
    for n in 0u64..4 {
        let start = 100 * n + 100;
        let mut ink = stages(&format!("cmd:i{n}"), "ink", start, start + 3, None);
        ink["data"]["stamps"]["presented_ns"] = json!((start + 12 + n) * MS);
        rows.push(ink);
        let mut click = stages(&format!("cmd:c{n}"), "click", start + 40, start + 45, Some(start + 70));
        click["data"]["stamps"]["input_first_ns"] = json!((start + 50) * MS);
        rows.push(click);
        rows.push(stages(&format!("cmd:w{n}"), "wait", start + 80, start + 82, None));
    }
    let t = tables(&Model::read(rows));
    let ink = row(&t.visible, "ink (presented on overlay)");
    assert_eq!((ink.spread.unwrap().count, ink.spread.unwrap().median), (4, 13.0));
    assert!(t.visible_input.iter().find(|r| r.name == ink.name).unwrap().spread.is_none(), "ink has no input stamp");
    let click = t.visible_input.iter().find(|r| r.name == "click").unwrap();
    assert_eq!(click.spread.unwrap().median, 20.0, "frame 70 after the click's input at 50 and received at 40 is 30");
    assert_eq!(row(&t.visible, "click").spread.unwrap().median, 30.0);
    assert_eq!(t.visible.last().unwrap().name, "all commands (mixes types)");
    assert_eq!(t.unmeasured, ["wait (no frame or presented stamp)"]);
    let html = super::report::html(&t);
    assert!(html.contains("no visible measurement: wait (no frame or presented stamp)") && html.contains("no input stamp"), "{html}");
}

#[test]
fn an_old_recording_without_stage_rows_has_no_visible_table_and_no_failure() {
    let t = tables(&Model::read([origin()]));
    assert!(t.visible.is_empty() && t.unmeasured.is_empty());
    assert!(super::report::html(&t).contains("Nothing measured in this recording."));
}

#[test]
fn the_waterfall_has_one_row_per_command_with_its_segments_and_why_nothing_showed() {
    let model = clicks_and_moves();
    let data = page(&model, "call");
    let rows = data["waterfall"].as_array().unwrap();
    assert_eq!(rows.len(), model.actions.len(), "one row per command");
    let received: Vec<f64> =
        rows.iter().map(|r| model.actions[usize::try_from(r["action"].as_u64().unwrap()).unwrap()].at("received").unwrap()).collect();
    assert!(received.windows(2).all(|w| w[0] <= w[1]), "arrival order");
    let click = rows.iter().find(|r| r["label"] == "click cmd:c0").expect("labelled with type and id");
    let stages: Vec<&str> = click["segments"].as_array().unwrap().iter().map(|s| s["stage"].as_str().unwrap()).collect();
    assert_eq!(stages, ["input → result sent", "result → visible"], "{click}");
    assert!(click["note"].is_null());
    let mv = rows.iter().find(|r| r["label"] == "move cmd:m0").unwrap();
    assert_eq!(mv["segments"].as_array().unwrap().len(), 1, "ends at result sent");
    assert_eq!(mv["note"], "cursor not captured");
}

#[test]
fn the_waterfall_adds_the_server_leg_and_presented_ink_and_sits_under_the_timeline() {
    let mut rows = vec![origin()];
    let mut ink = stages("cmd:i0", "ink", 100, 103, None);
    ink["data"]["stamps"]["presented_ns"] = json!(112 * MS);
    ink["data"]["stamps"]["input_first_ns"] = json!(101 * MS);
    rows.push(ink);
    let model = Model::read(rows);
    let wf = super::stats::waterfall(&model);
    let stages: Vec<&str> = wf[0]["segments"].as_array().unwrap().iter().map(|s| s["stage"].as_str().unwrap()).collect();
    assert_eq!(stages, ["received → input", "input → result sent", "result → presented"]);
    let html = super::render(&page(&model, "call"), &super::report::html(&tables(&model)));
    let (timeline, rest) = html.split_once("<h2>Commands: received → acted → visible</h2>").expect("titled waterfall");
    assert!(timeline.contains(r#"id="chart""#) && rest.contains(r#"id="waterfall""#));
    assert!(rest.contains(r#""waterfall":"#) && rest.contains("function drawWaterfall()"));
}

#[test]
fn the_latencies_split_into_a_client_section_and_an_agent_section() {
    let model = Model::read(clicker());
    let t = tables(&model);
    let html = super::report::html(&t);
    let (client, agent) = html.split_once(r#"<section id="agent-latency">"#).expect("agent section after the client's");
    assert!(client.contains("<h2>Client (our time)</h2>") && agent.contains("<h2>Agent (server / model time)</h2>"));
    for id in ["ack-table", "wait-table", "visible-table"] {
        assert!(client.contains(&format!(r#"<table id="{id}">"#)) || id == "wait-table", "{id}");
    }
    for id in ["frame-table", "decision-table", "gap-table", "react-table", "cycle-table"] {
        assert!(agent.contains(&format!(r#"<table id="{id}">"#)), "{id}");
    }
    assert!(!client.contains(r#"id="frame-table""#));
    let react = row(&t.react, "all commands").spread.unwrap();
    assert!(react.count >= 1, "a visible change is followed by a later command");
    assert!(agent.matches(r#"data-marker="p95""#).count() >= t.frame.len());
}

#[test]
fn paced_sends_round_trips_and_predictions_get_their_table() {
    let video = |at_ms: u64, reason: &str, us: u64| {
        json!({"signal": "client_media_out", "type": "video.h264", "dt_ns": at_ms * MS,
               "data": {"bytes": 1, "capture_mark": {"seq": 1, "ntp_ms": at_ms}, "send_reason": reason, "composition_to_send_us": us}})
    };
    let rows = vec![
        origin(),
        video(10, "change", 2_000),
        video(43, "steady", 9_000),
        video(76, "change", 4_000),
        diagnostic(20, json!({"event": "e2e.ice_rtt", "rtt_us": 31_000})),
        json!({"signal": "client_media_out", "type": "video.h264", "dt_ns": 90 * MS,
               "data": {"bytes": 1, "capture_mark": {"seq": 2, "ntp_ms": 90}, "send_reason": "steady", "repeat": true,
                        "composition_to_send_us": 900_000, "capture_to_send_us": 6_000, "capture_to_encoder_us": 1_000,
                        "encode_us": 4_000, "encoded_to_send_us": 1_000}}),
        json!({"signal": "client_media_out", "type": "video.h264", "dt_ns": 100 * MS,
               "data": {"bytes": 1, "capture_mark": {"seq": 3, "ntp_ms": 100}, "send_reason": "change",
                        "composition_to_send_us": 4_000, "capture_to_send_us": 9_000, "capture_to_encoder_us": 5_000,
                        "composed_to_arrived_us": 2_000, "arrived_to_encoder_us": 3_000, "encode_us": 3_000, "encoded_to_send_us": 1_000}}),
        diagnostic(30, json!({"event": "e2e.prediction", "hit": true, "offset_us": 0, "postponed": true, "predicted_ns": 40 * MS})),
        diagnostic(60, json!({"event": "e2e.prediction", "hit": false, "offset_us": null, "postponed": false, "predicted_ns": 70 * MS})),
    ];
    let t = tables(&Model::read(rows));
    assert_eq!(row(&t.video, "composition → send (change)").spread.map(|s| (s.count, s.max)), Some((3, 4.0)));
    assert_eq!(row(&t.video, "composition → send (steady)").spread.map(|s| s.max), Some(9.0));
    assert_eq!(row(&t.video, "ICE round trip").spread.map(|s| s.max), Some(31.0));
    assert_eq!(row(&t.video, "composition → send (steady)").spread.map(|s| s.count), Some(1), "a repeat's picture age is left out");
    assert_eq!(row(&t.video, "capture → send (every frame)").spread.map(|s| (s.count, s.p99, s.max)), Some((2, 9.0, 9.0)));
    let arrival = row(&t.video, "composition → taken from capture (new pictures)").spread.map(|s| (s.count, s.max));
    assert_eq!(arrival, Some((1, 2.0)), "the repeat has none");
    assert_eq!(row(&t.video, "taken from capture → encoder (new pictures)").spread.map(|s| s.max), Some(3.0));
    assert_eq!(row(&t.video, "encode").spread.map(|s| s.max), Some(4.0));
    assert_eq!(t.predictions, (1, 2));
    let html = super::report::html(&t);
    assert!(html.contains(r#"id="video-table""#) && html.contains("1 of 2 landed"), "{html}");
}
