//! Live Windows tests: they install real hooks and send real input. `#[ignore]`d.

#![cfg(windows)]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::assert_is_empty)]

use std::sync::Arc;
use std::sync::mpsc::{TryRecvError, sync_channel};
use std::time::{Duration, Instant};

use portos_skydive_input::command::{Command, Coord, KeyRef};
use portos_skydive_input::coords::{Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, InputEpoch, Outcome};
use portos_skydive_input::executor::{Config, FixedMap, RelativeMode, spawn};
use portos_skydive_input::sink::InputSink;
use skydive_windows::hooks::Monitor;
use skydive_windows::{SendInputSink, displays};

/// Installs the low-level hooks, sends pointer and keyboard input with `SendInput` through the
/// executor, and confirms none of it is reported as physical: the hooks saw it (so they work and
/// the injected flag is what excluded it), the epoch did not move and nothing was queued.
///
/// It moves the pointer by 3 desktop points and back and taps F24 (a key no normal keyboard has).
/// Run it on an interactive desktop and keep your hands off the mouse and keyboard for a second:
///
/// `cargo test -p skydive-windows --test windows_live -- --ignored --nocapture`
#[test]
#[ignore = "installs global hooks and sends real input; needs an interactive desktop"]
fn injected_input_is_not_physical() {
    portos_windows_desktop::make_dpi_aware();
    let epoch = InputEpoch::new();
    let (phys_tx, phys_rx) = sync_channel(256);
    let monitor = Monitor::start(epoch.clone(), phys_tx).expect("hooks install");

    let all = displays();
    assert!(!all.is_empty());
    let primary = all[0];
    let mapper = Mapper::new(primary).unwrap();
    let (rep_tx, rep_rx) = sync_channel(16);
    let cfg = Config { relative: RelativeMode::DesktopPoints, ..Config::default() };
    let exec = spawn(SendInputSink::new(), Arc::new(FixedMap(mapper)), epoch.clone(), cfg, rep_tx).unwrap();

    // Move toward the middle of the display so the move is never clamped away at an edge.
    let here = SendInputSink::new().cursor().expect("cursor");
    let toward_centre = if here.x < primary.left + i32::try_from(primary.width / 2).unwrap() { 3.0 } else { -3.0 };
    let move_by = |dx: f64| Command::Move { x: Coord::Relative(dx), y: Coord::Relative(0.0) };
    exec.execute("m1", move_by(toward_centre), CoordEpoch(1)).unwrap();
    exec.execute("m2", move_by(-toward_centre), CoordEpoch(1)).unwrap();
    exec.execute("k1", Command::Press(KeyRef::Name("f24".into())), CoordEpoch(1)).unwrap();

    let deadline = Instant::now() + Duration::from_secs(10);
    let mut done = Vec::new();
    while done.len() < 3 {
        match rep_rx.recv_timeout(Duration::from_millis(50)) {
            Ok(r) => done.push(r),
            Err(_) => assert!(Instant::now() < deadline, "executor did not finish: {done:?}"),
        }
    }
    assert!(done.iter().all(|r| r.outcome == Outcome::Succeeded), "{done:?} stats {:?} epoch {}", monitor.stats(), epoch.get());

    // Wait until the hooks have seen our events (two moves, F24 down and up), then check that
    // none counted as physical.
    while monitor.stats().injected < 4 {
        assert!(Instant::now() < deadline, "the hooks did not see the injected input: {:?}", monitor.stats());
        std::thread::yield_now();
    }
    let stats = monitor.stats();
    println!("hook stats: {stats:?}");
    assert_eq!(stats.physical, 0, "injected input was reported as physical: {stats:?}");
    assert_eq!(epoch.get(), 0, "the input epoch moved");
    assert_eq!(phys_rx.try_recv(), Err(TryRecvError::Empty));

    exec.shutdown();
    monitor.shutdown();
}

/// Moves the real pointer to known pixels, the corners and edges of every display among them, and
/// reads each landing pixel back with `GetCursorPos`. This is the check on the absolute-coordinate
/// scaling: an off-by-one at the edge of a display would put every click one pixel away.
///
/// It moves the pointer all over the screen and puts it back. Keep your hands off the mouse:
///
/// `cargo test -p skydive-windows --test windows_live -- --ignored --nocapture`
#[test]
#[ignore = "moves the real pointer; needs an interactive desktop"]
fn absolute_moves_land_on_the_requested_pixel() {
    portos_windows_desktop::make_dpi_aware();
    let mut sink = SendInputSink::new();
    let start = sink.cursor().expect("cursor");
    let all = displays();
    assert!(!all.is_empty());
    let mut checked = 0usize;
    let mut misses = Vec::new();
    for d in &all {
        let (w, h) = (i32::try_from(d.width).unwrap(), i32::try_from(d.height).unwrap());
        let (l, t, r, b) = (d.left, d.top, d.left + w - 1, d.top + h - 1);
        let points = [
            (l, t),
            (r, t),
            (l, b),
            (r, b),
            (l + w / 2, t + h / 2),
            (l + 1, t + 1),
            (r - 1, b - 1),
            (l + w / 3, t + h / 7),
            (l + 2 * w / 3, t + 5 * h / 6),
            (l + 1, b - 1),
            (r - 1, t + 1),
            (l + w / 2, t),
            (l + w / 2, b),
            (l, t + h / 2),
            (r, t + h / 2),
            (l + 123, t + 77),
            (r - 311, b - 203),
        ];
        for (x, y) in points {
            let want = ScreenPx { x, y };
            sink.move_to(want).unwrap();
            let got = sink.cursor().expect("cursor");
            checked += 1;
            if got != want {
                misses.push(format!("{d:?}: wanted {want:?}, landed {got:?}"));
            }
        }
    }
    sink.move_to(start).unwrap();
    println!("checked {checked} pixels on {} display(s)", all.len());
    assert!(misses.is_empty(), "{} of {checked} missed:\n{}", misses.len(), misses.join("\n"));
}
