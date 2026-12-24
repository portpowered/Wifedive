//! G2, using the same queue, mapper, presenter and teardown as the desktop call. The ink comes from
//! private recordings: those tests skip with one line when the private goldens are absent.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::cast_precision_loss)]
#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
#[path = "../../portos-skydive-core/tests/support/private_goldens.rs"]
mod private_goldens;

use std::sync::{Arc, Mutex};
use std::time::Instant;

use portos_skydive::worker;
use portos_skydive_input::coords::{DisplayRect, Mapper, Picture};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::Rect;
use portos_skydive_overlay::{Point, Pt, Rgba};
use portos_skydive_session::edge::overlay::FakeOverlay;
use portos_skydive_session::edge::overlay::{OverlayThread, Recorded};
use portos_skydive_session::edge::shutdown_trace::{Dispatch, Trace};
use portos_skydive_session::session::{Session, unjoined_threads};
use portos_testkit::skydive::{FakeSkydive, Script, Step};
use serde_json::{Value, json};

static SERIAL: Mutex<()> = Mutex::new(());
const MODEL: &str = "model-tools/recordings/model-ink-desktop-156/client-trace.jsonl";
const INK: &str = "ink/recordings/live-voice-107/client-trace.jsonl";
const REPLAY: &str = "ink/recordings/real-server-audio-replay-141/client-trace.jsonl";
const FULL: &str = "full-tool-calls/recordings/local-full-run1/client-trace.jsonl";

fn commands(trace: &str, kinds: &[&str]) -> Vec<Value> {
    let mut commands = Vec::new();
    for line in trace.lines() {
        let v: Value = serde_json::from_str(line).unwrap();
        if v["signal"] == "client_in" && v["type"] == "computer.commands" {
            for u in v["data"]["updates"].as_array().unwrap() {
                let name = u["command"]["type"].as_str().unwrap_or_default();
                if u["op"] == "ready" && kinds.contains(&name) {
                    commands.push(u["command"].clone());
                }
            }
        }
    }
    commands
}

fn script(commands: &[Value]) -> FakeSkydive {
    FakeSkydive::start(Script { steps: steps(commands), accept_text: false })
}

fn steps(commands: &[Value]) -> Vec<Step> {
    let mut steps = vec![Step::SessionCreated];
    for (index, cmd) in commands.iter().enumerate() {
        let batch = json!({"type":"computer.commands", "batch_seq":index+1, "updates":[{
            "op":"ready", "command_id":format!("ink-{index}"), "command":cmd
        }]});
        steps.push(Step::SendFresh(batch));
        if cmd["type"] != "computer.confirm" {
            steps.push(Step::AwaitClient { type_: "computer.command.results".into(), timeout: call::LIMIT });
        }
    }
    steps
}

fn wait(fake: &FakeSkydive, ready: impl Fn() -> bool) {
    let deadline = Instant::now() + call::LIMIT;
    while !ready() {
        assert!(fake.script_error().is_none() && Instant::now() < deadline, "overlay replay deadline");
        std::thread::yield_now();
    }
}

#[test]
fn golden_ink_reaches_the_overlay_in_order_then_clear_empties_the_scene() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let (Some(ink_trace), Some(replay), Some(full)) =
        (private_goldens::read(INK), private_goldens::read(REPLAY), private_goldens::read(FULL))
    else {
        return;
    };
    let mut ink = commands(&ink_trace, &["computer.ink"]);
    ink.extend(commands(&replay, &["computer.ink"]));
    assert_eq!(ink.len(), 7);
    ink.push(commands(&full, &["computer.annotations.clear"]).remove(0));
    let fake = script(&ink);
    let (mut deps, log) = call::deps(&fake.endpoint());
    // Match call::fake_input. The 1024×660 picture maps onto a 2048×1320 display.
    let rect = Rect { left: -2048, top: 160, width: 2048, height: 1320 };
    let mapper = Mapper::new(DisplayRect::new(rect.left, rect.top, rect.width, rect.height, 96)).unwrap();
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper);
    let overlay = FakeOverlay::default();
    deps.overlay = Some(Box::new(OverlayThread::start_fake(rect, maps, overlay.clone()).unwrap()));
    let session = Session::start(deps).unwrap();
    wait(&fake, || fake.script_finished());
    assert!(overlay.pixels().is_none());
    let messages = overlay.messages();
    let report = session.stop();
    assert_eq!(report.loop_report.unwrap().stats.route.overlay_dropped, 0);
    assert_eq!(unjoined_threads(), 0);
    assert_eq!(log.input_events().len(), 0);
    let results: Vec<_> = fake.received().into_iter().filter(|v| v["type"] == "computer.command.results").collect();
    assert_eq!(results.len(), ink.len());
    assert!(results.iter().all(|r| r["results"][0]["status"] == "succeeded"));
    let draws: Vec<_> = messages.iter().filter(|m| matches!(m, Recorded::Draw { .. })).collect();
    assert_eq!(draws.len(), 7);
    for (draw, cmd) in draws.iter().zip(&ink) {
        let Recorded::Draw { tool, gesture, points, text, .. } = draw else { unreachable!() };
        assert!(cmd["tool"] == *tool && cmd["gesture"].as_str() == gesture.as_deref() && cmd["text"].as_str() == text.as_deref());
        let want: Vec<_> = cmd["points"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| {
                let (x, y) = s.as_str().unwrap().split_once(',').unwrap();
                let p = mapper.to_screen(Picture::Context, x.parse().unwrap(), y.parse().unwrap()).unwrap();
                Pt::Abs(Point::new((p.x - rect.left) as f32, (p.y - rect.top) as f32))
            })
            .collect();
        assert_eq!(*points, want);
    }
    assert!(matches!(messages.last(), Some(Recorded::Clear { empty: true })));
}

#[test]
fn ending_mid_stroke_dispatches_clear_before_close_and_removes_the_review() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fake = script(&[
        json!({"type":"computer.ink","tool":"pen","points":["10,10","+10,0","99999,20","-2,4","+99999,0"],"speed":1}),
        json!({"type":"computer.angle","degrees":45}),
        json!({"type":"computer.confirm","at":[35,45],"action":"Send the email","ms":10000}),
    ]);
    let (mut deps, _) = call::deps(&fake.endpoint());
    let overlay = FakeOverlay::default();
    deps.overlay = Some(Box::new(overlay.clone()));
    let session = Session::start(deps).unwrap();
    wait(&fake, || overlay.messages().contains(&Recorded::Review(true)));
    assert!(overlay.pixels().is_some_and(|p| p.data().iter().any(|&b| b != 0)));
    let trace = Trace::start();
    let report = session.stop();
    let order = trace.finish();
    let clear = order.iter().position(|e| *e == Dispatch::Clear).unwrap();
    let close = order.iter().position(|e| *e == Dispatch::SessionClose).unwrap();
    assert!(clear < close);
    let counts = report.loop_report.unwrap().stats.route;
    assert_eq!((counts.overlay_dropped, counts.overlay_points_dropped), (0, 2));
    let messages = overlay.messages();
    assert!(messages.iter().any(|m| matches!(m, Recorded::Draw { points, speed: Some(s), .. }
        if matches!(points.as_slice(), [Pt::Abs(_), Pt::Rel(a), Pt::Rel(b)] if a.x > 0.0 && b.x < 0.0) && *s > 0.0)));
    assert!(messages.iter().any(|m| matches!(m, Recorded::Angle(_, 45.0))));
    assert!(messages.contains(&Recorded::Review(false)));
    assert!(overlay.pixels().is_none());
    assert!(matches!(messages.last(), Some(Recorded::Clear { empty: true })));
    assert!(overlay.closed() && overlay.shown().last() == Some(&false), "{:?}", overlay.shown());
    assert_eq!(unjoined_threads(), 0);
}

/// The droid's End call and Stop reach the worker as `end-call`, the path a real Stop takes: by
/// the time it answers, the ink is hidden and its window closed, not when the worker exits.
#[test]
fn end_call_hides_the_ink_and_closes_its_window_before_it_answers() {
    struct Interactive;
    impl worker::Desktop for Interactive {
        fn interactive(&self) -> bool {
            true
        }
    }
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let fake = script(&[
        json!({"type":"computer.ink","tool":"bg","gesture":"down","color":"yellow","points":["10,10"]}),
        json!({"type":"computer.ink","tool":"bg","gesture":"move","points":["40,30","80,60"]}),
        json!({"type":"computer.ink","tool":"pen","points":["10,40","60,70","90,50"]}),
    ]);
    let overlay = FakeOverlay::default();
    let (endpoint, surface) = (fake.endpoint(), overlay.clone());
    let make: worker::MakeDeps = Box::new(move || {
        let (mut deps, _) = call::deps(&endpoint);
        deps.overlay = Some(Box::new(surface.clone()));
        Ok(deps)
    });
    let call = worker::Session::new(make, Box::new(Interactive));
    call.start().unwrap();
    wait(&fake, || fake.script_finished());
    assert!(overlay.pixels().is_some_and(|p| p.data().iter().any(|&b| b != 0)), "the drawing is on screen");
    assert_eq!(overlay.shown().last(), Some(&true));
    assert!(call.end().is_some(), "a call was running");
    assert!(overlay.closed(), "the ink window outlived end-call");
    assert_eq!(overlay.shown().last(), Some(&false), "the ink window was not hidden");
    assert!(overlay.pixels().is_none());
    assert!(matches!(overlay.messages().last(), Some(Recorded::Clear { empty: true })));
    assert_eq!(unjoined_threads(), 0);
}

#[test]
fn lock_hangup_server_close_error_and_connection_loss_remove_both_layers() {
    use portos_skydive_core::input::bus::CloseReason;
    use portos_skydive_core::wire::types::TextSource;
    use portos_skydive_session::edge::desktop::{DesktopNotice, ScriptedDesktop};
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    // However the call ends, the ink and the review go with it.
    for end in ["lock", "hangup", "server", "error", "lost"] {
        let mut steps = steps(&[
            json!({"type":"computer.ink","tool":"pen","points":["10,10","20,30"]}),
            json!({"type":"computer.confirm","at":[35,45],"action":"Send the email","ms":10000}),
        ]);
        steps.push(Step::AwaitClient { type_: "input.text.append".into(), timeout: call::LIMIT });
        if end == "hangup" {
            steps.push(Step::SendFresh(json!({"type":"computer.commands","batch_seq":3,"updates":[
                {"op":"ready","command_id":"end","command":{"type":"computer.hangup"}}
            ]})));
        } else if end == "server" {
            steps.push(Step::Close);
        } else if end == "error" {
            // A batch out of sequence: the client ends the call with protocol_error.
            steps.push(Step::SendFresh(json!({"type":"computer.commands","batch_seq":9,"updates":[
                {"op":"ready","command_id":"late","command":{"type":"computer.hangup"}}
            ]})));
        }
        let fake = FakeSkydive::start(Script { steps, accept_text: false });
        let (mut deps, _) = call::deps(&fake.endpoint());
        let (desktop, feed) = ScriptedDesktop::new();
        let overlay = FakeOverlay::default();
        deps.overlay = Some(Box::new(overlay.clone()));
        deps.desktop = Box::new(desktop);
        let session = Session::start(deps).unwrap();
        wait(&fake, || overlay.messages().contains(&Recorded::Review(true)));
        assert!(overlay.pixels().is_some_and(|p| p.data().iter().any(|&b| b != 0)));
        match end {
            "lock" => feed.send(DesktopNotice::Lock),
            "lost" => drop(fake),
            _ => session.say("finish".into(), TextSource::Typed).unwrap(),
        }
        let deadline = Instant::now() + call::LIMIT;
        while !session.is_finished() {
            assert!(Instant::now() < deadline, "{end} did not end the call");
            std::thread::yield_now();
        }
        let report = session.join();
        assert!(
            matches!(
                (end, report.close_reason),
                ("lock", Some(CloseReason::UserStop))
                    | ("lost", Some(CloseReason::ConnectionLost))
                    | ("hangup", Some(CloseReason::Hangup))
                    | ("server", Some(CloseReason::Server(_)))
                    | ("error", Some(CloseReason::ProtocolError))
            ),
            "{end}"
        );
        let messages = overlay.messages();
        assert!(messages.iter().any(|m| matches!(m, Recorded::Draw { .. })));
        assert!(messages.contains(&Recorded::Review(false)));
        assert!(overlay.pixels().is_none());
        assert!(matches!(messages.last(), Some(Recorded::Clear { empty: true })));
        assert!(overlay.closed() && overlay.shown().last() == Some(&false), "{end}: {:?}", overlay.shown());
        assert_eq!(unjoined_threads(), 0);
    }
}

/// Advance one command at a time so the fake only has to retain a single frame.
/// Sends one command and waits for its result, then for the overlay to present it: a drawing is
/// answered when it is handed over, before it is drawn.
fn send(fake: &FakeSkydive, surface: &FakeOverlay, seq: &mut usize, cmd: &Value) {
    // Opening the window records clears of its own, which are not this command being drawn.
    let clear = cmd["type"] == "computer.annotations.clear";
    let drawn = || surface.messages().iter().filter(|m| clear == matches!(m, Recorded::Clear { .. })).count();
    let before = drawn();
    *seq += 1;
    let id = format!("draw-{seq}");
    let stamp = fake.seen().newest_stime.unwrap();
    fake.push(json!({"type":"computer.commands","batch_seq":*seq,"updates":[{
        "op":"ready","command_id":id,"input_video_capture_ntp_ms":stamp,"command":cmd
    }]}));
    wait(fake, || {
        let received = fake.received();
        let result = received.iter().rev().find(|v| v["type"] == "computer.command.results" && v["results"][0]["command_id"] == id);
        if let Some(result) = result {
            assert!(result["results"][0]["status"] == "succeeded", "failed at step {seq}");
        }
        result.is_some()
    });
    wait(fake, || drawn() > before);
}

#[test]
fn recording_156_changes_presented_pixels_for_every_tool() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let Some(model) = private_goldens::read(MODEL) else { return };
    let cmds = commands(&model, &["computer.ink", "computer.angle", "computer.annotations.clear"]);
    assert_eq!(cmds.len(), 56);
    let fake = script(&[]);
    let (mut deps, log) = call::deps(&fake.endpoint());
    let surface = FakeOverlay::default();
    deps.overlay = Some(Box::new(surface.clone()));
    let session = Session::start(deps).unwrap();
    wait(&fake, || {
        let seen = fake.seen();
        seen.script_finished && seen.newest_stime > seen.created_stime
    });
    let mut seq = 0;
    for (n, cmd) in cmds.iter().enumerate() {
        if n == 13 {
            // This dot is inside the recorded selection and under the eraser after the paste.
            send(&fake, &surface, &mut seq, &json!({"type":"computer.ink","tool":"pen","color":"red","size":6,"points":["230,405"]}));
        }
        let before = surface.pixels();
        send(&fake, &surface, &mut seq, cmd);
        let after = surface.pixels();
        if n == 19 {
            assert!(before.is_some() && after.is_none(), "clear must hide the overlay");
            continue;
        }
        if matches!(n, 8 | 9 | 11 | 12 | 14 | 20 | 36 | 37 | 51 | 53 | 55) {
            assert!(before == after, "state-only command {n} changed the surface");
        } else {
            assert!(before != after, "command {n} changed no presented pixel");
            check_pixels(n, before.as_deref(), after.as_deref().unwrap());
        }
        if n == 14 {
            // Prove the copy before cut can replace it, then restore the recorded outline.
            send(&fake, &surface, &mut seq, &json!({"type":"computer.ink","tool":"selection","gesture":"paste","points":["500,420"]}));
            let pasted = surface.pixels().unwrap();
            assert_eq!(pasted.pixel(530, 425), [255, 0, 0, 255]);
            assert_eq!(pasted.pixel(230, 405), [255, 0, 0, 255]);
            send(&fake, &surface, &mut seq, &cmds[13]);
        }
    }
    let report = session.stop();
    assert!(surface.pixels().is_none());
    assert_eq!(report.loop_report.unwrap().stats.route.overlay_dropped, 0);
    assert_eq!(log.input_events().len(), 0);
    assert_eq!(unjoined_threads(), 0);
}

fn check_pixels(n: usize, before: Option<&Rgba>, after: &Rgba) {
    let red = [255, 0, 0, 255];
    let blue = [0, 0, 255, 255];
    match n {
        0 => assert!((300..340).any(|x| (200..211).any(|y| after.pixel(x, y) == [0, 0, 0, 255]))),
        1 => assert_eq!(after.pixel(220, 300), blue),
        2..=7 => assert_eq!(after.pixel(260, 300 + 10 * u32::try_from(n - 2).unwrap()), blue),
        10 => {
            let [r, g, b, a] = after.pixel(400, 400);
            assert!(a > 0 && a < 255 && r == a && g == a && b == 0);
        }
        13 => assert!(before.unwrap().pixel(200, 430)[3] == 0 && after.pixel(200, 430)[3] > 0),
        15 => assert_eq!((before.unwrap().pixel(230, 405), after.pixel(230, 405)), (red, [0; 4])),
        16 => assert_eq!((before.unwrap().pixel(350, 425), after.pixel(350, 425)), ([0; 4], red)),
        17 => assert_eq!((before.unwrap().pixel(350, 425), after.pixel(350, 425)), (red, [0; 4])),
        18 => assert!((0..24).any(|x| (0..24).any(|y| after.pixel(x, y)[3] > 0))),
        21 => {
            let pixels = after.data().as_chunks::<4>().0;
            assert!(pixels.contains(&[255; 4]) && pixels.contains(&[0, 0, 0, 255]));
        }
        52 => assert!((145..850).any(|x| before.unwrap().pixel(x, 292)[3] > 0 && after.pixel(x, 292)[3] == 0)),
        _ => {}
    }
}

#[test]
fn missing_selection_or_clipboard_draws_nothing_then_recovers_in_the_same_call() {
    let _guard = SERIAL.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let op = |gesture: &str| json!({"type":"computer.ink","tool":"selection","gesture":gesture,"points":[]});
    let fake = script(&[
        op("copy"),
        op("cut"),
        op("paste"),
        json!({"type":"computer.ink","tool":"pen","points":["50,50"]}),
        json!({"type":"computer.ink","tool":"selection","points":["40,40","60,60"]}),
        op("copy"),
        op("cut"),
        op("paste"),
    ]);
    let (mut deps, _) = call::deps(&fake.endpoint());
    let surface = FakeOverlay::default();
    deps.overlay = Some(Box::new(surface.clone()));
    let session = Session::start(deps).unwrap();
    wait(&fake, || fake.script_finished());
    // Answered at hand-off: wait for the last one to be drawn. A count would not do, because opening
    // the window records clears of its own, and the cut before the paste leaves the pixel blank.
    wait(&fake, || matches!(surface.messages().last(), Some(Recorded::Draw { gesture: Some(g), .. }) if g == "paste"));
    assert_eq!(surface.pixels().unwrap().pixel(50, 50), [255, 0, 0, 255]);
    let _ = session.stop();
    let messages = fake.received();
    let results: Vec<_> = messages.iter().filter(|v| v["type"] == "computer.command.results").map(|v| &v["results"][0]).collect();
    assert_eq!(results.len(), 8);
    // Answered at hand-off, as in the reference: the overlay's refusal to copy, cut or paste
    // nothing is measured, not answered.
    for (n, r) in results.iter().enumerate() {
        assert_eq!(r["command_id"], format!("ink-{n}"));
        assert_eq!(r["status"], "succeeded");
    }
    assert_eq!(unjoined_threads(), 0);
}
