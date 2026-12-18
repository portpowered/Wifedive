//! Sans-IO core of the Skydive client. See `docs/skydive-core-spec.md`.
#![forbid(unsafe_code)]
#![deny(
    clippy::indexing_slicing,
    clippy::arithmetic_side_effects,
    clippy::large_enum_variant,
    clippy::large_types_passed_by_value,
    clippy::wildcard_enum_match_arm
)]

pub mod bounded;
pub mod check;
pub mod effects;
pub mod fresh;
pub mod ids;
pub mod input;
pub mod latency;
pub mod metrics;
pub mod overflow;
pub mod schedule;
pub mod systems;
pub mod telemetry;
pub mod time;
pub mod wire;

#[cfg(feature = "sim")]
pub mod sim;
