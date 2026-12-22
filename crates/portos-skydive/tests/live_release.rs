//! Wire Task 19, the release table's "worker process killed" row on the real desktop: a worker
//! process holds shift through the held-input file (`LedgerSink` over `SendInputSink`), is
//! killed, and the next worker start (`deps::release_left_held`, what `Plugin::start` runs)
//! lets shift go.
//!
//! **It presses shift on this computer's real desktop**, so it is run by hand only, by the owner
//! of the desktop, who should not type while it runs (about a second). `#[ignore]`, and it returns
//! at once unless `PORTOS_SKYDIVE_DESKTOP=1`:
//!
//! ```text
//! PORTOS_SKYDIVE_DESKTOP=1 cargo test -p portos-skydive --test live_release -- --ignored --nocapture
//! ```
//!
//! What to look for: the test passes and prints `shift down after kill: true`,
//! `released at start: 1`, `shift up after start: true` and the timings. If it fails part way, a
//! guard sends shift up before the test ends; if shift still seems stuck, press and release it.
//! It prints counts, booleans and timings only.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead, BufReader, Read};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::Key;
use portos_skydive::ledger_file::{HeldFile, LedgerSink};
use portos_skydive::{SkydiveConfig, deps, key_state};
use portos_skydive_input::SendInputSink;
use portos_skydive_input::sink::InputSink;

const SHIFT: Key = Key { vk: 0x10, extended: false };
const LIMIT: Duration = Duration::from_secs(10);
const POLL: Duration = Duration::from_millis(5);
/// Set for the child: the directory its held-input file goes in.
const CHILD_DIR: &str = "PORTOS_SKYDIVE_RELEASE_CHILD";

/// Shift up on the real desktop whatever happens, so a failed run never leaves it held.
struct ShiftUp;

impl Drop for ShiftUp {
    fn drop(&mut self) {
        if key_state::down(0x10) {
            let _ = SendInputSink::new().key(SHIFT, false);
        }
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(POLL);
    }
}

#[test]
#[ignore = "presses shift on the real desktop: PORTOS_SKYDIVE_DESKTOP=1"]
fn a_killed_worker_s_held_shift_is_released_at_the_next_start() {
    if std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
        eprintln!("skipped: set PORTOS_SKYDIVE_DESKTOP=1");
        return;
    }
    let _guard = ShiftUp;
    assert!(!key_state::down(0x10), "let go of shift before the test starts");
    let dir = tempfile::tempdir().unwrap();
    let file = HeldFile::in_dir(dir.path());

    // The "worker": this test binary again, running only `child_holds_shift`.
    let started = Instant::now();
    let mut child = Command::new(std::env::current_exe().unwrap())
        .args(["--exact", "child_holds_shift", "--ignored", "--nocapture", "--test-threads=1"])
        .env(CHILD_DIR, dir.path())
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let mut out = BufReader::new(child.stdout.take().unwrap());
    let mut line = String::new();
    while !line.contains("held") {
        line.clear();
        assert!(out.read_line(&mut line).unwrap() > 0, "the child ended before it held shift");
    }
    assert!(file.read().is_some_and(|h| h.keys == [SHIFT]), "the file lists shift");
    let held = started.elapsed();

    child.kill().unwrap();
    let _ = child.wait();
    let mut rest = Vec::new();
    let _ = out.read_to_end(&mut rest);
    let down = key_state::down(0x10);
    println!("shift down after kill: {down}");
    assert!(down, "a killed process leaves injected keys down: what this row is for");

    let restart = Instant::now();
    let config = SkydiveConfig { data_dir: Some(PathBuf::from(dir.path())), ..SkydiveConfig::default() };
    let released = deps::release_left_held(&config);
    println!("released at start: {released}");
    wait_until("shift up", || !key_state::down(0x10));
    println!("shift up after start: true");
    println!("timings: child held shift in {held:?}, released in {:?}", restart.elapsed());
    assert_eq!(released, 1);
    assert!(file.read().is_none(), "the file is gone");
}

/// The child half of the test above: holds shift through the held-input file, says so, and waits
/// to be killed. Does nothing unless the parent started it.
#[test]
#[ignore = "the child of a_killed_worker_s_held_shift_is_released_at_the_next_start"]
fn child_holds_shift() {
    let Some(dir) = std::env::var_os(CHILD_DIR) else { return };
    let mut sink = LedgerSink::new(SendInputSink::new(), HeldFile::in_dir(&PathBuf::from(dir)));
    sink.key(SHIFT, true).unwrap();
    println!("held");
    // Blocks until the parent kills this process (or closes stdin, if it fails first).
    let mut buf = [0u8; 1];
    let _ = std::io::stdin().read(&mut buf);
    sink.key(SHIFT, false).unwrap();
}
