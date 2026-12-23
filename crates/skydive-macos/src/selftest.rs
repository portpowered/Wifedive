//! The live checks `skydive test` runs on macOS ([`skydive::selftest`]). There is no input on
//! macOS yet, so only capture is checked.
//!
//! - `permission`: whether this process holds Screen Recording. It never asks: run the command
//!   from a terminal that holds the grant (System Settings > Privacy & Security > Screen
//!   Recording).
//! - `displays`: what ScreenCaptureKit can capture, main display first.
//! - `capture`: the main display captured for [`Options::capture_for`]; time to the first picture
//!   and how many came (ScreenCaptureKit sends none while nothing on screen changes).
//! - `injected input`, `takeover`: skipped, not built for macOS yet.

use std::sync::mpsc::{RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use skydive::selftest::{Check, Options, ms};

use crate::{Capture, Display, displays, screen_recording_granted};

/// The size pictures are scaled to for the check.
const MAX: (u32, u32) = (1920, 1080);
/// How long to wait for the first picture.
const FIRST_WITHIN: Duration = Duration::from_secs(5);

/// Runs every check, in order, and returns them all (skipped ones included).
#[must_use]
pub fn run(opts: &Options) -> Vec<Check> {
    let not_yet = |name: &str| Check::skip(name, "no input on macOS yet");
    if !screen_recording_granted() {
        return vec![
            Check::fail(
                "permission",
                "this process does not hold Screen Recording: grant it to this terminal in System Settings > Privacy & Security > Screen Recording, then restart the terminal",
            ),
            Check::skip("displays", "needs Screen Recording"),
            Check::skip("capture", "needs Screen Recording"),
            not_yet("injected input"),
            not_yet("takeover"),
        ];
    }
    let mut checks = vec![Check::pass("permission", "Screen Recording is granted")];
    match displays() {
        Ok(mut all) if !all.is_empty() => {
            all.sort_by_key(|d| !d.main);
            let list: Vec<String> =
                all.iter().map(|d| format!("{}×{}{}", d.width, d.height, if d.main { " (main)" } else { "" })).collect();
            checks.push(Check::pass("displays", format!("{}: {}", all.len(), list.join(", "))));
            checks.push(capture_check(&all[0], opts.capture_for));
        }
        Ok(_) => {
            checks.push(Check::fail("displays", "ScreenCaptureKit lists no display"));
            checks.push(Check::skip("capture", "needs a display"));
        }
        Err(e) => {
            checks.push(Check::fail("displays", format!("{e} ({})", e.reason())));
            checks.push(Check::skip("capture", "needs a display"));
        }
    }
    checks.push(not_yet("injected input"));
    checks.push(not_yet("takeover"));
    checks
}

fn capture_check(display: &Display, span: Duration) -> Check {
    let (w, h) = crate::surface_size(display.width, display.height, MAX);
    let (tx, rx) = sync_channel(1);
    let started = Instant::now();
    let capture = match Capture::start(display, w, h, move |_| {
        let _ = tx.try_send(());
    }) {
        Ok(c) => c,
        Err(e) => return Check::fail("capture", format!("{e} ({})", e.reason())),
    };
    let first = match rx.recv_timeout(FIRST_WITHIN) {
        Ok(()) => started.elapsed(),
        Err(RecvTimeoutError::Timeout | RecvTimeoutError::Disconnected) => {
            let why = capture.stopped().map_or_else(|| "none came".to_owned(), |e| e.to_string());
            return Check::fail("capture", format!("no picture within {} s: {why}", FIRST_WITHIN.as_secs()));
        }
    };
    // Pictures come only while the screen changes: count what arrives in the rest of the span.
    std::thread::sleep(span.saturating_sub(started.elapsed()));
    let (pictures, failures) = capture.counts();
    if let Some(e) = capture.stopped() {
        return Check::fail("capture", format!("the stream stopped: {e}"));
    }
    Check::pass("capture", format!("{w}×{h}: first picture after {}, {pictures} pictures, {failures} failed", ms(first)))
}
