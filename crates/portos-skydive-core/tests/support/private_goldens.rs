//! Where the private Skydive goldens are.
//!
//! The recordings of real sessions are not in this repository. The tests that replay them read
//! the folder `PORTOS_SKYDIVE_GOLDENS` names, by default `portos-wifedive-goldens/goldens` beside
//! the checkout, and skip with one line on stderr when it holds no `index.json`. The public
//! synthetic set (`crates/portos-skydive-core/tests/goldens-synthetic`) always runs.
#![allow(dead_code, unreachable_pub, clippy::disallowed_methods, clippy::panic)]

use std::io::Write as _;
use std::path::PathBuf;

/// The variable that names the private goldens folder.
pub const ENV: &str = "PORTOS_SKYDIVE_GOLDENS";

/// The workspace root (every crate that includes this file is at `crates/<name>`).
pub fn workspace() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("..").join("..")
}

/// The private goldens folder, present or not.
pub fn dir() -> PathBuf {
    match std::env::var_os(ENV) {
        Some(p) if !p.is_empty() => PathBuf::from(p),
        _ => workspace().join("..").join("portos-wifedive-goldens").join("goldens"),
    }
}

/// Whether the private goldens are there.
pub fn present() -> bool {
    dir().join("index.json").is_file()
}

/// The private goldens folder, or `None` after printing the line that says the calling test
/// skipped. Written to stderr directly so it shows even when the test harness captures output.
pub fn require() -> Option<PathBuf> {
    if present() {
        return Some(dir());
    }
    let test = std::thread::current().name().unwrap_or("test").to_owned();
    let _ = writeln!(std::io::stderr().lock(), "skipped {test}: private Skydive goldens not found at {} (set {ENV})", dir().display());
    None
}

/// A file under the private goldens, or `None` (with the skip line) when they are absent.
pub fn read(rel: &str) -> Option<String> {
    let dir = require()?;
    Some(std::fs::read_to_string(dir.join(rel)).unwrap_or_else(|e| panic!("{rel} in {}: {e}", dir.display())))
}

/// The public synthetic goldens.
pub fn synthetic_dir() -> PathBuf {
    workspace().join("crates").join("portos-skydive-core").join("tests").join("goldens-synthetic")
}
