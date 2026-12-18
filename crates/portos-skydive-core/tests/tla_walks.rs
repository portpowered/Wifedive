//! The TLA+ models (`docs/spec/tla`) as property tests (core Task 8): seeded random
//! walks of each model's actions over the core in the sim, every invariant translated to the core's
//! state or its effects and checked after every tick. `tla/` holds the driver and one module per
//! model; the mapping from each TLA invariant to its check is in those modules' docs.
//!
//! 200 seeds of 300 steps per model by default. A failing seed panics with its step list;
//! `SKYDIVE_SEED=<n>` replays that seed alone. Longer runs: `SKYDIVE_WALK_SEEDS=<count>` and
//! `SKYDIVE_WALK_STEPS=<steps>`, for example
//! `SKYDIVE_WALK_SEEDS=5000 cargo test --release -p portos-skydive-core --test tla_walks`.
//!
//! The text-input bug the walks found (a full pending list forgot a newer submission) is guarded by
//! the unit test in `systems/text_input.rs`, not by a seed here: a seed only replays one version of
//! the generator.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing, clippy::arithmetic_side_effects)]

mod tla;

use tla::common::Common;
use tla::inspect::Inspect;
use tla::memory::Memory;
use tla::session::Session;
use tla::{Model, WalkCfg, run, steps};

fn walk_cfg(capture: bool, open_first: bool) -> WalkCfg {
    WalkCfg { steps: steps(), capture, close_weight: 1, wait_weight: 80, open_first }
}

#[test]
fn skydive_session_model_holds() {
    run("skydive_session_model_holds", walk_cfg(true, false), || {
        vec![Box::new(Common::default()) as Box<dyn Model>, Box::new(Session::new())]
    });
}

#[test]
fn skydive_memory_model_holds() {
    run("skydive_memory_model_holds", walk_cfg(false, true), || {
        vec![Box::new(Common::default()) as Box<dyn Model>, Box::new(Memory::default())]
    });
}

#[test]
fn skydive_inspect_model_holds() {
    run("skydive_inspect_model_holds", walk_cfg(true, true), || {
        vec![Box::new(Common::default()) as Box<dyn Model>, Box::new(Inspect::default())]
    });
}

#[test]
fn skydive_client_model_holds() {
    run("skydive_client_model_holds", walk_cfg(true, true), tla::client::models);
}
