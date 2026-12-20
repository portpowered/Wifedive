// This binary's build stamp, as `build/stamp.rs` set it at compile time. Shared by
// `portos-tray`, `portos` and `portos-skydive` with `include!`, each with that build script.

/// The short commit, or `unknown`.
pub const SHA: &str = env!("PORTOS_BUILD_SHA");
/// `3b84efb+dirty, built 2026-12-19 08:24 UTC`.
pub const STAMP: &str = env!("PORTOS_BUILD_STAMP");
const DIRTY: &str = env!("PORTOS_BUILD_DIRTY");
const UNIX: &str = env!("PORTOS_BUILD_UNIX");
const UTC: &str = env!("PORTOS_BUILD_UTC");

/// `{version, sha, dirty, built_unix, built_utc}`: what a recording notes about its client
/// and what the settings page shows (in local time).
#[must_use]
pub fn json() -> serde_json::Value {
    serde_json::json!({
        "version": env!("CARGO_PKG_VERSION"),
        "sha": SHA,
        "dirty": DIRTY == "1",
        "built_unix": UNIX.parse::<u64>().ok(),
        "built_utc": UTC,
    })
}
