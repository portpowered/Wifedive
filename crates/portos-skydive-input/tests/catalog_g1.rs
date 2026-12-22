//! Direct W9–W11 checks. The combined G1 run lives in the driver, which already links
//! core, input and the offscreen overlay. Input has no dependency on the driver.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, reason = "fixture assertions")]
#[path = "../../portos-skydive-core/tests/catalog/cases.rs"]
mod cases;
#[path = "catalog/desktop.rs"]
mod desktop;

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::Command;
use portos_skydive_input::edge::{CoordEpoch, Execute, InputEpoch};
use portos_skydive_input::executor::{Config, Executor};
use portos_skydive_input::keymap::{self, KeyError, Translation};
include!("catalog/render.rs");

#[test]
#[should_panic(expected = "wrong resolver calls")]
fn a_success_without_resolving_the_query_fails() {
    let fixture = include_str!("../../portos-skydive-core/tests/tools/spotlight/focus.json");
    let c = serde_json::from_str(fixture).unwrap();
    let (_, log, _) = desktop::setup(&c);
    desktop::check(&c, &log);
}

#[test]
fn keymap_and_fake_sink() {
    for c in cases::cases("G1") {
        if c["tool"] == "keymap" {
            let mapped = keymap::parse_hotkey(c["chord"].as_str().unwrap());
            assert_eq!(render(&mapped), c["translation"], "{}", cases::label(&c));
            continue;
        }
        if c["desktop"]["interrupt_after"].is_string()
            || !c["steps"].is_array()
            || c["desktop"]["physical"].is_string()
            || c["desktop"]["stale"] == true
            || c["variant"] == "unknown"
            || Command::from_wire(&cases::target(&c)["command"]).is_err()
        {
            continue;
        }
        let (sink, log, maps) = desktop::setup(&c);
        let mut exec = Executor::new(sink, maps, InputEpoch::new(), Config::default());
        for step in cases::steps(&c) {
            let cmd = Command::from_wire(&step["command"]).unwrap();
            let id = step["command_id"].as_str().unwrap().to_owned();
            let r = exec.execute(&Execute { id, cmd, epoch: CoordEpoch(0), input_epoch: 0 });
            assert_eq!(r.id, step["answer"]["command_id"]);
            assert_eq!(
                r.outcome.wire(),
                (step["answer"]["status"].as_str().unwrap(), step["answer"]["code"].as_str()),
                "{}",
                cases::label(&c)
            );
        }
        desktop::check(&c, &log);
        assert!(exec.ledger().is_empty());
    }
}
