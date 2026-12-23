//! The production input adapter and offscreen presenter, driven by the virtual schedule.
use super::{cases, desktop, until};
use portos_skydive_core::effects::Effect;
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::sim::Component;
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_input::edge::{CoordEpoch, Execute, InputEpoch};
use portos_skydive_input::executor::{Config, Executor};
use portos_skydive_session::edge::input::{InstantMap, to_core_report, to_input_command};
use portos_skydive_session::edge::overlay::Recorded;
use portos_skydive_session::edge::overlay::{FakeOverlay, OverlayStart};
use portos_skydive_session::edge::{LoopClock, ManualClock};
use portos_skydive_session::rings::{InRing, Policy};

use portos_skydive_transport::profile::Size;
use serde_json::Value;
use std::sync::Arc;
#[path = "../../../portos-skydive-core/tests/catalog/replay.rs"]
pub(super) mod replay;
#[path = "../../../portos-skydive-core/tests/support/mod.rs"]
mod support;

pub(super) fn components(c: &Value, surface: &FakeOverlay) -> (Component, desktop::Observed) {
    let (sink, log, maps) = desktop::setup(c);
    let input_epoch = InputEpoch::new();
    let mut exec = Executor::new(sink, maps, input_epoch.clone(), Config::default());
    let start = MonoTime::from_ms(2000);
    let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(start, ClockMap { mono0: start, ntp0: NtpMs(0) }));
    let (tx, mut rx) = InRing::new(16, 0, Policy::Fail, clock.clone());
    let mut lane = Box::new(surface.clone()).start(Size { width: 1024, height: 660 }).unwrap();
    let mut overlay = lane.take_sink(tx, clock);
    let c = c.clone();
    let surface = surface.clone();
    let run: Component = Box::new(move |at, e| {
        let _keep_alive = &lane;
        let Emitted::Effect { effect, arena } = e else { return None };
        match effect {
            Effect::Execute { cmd, id, epoch } if !cmd.is_annotation() => {
                let job = Execute {
                    id: id.as_str().to_owned(),
                    cmd: to_input_command(&cmd, arena).unwrap(),
                    epoch: CoordEpoch(epoch.0.into()),
                    input_epoch: 0,
                };
                let report = exec.execute(&job);
                if c["desktop"]["interrupt_after"] == id.as_str() {
                    input_epoch.bump();
                    exec.idle_check();
                }
                let time = InstantMap::new(report.finished, at);
                return Some(to_core_report(report, &time));
            }
            Effect::Execute { id, .. } => {
                overlay.send(e).unwrap();
                let reply = until(|| rx.try_next()).item;
                if id.as_str() == "case" {
                    check_overlay(&c, &surface);
                }
                return Some(reply);
            }
            Effect::ReleaseAll => exec.release_all(),
            Effect::ShowReview { .. } | Effect::HideReview | Effect::ClearAnnotations => overlay.send(e).unwrap(),
            _ => {}
        }
        None
    });
    (run, log)
}

/// Whether the overlay already shows what `c` expects. A drawing is answered when it is handed
/// over, so a live call waits for this before [`check_overlay`].
pub fn overlay_shows(c: &Value, surface: &FakeOverlay) -> bool {
    let Some(expect) = c["overlay"].as_str() else { return true };
    let messages = surface.messages();
    let pixel = || surface.pixels().map_or([0; 4], |p| p.pixel(50, 50));
    let cmd = &cases::target(c)["command"];
    let drawn = match expect {
        "refused" | "accepted" => true,
        "empty" => matches!(messages.last(), Some(Recorded::Clear { empty: true })),
        "erased" => pixel()[3] == 0,
        "visible" => surface.pixels().is_some_and(|p| p.data().iter().any(|v| *v != 0)),
        "pixel" => serde_json::json!(pixel()) == c["rgba"],
        _ => unreachable!(),
    };
    let last = match cmd["type"].as_str() {
        // The gesture too: a case can draw twice with one tool, and the first must not pass for
        // the last (an answer now comes as soon as the overlay has the drawing, before it shows).
        Some("computer.ink") if expect != "refused" => matches!(messages.last(), Some(Recorded::Draw { tool, gesture, .. })
            if *tool == cmd["tool"] && (c["variant"] == "hold" || gesture.as_deref() == cmd["gesture"].as_str())),
        Some("computer.angle") => matches!(messages.last(), Some(Recorded::Angle(..))),
        _ => true,
    };
    drawn && last
}

pub fn check_overlay(c: &Value, surface: &FakeOverlay) {
    let Some(expect) = c["overlay"].as_str() else { return };
    let messages = surface.messages();
    let pixel = || surface.pixels().map_or([0; 4], |p| p.pixel(50, 50));
    let cmd = &cases::target(c)["command"];
    match expect {
        "refused" => assert!(!messages.iter().any(|m| matches!(m, Recorded::Draw { .. }))),
        "empty" => assert!(matches!(messages.last(), Some(Recorded::Clear { empty: true }))),
        "erased" => assert_eq!(pixel()[3], 0),
        "visible" => assert!(surface.pixels().is_some_and(|p| p.data().iter().any(|v| *v != 0))),
        "pixel" => {
            assert_eq!(serde_json::json!(pixel()), c["rgba"]);
        }
        "accepted" => {}
        _ => unreachable!(),
    }
    if cmd["type"] == "computer.ink" && expect != "refused" {
        let Some(Recorded::Draw { tool, gesture, .. }) = messages.last() else { panic!("missing presented ink") };
        assert_eq!(tool, &cmd["tool"]);
        if c["variant"] != "hold" {
            assert_eq!(gesture.as_deref(), cmd["gesture"].as_str());
        }
    }
    if cmd["type"] == "computer.angle" {
        assert!(matches!(messages.last(),Some(Recorded::Angle(_,v)) if Some(*v)==cmd["degrees"].as_f64()));
    }
}
