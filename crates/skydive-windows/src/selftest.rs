//! The live checks `skydive test` runs on Windows ([`skydive::selftest`]): what this desktop can
//! do for a Skydive call, measured on the real screen, hooks and input.
//!
//! - `displays`: the monitors, primary first.
//! - `capture`: whole-screen captures for [`Options::capture_for`]; size and time per picture.
//! - `hooks`: the low-level mouse and keyboard hooks install.
//! - `injected input` (`--input`): a 3-point pointer move and back, and F24 (a key no normal
//!   keyboard has), sent with `SendInput`; the hooks must see all of it as injected and none as a
//!   person's.
//! - `pointer landing` (`--input`): absolute moves to the corners and middle of every display land
//!   on the pixel asked for. The pointer goes back where it was.
//! - `takeover` (`--takeover`): a person presses a key or moves the mouse; the input epoch, which
//!   ends a running step with `USER_ACTIVE`, must move, and how late is reported.

use std::sync::mpsc::{Receiver, RecvTimeoutError, sync_channel};
use std::time::{Duration, Instant};

use portos_desktop_contract::keys::virtual_key;
use portos_skydive_input::coords::{DisplayRect, ScreenPx};
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput};
use portos_skydive_input::sink::InputSink as _;
use portos_windows_desktop as win;
use skydive::selftest::{Check, Options, median_p95, ms};

use crate::hooks::{Monitor, MonitorStats};
use crate::{SendInputSink, displays};

/// How long to wait for the hooks to see the input this sends.
const SEEN_WITHIN: Duration = Duration::from_secs(5);
/// Added to a refusal that comes from running outside a logged-in desktop.
const NO_DESKTOP: &str = " (no interactive desktop here: run it in a logged-in desktop session, not from a service or SSH)";
/// How long the pointer has to land after an absolute move.
const LAND_WITHIN: Duration = Duration::from_millis(500);
/// Room for the hooks' events while a check waits: far more than a check sends or a person makes.
const HOOK_QUEUE: usize = 256;
/// The DPI Windows calls 100 % (`USER_DEFAULT_SCREEN_DPI`).
const BASE_DPI: u32 = 96;
/// A whole, as a percentage.
const PERCENT: u32 = 100;
/// How far the injected check nudges the pointer, in pixels: enough to be a move, too little to see.
const NUDGE_PX: i32 = 3;
/// What the injected check sends: a nudge, the move back, F24 down and F24 up.
const INJECTED_EVENTS: u64 = 4;
/// How often a check looks again while it waits on the hooks.
const POLL: Duration = Duration::from_millis(5);

/// Runs every check `opts` allows, in order, and returns them all (skipped ones included).
#[must_use]
pub fn run(opts: &Options) -> Vec<Check> {
    win::make_dpi_aware();
    let all = displays();
    let mut checks = vec![display_check(&all), capture_check(opts.capture_for)];
    let epoch = InputEpoch::new();
    let (tx, rx) = sync_channel(HOOK_QUEUE);
    let monitor = match Monitor::start(epoch.clone(), tx) {
        Ok(m) => {
            checks.push(Check::pass("hooks", "the low-level mouse and keyboard hooks are installed"));
            Some(m)
        }
        Err(e) => {
            checks.push(Check::fail("hooks", format!("the low-level hooks could not be installed: {e}")));
            None
        }
    };
    if opts.sends_input() {
        checks.push(match &monitor {
            Some(m) => injected_check(m, &epoch, &rx),
            None => Check::skip("injected input", "needs the hooks"),
        });
        checks.push(landing_check(&all));
    } else {
        checks.push(Check::skip("injected input", "sends a tiny pointer move and F24; --input runs it"));
        checks.push(Check::skip("pointer landing", "moves the pointer to every display's corners; --input runs it"));
    }
    checks.push(match (&monitor, opts.takeover) {
        (_, false) => Check::skip("takeover", "needs a person at the keyboard; --takeover runs it"),
        (None, true) => Check::skip("takeover", "needs the hooks"),
        (Some(_), true) => takeover_check(&epoch, &rx, opts.person_within),
    });
    if let Some(m) = monitor {
        m.shutdown();
    }
    checks
}

/// A display's scale as Windows shows it: 96 DPI is 100 %.
fn scale_percent(dpi: u32) -> u32 {
    dpi * PERCENT / BASE_DPI
}

fn display_check(all: &[DisplayRect]) -> Check {
    if all.is_empty() {
        return Check::fail("displays", "no monitor is attached to this session");
    }
    let list: Vec<String> =
        all.iter().map(|d| format!("{}×{} at ({},{}) {}%", d.width, d.height, d.left, d.top, scale_percent(d.dpi))).collect();
    Check::pass("displays", format!("{}: {}", all.len(), list.join(", ")))
}

fn capture_check(span: Duration) -> Check {
    let started = Instant::now();
    let mut times = Vec::new();
    let mut size = (0, 0);
    while times.is_empty() || started.elapsed() < span {
        let at = Instant::now();
        match win::capture_screen() {
            Ok((_, px)) => {
                times.push(at.elapsed());
                size = (px.width, px.height);
            }
            Err(e) => {
                // A service or an SSH shell has no desktop to read: say so rather than only "access denied".
                let hint = if e.kind() == std::io::ErrorKind::PermissionDenied { NO_DESKTOP } else { "" };
                return Check::fail("capture", format!("the screen could not be captured: {e}{hint}"));
            }
        }
    }
    let n = times.len();
    let Some((median, p95)) = median_p95(&mut times) else { return Check::fail("capture", "no picture") };
    Check::pass("capture", format!("{n} pictures of {}×{}: median {}, p95 {}", size.0, size.1, ms(median), ms(p95)))
}

fn injected_check(monitor: &Monitor, epoch: &InputEpoch, rx: &Receiver<PhysicalInput>) -> Check {
    const NAME: &str = "injected input";
    let mut sink = SendInputSink::new();
    let Some(start) = sink.cursor() else { return Check::fail(NAME, format!("the pointer position cannot be read{NO_DESKTOP}")) };
    let Some(f24) = virtual_key("f24") else { return Check::fail(NAME, "no F24 key") };
    let before = monitor.stats();
    let (epoch_before, _) = (epoch.get(), drain(rx));
    // Toward the middle of the screen, so the move is never clamped away at an edge.
    let step = if start.x > 0 { -NUDGE_PX } else { NUDGE_PX };
    let sent = sink
        .move_to(ScreenPx { x: start.x + step, y: start.y })
        .and_then(|()| sink.move_to(start))
        .and_then(|()| sink.key(f24, true))
        .and_then(|()| sink.key(f24, false));
    if let Err(e) = sent {
        return Check::fail(NAME, format!("SendInput refused: {e}"));
    }
    let deadline = Instant::now() + SEEN_WITHIN;
    while monitor.stats().injected < before.injected + INJECTED_EVENTS {
        if Instant::now() > deadline {
            return Check::fail(NAME, format!("the hooks did not see the input: {}", seen(&before, &monitor.stats())));
        }
        std::thread::sleep(POLL);
    }
    let after = monitor.stats();
    if after.physical > before.physical || epoch.get() != epoch_before || drain(rx) > 0 {
        return Check::fail(NAME, format!("injected input counted as a person's: {}", seen(&before, &after)));
    }
    Check::pass(NAME, format!("2 moves and F24 sent; {}", seen(&before, &after)))
}

fn seen(before: &MonitorStats, after: &MonitorStats) -> String {
    format!("the hooks saw {} injected, {} physical", after.injected - before.injected, after.physical - before.physical)
}

fn landing_check(all: &[DisplayRect]) -> Check {
    const NAME: &str = "pointer landing";
    let mut sink = SendInputSink::new();
    let Some(start) = sink.cursor() else { return Check::fail(NAME, format!("the pointer position cannot be read{NO_DESKTOP}")) };
    let mut misses = Vec::new();
    let mut checked = 0;
    for d in all {
        let (w, h) = (i32::try_from(d.width).unwrap_or(0), i32::try_from(d.height).unwrap_or(0));
        let (l, t, r, b) = (d.left, d.top, d.left + w - 1, d.top + h - 1);
        for (x, y) in [(l, t), (r, t), (l, b), (r, b), (l + w / 2, t + h / 2)] {
            let want = ScreenPx { x, y };
            checked += 1;
            if let Err(e) = sink.move_to(want) {
                misses.push(format!("({x},{y}): {e}"));
                continue;
            }
            let deadline = Instant::now() + LAND_WITHIN;
            let got = loop {
                let got = sink.cursor();
                if got == Some(want) || Instant::now() > deadline {
                    break got;
                }
                std::thread::sleep(Duration::from_millis(2));
            };
            if got != Some(want) {
                misses.push(format!("({x},{y}) landed at {got:?}"));
            }
        }
    }
    let _ = sink.move_to(start);
    if misses.is_empty() {
        Check::pass(NAME, format!("{checked} of {checked} points on {} display(s) landed exactly", all.len()))
    } else {
        Check::fail(NAME, format!("{} of {checked} missed: {}", misses.len(), misses.join("; ")))
    }
}

fn takeover_check(epoch: &InputEpoch, rx: &Receiver<PhysicalInput>, within: Duration) -> Check {
    const NAME: &str = "takeover";
    drain(rx);
    let before = epoch.get();
    eprintln!("takeover: press any key or move the mouse now ({} s)…", within.as_secs());
    let input = match rx.recv_timeout(within) {
        Ok(input) => input,
        Err(RecvTimeoutError::Timeout) => {
            return Check::fail(NAME, format!("no key or mouse input from a person within {} s", within.as_secs()));
        }
        Err(RecvTimeoutError::Disconnected) => return Check::fail(NAME, "the hooks stopped"),
    };
    let seen = input.at.elapsed();
    if epoch.get() == before {
        return Check::fail(NAME, "your input was seen but the input epoch did not move: a running step would not stop");
    }
    let what = match input.kind {
        Kind::Motion => "mouse movement",
        Kind::Down | Kind::Up => "key or button press",
    };
    Check::pass(NAME, format!("your {what} stopped the model's input; seen {} after it happened", ms(seen)))
}

/// Empties the channel; how many were waiting.
fn drain(rx: &Receiver<PhysicalInput>) -> usize {
    rx.try_iter().count()
}
