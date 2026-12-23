//! The live checks `skydive test` runs on Linux ([`skydive::selftest`]): what this X11 desktop can
//! do for a Skydive call, measured on the real display.
//!
//! - `session`: the X11 display it binds to, and where that came from.
//! - `monitors`, `windows`: what the display reports.
//! - `capture`: whole-screen grabs for [`Options::capture_for`]; size and time per picture.
//! - `guarded input` (`--input`, feature `input`): the pointer moved 3 pixels and back through the
//!   guarded XTEST sink on the primary monitor; it must land, and the activity monitor must not
//!   take it for the person's.
//! - `takeover` (`--takeover`, feature `input`): the person presses a key or moves the mouse; the
//!   guard must count it, and the next step must be refused with `USER_ACTIVE`.

use std::time::{Duration, Instant};

use portos_linux_desktop::session::SessionSource;
use portos_linux_desktop::{Observer, Screen, X11Session};
use skydive::selftest::{Check, Options, median_p95, ms};

/// Runs every check `opts` allows on the interactive login's display, in order, and returns them
/// all (skipped ones included). Without a display only `session` is returned, failed.
#[must_use]
pub fn run(opts: &Options) -> Vec<Check> {
    match portos_linux_desktop::session::resolve() {
        Ok(session) => run_on(&session, opts),
        Err(e) => vec![Check::fail("session", format!("{} ({})", e.message, e.reason()))],
    }
}

/// As [`run`], on `session`.
#[must_use]
pub fn run_on(session: &X11Session, opts: &Options) -> Vec<Check> {
    let from = match &session.source {
        SessionSource::Environment => "this process's DISPLAY".to_owned(),
        SessionSource::Login(id) => format!("the active login {id}"),
        SessionSource::Given => "given".to_owned(),
    };
    let mut checks = vec![Check::pass("session", format!("X11 display {} ({from})", session.display))];
    match Observer::open(session) {
        Ok(observer) => {
            checks.push(monitor_check(&observer));
            checks.push(match observer.top_level() {
                Ok(w) => Check::pass("windows", format!("{} top-level windows", w.len())),
                Err(e) => Check::fail("windows", format!("the windows cannot be listed: {e}")),
            });
        }
        Err(e) => checks.push(Check::fail("monitors", format!("the display cannot be read: {e}"))),
    }
    checks.push(capture_check(session, opts.capture_for));
    checks.extend(input_checks(session, opts));
    checks
}

fn monitor_check(observer: &Observer) -> Check {
    match observer.monitors() {
        Ok(m) if m.is_empty() => Check::fail("monitors", "the display reports no monitor"),
        Ok(m) => {
            let list: Vec<String> = m
                .iter()
                .map(|m| {
                    let primary = if m.primary { " (primary)" } else { "" };
                    format!("{} {}×{} at ({},{}){primary}", m.name, m.rect.width, m.rect.height, m.rect.x, m.rect.y)
                })
                .collect();
            Check::pass("monitors", format!("{}: {}", m.len(), list.join(", ")))
        }
        Err(e) => Check::fail("monitors", format!("the monitors cannot be read: {e}")),
    }
}

fn capture_check(session: &X11Session, span: Duration) -> Check {
    let mut screen = match Screen::open(session) {
        Ok(s) => s,
        Err(e) => return Check::fail("capture", format!("the screen cannot be opened: {e}")),
    };
    let shm = if screen.shared_memory() { "shared memory" } else { "no shared memory" };
    let (w, h) = screen.size();
    let started = Instant::now();
    let mut times = Vec::new();
    while times.is_empty() || started.elapsed() < span {
        let at = Instant::now();
        if let Err(e) = screen.grab() {
            return Check::fail("capture", format!("the screen could not be captured: {e}"));
        }
        times.push(at.elapsed());
    }
    let n = times.len();
    let Some((median, p95)) = median_p95(&mut times) else { return Check::fail("capture", "no picture") };
    Check::pass("capture", format!("{n} pictures of {w}×{h} ({shm}): median {}, p95 {}", ms(median), ms(p95)))
}

#[cfg(not(feature = "input"))]
fn input_checks(_: &X11Session, _: &Options) -> Vec<Check> {
    vec![
        Check::skip("guarded input", "this build has no input (feature `input`)"),
        Check::skip("takeover", "this build has no input (feature `input`)"),
    ]
}

#[cfg(feature = "input")]
fn input_checks(session: &X11Session, opts: &Options) -> Vec<Check> {
    use portos_computer_use::DisplaySelection;

    if !opts.sends_input() {
        return vec![
            Check::skip("guarded input", "moves the pointer 3 pixels and back; --input runs it"),
            Check::skip("takeover", "needs a person at the keyboard; --takeover runs it"),
        ];
    }
    let opened = Observer::open(session).and_then(|o| o.screen_size()).and_then(|(w, h)| {
        let desktop = crate::desktop_on(session, skydive::Size::new(w, h))?;
        let input = desktop.guarded_input(DisplaySelection::Primary, skydive::Stop::new())?;
        let injector = portos_linux_desktop::Injector::open(session)?;
        let scale = Scale { surface: desktop.size(), screen: (w, h) };
        Ok((desktop, input, injector, scale))
    });
    let (_desktop, mut input, injector, scale) = match opened {
        Ok(v) => v,
        Err(e) => {
            return vec![
                Check::fail("guarded input", format!("guarded input could not start: {e}")),
                Check::skip("takeover", "needs guarded input"),
            ];
        }
    };
    let pointer = pointer_check(&mut input, &injector, scale);
    let takeover = if opts.takeover {
        takeover_check(&mut input, &injector, scale, opts.person_within)
    } else {
        Check::skip("takeover", "needs a person at the keyboard; --takeover runs it")
    };
    vec![pointer, takeover]
}

/// Screen pixels to the surface's (the same unless the screen was scaled down).
#[cfg(feature = "input")]
#[derive(Clone, Copy)]
struct Scale {
    surface: skydive::Size,
    screen: (u32, u32),
}

#[cfg(feature = "input")]
impl Scale {
    fn to_surface(self, (x, y): (i32, i32)) -> (u32, u32) {
        let axis = |v: i32, to: u32, from: u32| {
            let v = u64::try_from(v.max(0)).unwrap_or(0) * u64::from(to) / u64::from(from.max(1));
            u32::try_from(v).unwrap_or(u32::MAX)
        };
        (axis(x, self.surface.width, self.screen.0), axis(y, self.surface.height, self.screen.1))
    }
}

#[cfg(feature = "input")]
fn pointer_check(input: &mut crate::GuardedInput, injector: &portos_linux_desktop::Injector, scale: Scale) -> Check {
    use skydive::InputSink as _;
    const NAME: &str = "guarded input";
    let Some((monitor, (mx, my, mw, mh))) = input.granted() else { return Check::fail(NAME, "no monitor was granted") };
    let Ok(start) = injector.pointer() else { return Check::fail(NAME, "the pointer position cannot be read") };
    let (mw, mh) = (i32::try_from(mw).unwrap_or(8), i32::try_from(mh).unwrap_or(8));
    // Inside the granted monitor, and toward its middle so the move is never clamped.
    let inside = (start.0.clamp(mx + 4, mx + mw - 5), start.1.clamp(my + 4, my + mh - 5));
    let target = (inside.0 + if inside.0 > mx + mw / 2 { -3 } else { 3 }, inside.1);
    let asked = [inside, target, inside];
    let mut landed = Vec::new();
    for point in asked {
        let (sx, sy) = scale.to_surface(point);
        if let Err(e) = input.pointer(sx, sy) {
            let _ = injector.move_to(start.0, start.1);
            return Check::fail(NAME, format!("the guard refused a move on {monitor}: {}", e.0));
        }
        landed.push(injector.pointer().ok());
    }
    let _ = injector.move_to(start.0, start.1);
    let off = |got: &Option<(i32, i32)>, want: (i32, i32)| got.is_none_or(|g| (g.0 - want.0).abs() > 1 || (g.1 - want.1).abs() > 1);
    if landed.iter().zip(asked).any(|(got, want)| off(got, want)) {
        return Check::fail(NAME, format!("the pointer did not land: asked {asked:?}, got {landed:?}"));
    }
    // The activity monitor reads XInput events on its own connection: give it a moment to see
    // ours, then ask whether it took them for the person's.
    let settle = Instant::now() + Duration::from_millis(300);
    while Instant::now() < settle && input.interruptions() == 0 {
        std::thread::sleep(Duration::from_millis(10));
    }
    if input.interruptions() > 0 {
        return Check::fail(NAME, "the XTEST moves were taken for the person's input");
    }
    Check::pass(NAME, format!("3 XTEST moves on {monitor} landed; none was taken for the person's"))
}

#[cfg(feature = "input")]
fn takeover_check(input: &mut crate::GuardedInput, injector: &portos_linux_desktop::Injector, scale: Scale, within: Duration) -> Check {
    use skydive::InputSink as _;
    const NAME: &str = "takeover";
    let before = input.interruptions();
    eprintln!("takeover: press any key or move the mouse now ({} s)…", within.as_secs());
    let deadline = Instant::now() + within;
    while input.interruptions() == before {
        if Instant::now() > deadline {
            return Check::fail(NAME, format!("no key or mouse input from a person within {} s", within.as_secs()));
        }
        std::thread::sleep(Duration::from_millis(10));
    }
    let Ok(here) = injector.pointer() else { return Check::fail(NAME, "the pointer position cannot be read") };
    let (sx, sy) = scale.to_surface(here);
    match input.pointer(sx, sy) {
        Err(e) if e.0.starts_with("USER_ACTIVE") => Check::pass(NAME, "your input was seen and the next step was refused (USER_ACTIVE)"),
        Err(e) => Check::fail(NAME, format!("your input was seen, but the next step was refused for another reason: {}", e.0)),
        Ok(()) => Check::fail(NAME, "your input was seen, but the next step was still sent"),
    }
}
