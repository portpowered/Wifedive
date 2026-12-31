//! Test plan F30, the deadline half: timeouts, expiries and TTLs use the
//! monotonic clock, so sleep, wake and wall-clock changes cannot stretch or
//! cut them. The wall clock is only read to stamp a time on a result or to
//! seed a hash. This scans the shipped source (Rust crates, the Python SDK
//! and the bundled plugins) for any other use.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::path::{Path, PathBuf};

fn repo() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../..")
}

fn files(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for entry in std::fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        let name = path.file_name().unwrap().to_string_lossy().into_owned();
        if path.is_dir() {
            if name != "tests" && name != "__pycache__" {
                files(&path, ext, out);
            }
        } else if path.extension().is_some_and(|e| e == ext) && name != "tests.rs" && !name.starts_with("test_") {
            out.push(path);
        }
    }
}

/// Wall-clock reads that are fine: a timestamp on a result, a hash seed.
/// `fn wall_now() -> SystemTime`: one read of the wall clock each in the tray (to compare with file
/// times: a recording's age) and in `skydive::sessions` (a run's start and a session's dates, as
/// written to disk); neither sets a deadline. `droid-runner` reads it once as it starts, to put the
/// times of day it is given on its monotonic clock, and to stamp the lines of its log and trace.
/// Computer use writes when a session or picture expires on its reply; what ends it is an `Instant`.
const ALLOWED_RUST: [&str; 6] = [
    "rfc3339(SystemTime::now())",
    "rfc3339(SystemTime::now() + ttl)",
    "SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)",
    "fn wall_now() -> SystemTime { SystemTime::now() }",
    "OffsetDateTime::now_utc() - clock.now()",
    "fn wall_now() -> OffsetDateTime { OffsetDateTime::now_utc() }",
];

#[test]
fn f30_deadlines_use_the_monotonic_clock() {
    let root = repo();
    let mut bad = Vec::new();

    let mut rust = Vec::new();
    files(&root.join("crates"), "rs", &mut rust);
    assert!(rust.len() > 20, "found only {} Rust files", rust.len());
    for file in &rust {
        let text = std::fs::read_to_string(file).unwrap();
        // Unit tests at the end of a file may use the wall clock.
        let shipped = text.split("#[cfg(test)]").next().unwrap();
        for (n, line) in shipped.lines().enumerate() {
            let wall = ["SystemTime::now()", "Utc::now()", "OffsetDateTime::now"].iter().any(|w| line.contains(w));
            if wall && !ALLOWED_RUST.iter().any(|a| line.contains(a)) {
                bad.push(format!("{}:{}: {}", file.display(), n + 1, line.trim()));
            }
        }
    }

    let mut python = Vec::new();
    files(&root.join("sdk/python/portos_sdk"), "py", &mut python);
    files(&root.join("plugins"), "py", &mut python);
    assert!(!python.is_empty(), "no Python sources found");
    for file in &python {
        let text = std::fs::read_to_string(file).unwrap();
        for (n, line) in text.lines().enumerate() {
            if line.contains("time.time()") {
                bad.push(format!("{}:{}: {} (use time.monotonic())", file.display(), n + 1, line.trim()));
            }
        }
    }

    assert!(bad.is_empty(), "wall-clock time used where a deadline needs the monotonic clock:\n{}", bad.join("\n"));
}
