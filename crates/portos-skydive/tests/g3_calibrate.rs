//! Wave 3 Task 38: the inspect and scroll calibration (G3, owner-run).
//!
//! - `live_g3_inspect`: `image-inspection` live, three runs on the primary display, scored with
//!   the `real-server-highres-143` checks (`g3/golden_live.rs`, rules 6 and 7). Each run asks the
//!   model to read a fresh code too small for the context picture on the golden inspect page. It prints
//!   the still's size and H.264 level, each run's verdict and the decision for Open question 15:
//!   `keep` (all three trials passed with stills above level 3.2) or `undecided`. Lowering the cap
//!   requires independent server evidence of a rejection above level 3.2. Any failed trial fails the test.
//! - `live_g3_scroll_probe`: no model. The executor (real `SendInput`, the default config) scrolls
//!   the golden scroll page by known `dy`. It prints the browser's screen pixels per wheel unit on
//!   this display and the `WHEEL_PER_PX` each reading of `dy` needs (`g3/scroll.rs`).
//! - `live_g3_scroll_model`: the real model scrolls the page, three runs. It prints the `dy` it
//!   meant against the pixels the page moved, and the median `WHEEL_PER_PX` to set.
//!
//! **The model runs send the primary display's picture to the Skydive server and type and click
//! on the real desktop; the probe scrolls the real desktop.** So the owner runs them by hand
//! (`docs/development/TESTING.md`, "Inspect and scroll calibration"). They are `#[ignore]` and
//! return at once unless `PORTOS_SKYDIVE_LIVE=1` and `PORTOS_SKYDIVE_DESKTOP=1`.
//!
//! Everything else runs offline in every `cargo test`: the live form of the `highres-143` checks
//! on the recorded traces, the verdict and decision, the stills of the six displays the owner
//! covers, the scroll arithmetic, the golden pages, and a fake call whose inspect times out.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
mod g3;
#[path = "g3_calibrate/inspect_fixture.rs"]
mod inspect_fixture;

use std::time::{Duration, Instant};

use g3::golden_live::{Golden, IMAGE_INSPECTION};
use g3::inspect::{self, TrialResult, Verdict, attempts, still_for, verdict};
use g3::scroll::{self, Geometry, ModelScroll, Moved, Units, from_model, from_probe};
use g3::{Recorder, TAP_CAP};
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_media::Size;
use portos_skydive_session::edge::transport::tap;
use portos_skydive_session::session::{Session, unjoined_threads};
use portos_testkit::TestHome;
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, Script, Step};
use serde_json::{Value, json};

/// A poll interval inside a deadline loop.
const POLL: Duration = Duration::from_millis(2);
const MAC_STILL: Size = Size::new(1376, 890);

fn observed(id: &str, size: Size, level: u8) -> [Value; 3] {
    observed_at(id, size, level, 200)
}

fn observed_at(id: &str, size: Size, level: u8, capture: u64) -> [Value; 3] {
    [
        json!({"signal":"observation","type":"inspect_armed","data":{"command_id":id,"request":capture-1}}),
        json!({"signal":"observation","type":"inspect_candidate","data":{"request":capture-1,"rtp_time":capture,"capture":capture,"idr":true,
            "sps":{"w":size.width,"h":size.height,"level":level}}}),
        json!({"signal":"observation","type":"video_written","data":{"rtp_time":capture}}),
    ]
}

fn ack(capture: u64) -> Value {
    json!({"signal":"client_in","type":"computer.inspect.started","data":{"input_video_capture_ntp_ms":capture}})
}

fn ready(id: &str) -> Value {
    json!({"signal":"client_in","type":"computer.commands","data":{"updates":[
        {"op":"ready","command_id":id,"command":{"type":"computer.inspect"}}]}})
}

fn result(id: &str, status: &str, code: Option<&str>) -> Value {
    json!({"signal":"client_out","type":"computer.command.results","data":{"results":[
        {"command_id":id,"status":status,"code":code}]}})
}

fn success(id: &str, size: Size, level: u8, capture: u64) -> Vec<Value> {
    let mut trace = vec![ready(id)];
    trace.extend(observed_at(id, size, level, capture));
    trace.extend([ack(capture), result(id, "succeeded", None)]);
    trace
}

#[test]
fn the_recorded_inspect_run_passes_its_live_checks() {
    if g3::private_goldens::require().is_none() {
        return;
    }
    let mut trace = Vec::new();
    for l in IMAGE_INSPECTION.trace().into_iter().filter(|l| l["signal"] != "client_log") {
        if l["type"] == "computer.inspect.started" {
            trace.push(ack(200));
            continue;
        }
        let ids = g3::golden_live::inspect_ids(&l);
        trace.push(l);
        for id in ids {
            // The recording normalizes capture times; supply the Mac's recorded still as the observation.
            trace.extend(observed(id.as_str().unwrap(), MAC_STILL, 32));
        }
    }
    let scored = IMAGE_INSPECTION.score_with(&trace, Some(MAC_STILL));
    assert_eq!(scored.len(), 7);
    assert!(g3::golden_live::failed(&scored).is_empty(), "{scored:?}");
    assert_eq!(verdict(&attempts(&trace), MAC_STILL, 0), Verdict::Accepted);
}

#[test]
fn a_skipped_inspect_cannot_take_credit_for_a_later_still() {
    let mut trace = vec![ready("first"), result("first", "skipped", Some("stale_context")), ready("second")];
    trace.extend(observed("second", MAC_STILL, 32));
    trace.extend([ack(200), result("second", "succeeded", None)]);
    let measured = attempts(&trace);
    assert_eq!(measured.len(), 2);
    assert_eq!(measured[0].still, None);
    assert_eq!(measured[1].still.unwrap().size, MAC_STILL);
    assert!(measured[1].acknowledged);
    assert_eq!(verdict(&measured, MAC_STILL, 0), Verdict::Accepted);
    let derived = inspect::with_inspect_log(&trace);
    assert!(derived.iter().filter(|l| l["signal"] == "client_log").all(|l| l["data"]["id"] == "second"));
    // Scoring against the recording's checks needs the private goldens.
    if g3::private_goldens::require().is_some() {
        let failed = g3::golden_live::failed(&IMAGE_INSPECTION.score_with(&trace, Some(Size::new(1504, 846))));
        assert!(failed.iter().any(|id| id == "inspect_frame_captured_1376x890"), "the IDR has the wrong size");
    }

    trace.insert(1, observed_at("first", MAC_STILL, 32, 150)[0].clone());
    trace[2] = result("first", "skipped", Some("inspection_pending"));
    assert_eq!(verdict(&attempts(&trace), MAC_STILL, 0), Verdict::Accepted, "an arm can still receive an explicit skip");
}

#[test]
fn an_accepted_inspect_cannot_mask_an_incomplete_ready_command() {
    let mut trace = success("complete", MAC_STILL, 32, 200);
    trace.push(ready("incomplete"));
    assert_eq!(verdict(&attempts(&trace), MAC_STILL, 0), Verdict::Inconclusive);
    trace.push(result("incomplete", "succeeded", None));
    assert_eq!(verdict(&attempts(&trace), MAC_STILL, 0), Verdict::Inconclusive, "a result without a still is incomplete");
    trace.pop();
    trace.extend(observed_at("incomplete", MAC_STILL, 32, 300));
    trace.push(ack(300));
    assert_eq!(verdict(&attempts(&trace), MAC_STILL, 0), Verdict::Inconclusive, "a still without a result is incomplete");
}

#[test]
fn an_expected_size_cannot_mask_another_acknowledged_still_of_the_wrong_size() {
    let mut trace = success("expected", MAC_STILL, 32, 200);
    trace.extend(success("other", Size::new(1504, 846), 32, 300));
    let measured = attempts(&trace);
    assert!(measured.iter().all(|a| a.acknowledged));
    assert_eq!(verdict(&measured, MAC_STILL, 0), Verdict::Inconclusive);
    // Scoring against the recording's checks needs the private goldens.
    if g3::private_goldens::require().is_some() {
        let failed = g3::golden_live::failed(&IMAGE_INSPECTION.score_with(&trace, Some(MAC_STILL)));
        assert!(failed.iter().any(|id| id == "inspect_frame_captured_1376x890"));
    }
}

#[test]
fn dropped_traces_transport_refusals_and_unmatched_acks_are_inconclusive() {
    let expected = Size::new(1920, 1080);
    let mut trace = success("inspect", expected, 40, 200);
    assert_eq!(verdict(&attempts(&trace), expected, 0), Verdict::Accepted);
    assert_eq!(verdict(&attempts(&trace), expected, 1), Verdict::Inconclusive);
    let mut transport_dropped = trace.clone();
    transport_dropped.remove(3);
    assert_eq!(verdict(&attempts(&transport_dropped), expected, 0), Verdict::Inconclusive);
    assert!(attempts(&transport_dropped)[0].still.is_none());
    trace[4] = ack(150);
    assert_eq!(verdict(&attempts(&trace), expected, 0), Verdict::Inconclusive);
    trace[4] = ack(200);
    trace[5] = result("inspect", "failed", Some("inspection_timeout"));
    assert_eq!(verdict(&attempts(&trace), expected, 0), Verdict::Inconclusive);
    assert_eq!(verdict(&attempts(&trace[..1]), expected, 0), Verdict::NotSent);
    assert_eq!(verdict(&attempts(&[]), expected, 0), Verdict::NoInspect);
}

#[test]
fn the_decision_needs_three_passing_trials_above_level_32() {
    let expected = Size::new(1920, 1080);
    let measured = attempts(&success("inspect", expected, 40, 200));
    let good = || TrialResult {
        level: measured[0].still.map(|s| s.level),
        code_read: true,
        verdict: verdict(&measured, expected, 0),
        failed: vec![],
        stuck_keys: 0,
        left_held: false,
        dropped: 0,
    };
    let mut runs = [good(), good(), good()];
    assert!(inspect::decision_line(&runs).starts_with("keep"));
    assert!(inspect::decision_line(&runs[..2]).starts_with("undecided"));
    for failed_trial in [
        TrialResult { code_read: false, ..good() },
        TrialResult { failed: vec!["no_errors".into()], ..good() },
        TrialResult { left_held: true, ..good() },
        TrialResult { stuck_keys: 1, ..good() },
        TrialResult { dropped: 1, ..good() },
        TrialResult { verdict: Verdict::Inconclusive, ..good() },
        TrialResult { level: Some(32), ..good() },
    ] {
        runs[2] = failed_trial;
        assert!(inspect::decision_line(&runs).starts_with("undecided"));
    }
}

#[test]
fn the_six_displays_the_owner_covers() {
    let cases = [
        ((1920, 1080, 96), (1504, 846, 32)),
        ((1920, 1080, 144), (1024, 576, 31)),
        ((1920, 1080, 192), (1024, 576, 31)),
        ((3840, 2160, 96), (1920, 1080, 40)),
        ((3840, 2160, 144), (1920, 1080, 40)),
        ((3840, 2160, 192), (1504, 846, 32)),
    ];
    for ((w, h, dpi), (sw, sh, level)) in cases {
        let s = still_for(w, h, dpi);
        assert_eq!((s.size, s.level), (Size::new(sw, sh), level), "{w}x{h} at {dpi} dpi");
    }
    assert_eq!(still_for(3456, 2234, 192).level, inspect::RECORDED_LEVEL, "the Mac's still");
    const { assert!(inspect::RECORDED_LEVEL > inspect::OFFER_LEVEL, "the recorded still was already above the offer") };
}

// --- Offline: the scroll arithmetic ----------------------------------------------------------

fn wheel(delta: i32, vertical: bool, dispatched_at: u64, at: u64) -> Value {
    json!({"signal":"observation","type":"wheel","data":{"delta":delta,"vertical":vertical,"dispatched_at":dispatched_at,"at":at}})
}

fn browser_wheel(seq: u64, at: u64) -> Value {
    json!({"app":"scroll","event":"wheel","wheel_seq":seq,"at":at})
}

fn settled(seq: u64, at: u64, y: f64, section: Option<u8>) -> Value {
    json!({"app":"scroll","event":"settled","wheel_seq":seq,"at":at,"y":y,"section":section})
}

#[test]
fn the_probe_gives_pixels_per_wheel_unit_and_the_factor() {
    let trace = [wheel(-120, true, 1, 1), wheel(-119, true, 2, 2), wheel(2, true, 3, 3), wheel(120, false, 4, 4)];
    assert_eq!(scroll::wheel_units(&trace), -237);
    // Chromium at 150 %: a notch is 100 CSS px, 150 screen px.
    let moves: Vec<Moved> =
        [-120, -120, -360].iter().map(|&u: &i32| Moved { units: i64::from(u), css: f64::from(u.abs()) * 100.0 / 120.0 }).collect();
    let per_unit = scroll::px_per_unit(&moves, 1.5).unwrap();
    assert!((per_unit - 1.25).abs() < 1e-9, "{per_unit}");
    assert_eq!(scroll::px_per_unit(&[], 1.0), None);
    assert_eq!(scroll::px_per_unit(&[Moved { units: -120, css: 0.0 }], 1.0), None, "the page did not move");
    // 4K at 150 %: the context picture is 1056 wide.
    let g = Geometry { picture_per_screen: 1056.0 / 3840.0, screen_per_point: 1.5 };
    let r = from_probe(per_unit, g);
    assert!((r.picture - 3840.0 / 1056.0 / 1.25).abs() < 1e-9 && (r.points - 1.2).abs() < 1e-9, "{r:?}");
}

#[test]
fn the_model_uses_an_independent_target_to_disambiguate_units() {
    let g = Geometry { picture_per_screen: 0.5, screen_per_point: 1.0 };
    let m = ModelScroll {
        scrolls: 2,
        first_down: Some(480.0),
        units_down: 800,
        target_screen: 960.0,
        moved_screen: Some(960.0),
        reached: true,
    };
    let (units, factor) = from_model(m, g, 1.2).unwrap();
    assert_eq!(units, Units::Picture);
    assert!((factor - 800.0 / 480.0).abs() < 1e-9);
    let (units, factor) = from_model(ModelScroll { first_down: Some(960.0), ..m }, g, 1.2).unwrap();
    assert_eq!(units, Units::Points);
    assert!((factor - 800.0 / 960.0).abs() < 1e-9);
    assert!(from_model(ModelScroll { reached: false, ..m }, g, 1.2).is_none());
    assert!(from_model(ModelScroll { first_down: Some(730.0), ..m }, g, 1.2).is_none());
    assert!(from_model(ModelScroll { units_down: 480, ..m }, g, 1.2).is_none(), "actual units disagree with the probe");
    assert_eq!(scroll::median(&[3.0, 1.0, 2.0]), Some(2.0));
    assert_eq!(scroll::median(&[4.0, 1.0, f64::NAN, 2.0]), Some(2.0));
    assert_eq!(scroll::median(&[]), None);
}

#[test]
fn what_the_model_meant_comes_from_its_succeeded_scrolls() {
    // The recorded model-tools run: one `scroll dy -120`, succeeded.
    if g3::private_goldens::require().is_none() {
        return;
    }
    let tools = Golden { scenario: "model-tools", recording: "model-ink-desktop-156" };
    assert_eq!(scroll::meant(&tools.trace()), (1, 120.0));
    assert_eq!(scroll::first_down(&tools.trace()), Some(120.0));
    let batch = json!({"signal": "client_in", "type": "computer.commands", "data": {"updates": [
        {"op": "ready", "command_id": "cmd:1", "command": {"type": "computer.scroll", "dy": -120, "dx": 0}},
        {"op": "ready", "command_id": "cmd:2", "command": {"type": "computer.scroll", "dy": 60, "dx": 0}},
        {"op": "ready", "command_id": "cmd:3", "command": {"type": "computer.scroll", "dy": -500, "dx": 0}}]}});
    let results = json!({"signal": "client_out", "type": "computer.command.results", "data": {"results": [
        {"command_id": "cmd:1", "status": "succeeded"}, {"command_id": "cmd:2", "status": "succeeded"},
        {"command_id": "cmd:3", "status": "interrupted"}]}});
    assert_eq!(scroll::meant(&[batch, results]), (2, 60.0), "the interrupted one is left out");
}

#[test]
fn the_page_log_gives_positions_ratio_and_keys() {
    let log = [
        json!({"app": "scroll", "event": "ready", "y": 0, "dpr": 1.5, "target_y": 2724}),
        settled(5, 2, 100.0, None),
        json!({"app": "scroll", "event": "key", "key": "PageDown"}),
        settled(6, 5, 2724.5, Some(4)),
        browser_wheel(6, 4), // Its POST arrived after the settled report.
    ];
    assert_eq!(scroll::positions(&log), [0.0, 100.0, 2724.5]);
    assert_eq!((scroll::dpr(&log), scroll::keys(&log)), (Some(1.5), 1));
    assert_eq!(scroll::dpr(&[]), None);
    assert_eq!(scroll::target(&log), Some(2724.0));
    let trace = [wheel(-120, true, 3, 3)];
    assert_eq!(scroll::wheel_sequence(&log), 6);
    assert!(scroll::fresh_settled(&trace, &log, 5).unwrap().reached);
    let mut away = log.to_vec();
    away.insert(1, settled(6, 6, 3000.0, None));
    assert!(!scroll::fresh_settled(&trace, &away, 5).unwrap().reached);
    assert_eq!(scroll::position(&away), Some(3000.0));
}

#[test]
fn a_late_wheel_invalidates_the_section_four_report_until_the_page_settles_again() {
    let mut trace = vec![
        json!({"signal":"client_in","type":"computer.commands","data":{"updates":[
            {"op":"ready","command_id":"scroll","command":{"type":"computer.scroll","dy":-480}}]}}),
        wheel(-800, true, 90, 100),
        result("scroll", "succeeded", None),
    ];
    let mut log = vec![browser_wheel(1, 120), settled(1, 400, 960.0, Some(4))];
    let score = |trace: &[Value], log: &[Value]| {
        let m = scroll::measure_model(trace, log, 0, 0.0, 960.0, 1.0);
        from_model(m, Geometry { picture_per_screen: 0.5, screen_per_point: 1.0 }, 1.2)
    };
    assert!(score(&trace, &log).is_some());
    trace.push(wheel(-120, true, 490, 500));
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none());
    assert!(score(&trace, &log).is_none(), "ending after the late wheel cannot pass using the old report");
    // An earlier timer fires after sink acceptance but before the second wheel reaches the page.
    log.push(settled(1, 510, 960.0, Some(4)));
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none());
    assert!(score(&trace, &log).is_none());
    log.push(browser_wheel(2, 520));
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none(), "browser delivery alone is insufficient");
    log.push(settled(2, 520, 960.0, Some(4)));
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none(), "the sample must be after the browser event");
    log.push(settled(2, 780, 960.0, Some(4)));
    assert!(score(&trace, &log).is_some(), "the fresh Section 4 sample can pass");
    log.push(settled(2, 800, 1104.0, None));
    assert!(!scroll::fresh_settled(&trace, &log, 0).unwrap().reached);
    assert!(score(&trace, &log).is_none());
    trace.push(wheel(120, false, 890, 900));
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none());
    assert_eq!(scroll::wheel_units(&trace), -920);
}

#[test]
fn a_trusted_wheel_before_dispatch_cannot_count_as_the_final_input() {
    let trace = [wheel(-800, true, 90, 100), wheel(-120, true, 490, 500)];
    let mut log = [browser_wheel(1, 120), browser_wheel(2, 260), settled(2, 510, 960.0, Some(4))];
    assert!(scroll::fresh_settled(&trace, &log, 0).is_none(), "the expected sequence was already present before dispatch");

    log[1] = browser_wheel(2, 490);
    assert!(scroll::fresh_settled(&trace, &log, 0).unwrap().reached, "delivery at dispatch time can precede sink return");
}

#[test]
fn the_golden_pages_log_what_the_runs_read() {
    let (inspect_page, scroll_page) = (inspect::page(1, [0; 6]), std::str::from_utf8(scroll::PAGE).unwrap());
    assert!(inspect_page.contains(&format!("<title>{} 1</title>", inspect::TITLE)));
    for part in [
        "event:'ready',code:code,empty:",
        "event:'answer',text:",
        "box.value=box.defaultValue",
        "challenge,...ev",
        "font-size:7px",
        "fetch('/log'",
    ] {
        assert!(inspect_page.contains(part), "inspect page: {part}");
    }
    assert!(scroll_page.contains(&format!("<title>{}</title>", scroll::TITLE)));
    for part in [
        "target_y:targetY()",
        "document.scrollingElement.scrollTop",
        "section:nearTop?4:null",
        "event:'wheel',wheel_seq:++wheelSeq",
        "event:'settled',wheel_seq:wheelSeq",
        "height:25vh",
        "event:'key'",
        "fetch('/log'",
    ] {
        assert!(scroll_page.contains(part), "scroll page: {part}");
    }
    assert!(!inspect_page.contains("http") && !scroll_page.contains("http"), "the pages load nothing from the network");
}

// --- Offline: a fake call whose inspect the server never answers -----------------------------

/// `session.created`; on the typed text, one `computer.inspect` stamped with the newest frame;
/// then the client's result. The fake never sends `computer.inspect.started`.
fn unanswered_inspect() -> Script {
    let batch = json!({"type": "computer.commands", "event_id": "event_inspect", "batch_seq": 1, "updates": [
        {"op": "ready", "command_id": "cmd_inspect", "command": {"type": "computer.inspect"}}]});
    let await_client = |t: &str| Step::AwaitClient { type_: t.into(), timeout: call::LIMIT };
    Script {
        steps: vec![
            Step::SessionCreated,
            await_client("input.text.append"),
            Step::SendFresh(batch),
            await_client("computer.command.results"),
        ],
        accept_text: false,
    }
}

#[test]
fn a_written_idr_without_a_server_ack_is_inconclusive() {
    let _tap = g3::tap_lock();
    let fake = FakeSkydive::start(unanswered_inspect());
    let (mut deps, _log) = call::deps(&fake.endpoint());
    deps.transport.video_written = Some(tap::video_written);
    let rx = tap::install_calibration(TAP_CAP);
    let mut rec = Recorder::starting(Instant::now());
    let session = Session::start(deps).unwrap();
    let deadline = Instant::now() + call::LIMIT;
    let drain = |rec: &mut Recorder| {
        while let Ok(t) = rx.try_recv() {
            rec.push(t);
        }
        assert!(Instant::now() < deadline, "timed out");
        if let Ok(t) = rx.recv_timeout(POLL) {
            rec.push(t);
        }
    };
    while session.status().phase != Phase::Open {
        assert!(!session.status().ended, "the session ended before it opened");
        drain(&mut rec);
    }
    session.say(inspect::PROMPT.into(), TextSource::Typed).unwrap();
    while g3::result_statuses(&rec.lines).is_empty() {
        drain(&mut rec);
    }
    let _report = session.stop();
    while let Ok(t) = rx.try_recv() {
        rec.push(t);
    }
    tap::remove();
    assert!(fake.script_error().is_none(), "{:?}", fake.script_error());
    assert_eq!(g3::result_statuses(&rec.lines), ["failed"]);
    let measured = attempts(&rec.lines);
    assert_eq!(measured.len(), 1);
    let still = measured[0].still.expect("the RTC writer accepted an IDR with an SPS");
    assert_eq!((still.size, still.level), (Size::new(1024, 660), 31), "read the synthetic stream's SPS");
    assert!(!measured[0].acknowledged);
    assert_eq!(verdict(&measured, still.size, tap::dropped()), Verdict::Inconclusive);
    assert_eq!(unjoined_threads(), 0);
}

#[test]
fn emitted_calibration_output_and_trace_exclude_fake_secrets() {
    let home = TestHome::new();
    let mut stdout = Vec::new();
    let mut trace = vec![json!({"signal":"client_in","type":"session.closed","data":{"reason":FAKE_SECRETS.join(" ")}})];
    let mut candidate = observed("cmd", MAC_STILL, 32)[1].clone();
    candidate["data"]["sps"]["w"] = json!(FAKE_SECRETS[1]);
    candidate["data"]["reason"] = json!(FAKE_SECRETS[0]);
    trace.push(candidate);
    let close = Some(CloseReason::Server(Some(IdStr::new(FAKE_SECRETS[2]).unwrap())));
    g3::calibration_output::emit(home.path(), &mut stdout, "width 1376", close, &trace, &[], &FAKE_SECRETS).unwrap();
    let stdout = String::from_utf8(stdout).unwrap();
    let written = std::fs::read_to_string(home.path().join(g3::calibration_output::TRACE_FILE)).unwrap();
    assert!(stdout.contains("width 1376") && stdout.contains("server_closed"));
    assert!(written.contains("inspect_candidate") && written.contains("server_closed") && written.contains("\"w\":null"));
    for text in [&stdout, &written] {
        assert!(FAKE_SECRETS.iter().all(|s| !text.contains(s)), "secret leaked");
    }
}

// --- Live (ignored, gated): the owner runs these by hand --------------------------------------

#[cfg(windows)]
fn live_enabled() -> bool {
    let on = |k: &str| std::env::var(k).as_deref() == Ok("1");
    if on("PORTOS_SKYDIVE_LIVE") && on("PORTOS_SKYDIVE_DESKTOP") {
        return true;
    }
    eprintln!("skipped: set PORTOS_SKYDIVE_LIVE=1 and PORTOS_SKYDIVE_DESKTOP=1 to drive the real desktop");
    false
}

#[cfg(windows)]
#[test]
#[ignore = "the real model on the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_g3_inspect() {
    use g3::calibrate::{inspect_run, open_inspect_page, primary};
    if !live_enabled() {
        return;
    }
    let display = primary();
    let runs: Vec<_> = (1..=3).map(|n| inspect_run(&open_inspect_page(n), display, &format!("run{n}"))).collect();
    println!("[inspect] decision (Open question 15): {}", inspect::decision_line(&runs));
    println!("[inspect] close the {} tabs when done", inspect::TITLE);
    let bad: Vec<String> = runs
        .iter()
        .enumerate()
        .filter(|(_, r)| !r.passes())
        .map(|(n, r)| {
            format!(
                "run{}: verdict {:?}, code read {}, failed {:?}, keys left {}, held file {}, dropped {}",
                n + 1,
                r.verdict,
                r.code_read,
                r.failed,
                r.stuck_keys,
                r.left_held,
                r.dropped
            )
        })
        .collect();
    assert!(bad.is_empty(), "{bad:?}");
}

#[cfg(windows)]
#[test]
#[ignore = "scrolls the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_g3_scroll_probe() {
    use g3::calibrate::{geometry, open_page, primary, scroll_probe};
    if !live_enabled() {
        return;
    }
    let display = primary();
    let page = open_page(scroll::PAGE, scroll::TITLE);
    let (moves, per_unit) = scroll_probe(&page, display);
    let g = geometry(display);
    println!(
        "[probe] display {}x{} at {} dpi, picture px per screen px {:.4}",
        display.width, display.height, display.dpi, g.picture_per_screen
    );
    for (n, m) in moves.iter().enumerate() {
        println!("[probe] scroll{n}: {} wheel units, moved {:.1} CSS px", m.units, m.css);
    }
    let per_unit = per_unit.expect("the page moved");
    let r = from_probe(per_unit, g);
    println!("[probe] {per_unit:.4} screen px per wheel unit (current WHEEL_PER_PX {})", portos_skydive_input::executor::WHEEL_PER_PX);
    println!("[probe] WHEEL_PER_PX for dy as picture px {:.4}, as points {:.4}", r.picture, r.points);
    println!("[probe] close the {} tab when done", scroll::TITLE);
}

#[cfg(windows)]
#[test]
#[ignore = "the real model on the real desktop: PORTOS_SKYDIVE_LIVE=1 PORTOS_SKYDIVE_DESKTOP=1"]
fn live_g3_scroll_model() {
    use g3::calibrate::{geometry, open_page, primary, scroll_model_run, scroll_probe};
    if !live_enabled() {
        return;
    }
    let display = primary();
    let page = open_page(scroll::PAGE, scroll::TITLE);
    let (_, probe_gain) = scroll_probe(&page, display);
    let probe_gain = probe_gain.expect("the probe measured page movement");
    let g = geometry(display);
    let mut picks = Vec::new();
    for n in 1..=3 {
        let (m, keys) = scroll_model_run(&page, display, &format!("run{n}"));
        if let Some((units, factor)) = from_model(m, g, probe_gain).filter(|_| keys == 0) {
            println!("[scroll] run{n}: units {units:?}, WHEEL_PER_PX {factor:.4}");
            picks.push((units, factor));
        } else {
            println!("[scroll] run{n}: inconclusive");
        }
    }
    println!("[scroll] close the {} tab when done", scroll::TITLE);
    assert_eq!(picks.len(), 3, "each run must reach Section 4 with the wheel alone and distinguish the units");
    let units = picks[0].0;
    assert!(picks.iter().all(|&(u, _)| u == units), "runs disagreed on the units");
    let factors: Vec<_> = picks.iter().map(|&(_, factor)| factor).collect();
    println!("[scroll] {units:?}, median WHEEL_PER_PX {:.4}", scroll::median(&factors).unwrap());
}
