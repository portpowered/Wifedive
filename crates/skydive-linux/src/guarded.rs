//! Guarded live input on X11 (feature `input`; platform tests F12): the XTEST sink with the
//! computer-use engine's policy in front of every step.
//!
//! - **Display grant** ([`portos_computer_use::DisplayGrant`]): bound to one monitor (`RandR`) when
//!   the input opens; a pointer step must land on it, over a window that is not this process's
//!   own; a key step goes only to a focused window that is mostly on it. The monitors are read
//!   again before each step: if the granted one goes away the grant ends for good.
//! - **Physical takeover** ([`portos_computer_use::Takeover`]): the activity monitor reports the
//!   person's own keyboard and mouse (`XInput2` raw events from a device that is not XTEST). The
//!   first touch lets go of everything held at once, from the monitor's thread, and every step is
//!   refused until the person has been still for a moment.
//! - **Revocation** ([`Revoke`]): the host (a stop button, a signal) ends the grant; held input is
//!   let go and every later step is refused. A grant never resumes.
//! - **Stop**: the call's stop control, as for the plain sink.
//!
//! Every refused step lets go of held input and reaches the model as a failed step whose message
//! starts with the refusal's reason (`OUTSIDE_GRANT: …`, `USER_ACTIVE: …`). Windows report
//! [`Elevation::No`]: X11 has no integrity levels that drop injected input.

use std::io;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Instant;

use portos_computer_use::grant::{
    DisplayInfo, Elevation, EndReason, GrantDecision, GrantRefusal, ScreenPoint, ScreenRect, SessionEvent, WindowId, WindowInfo,
};
use portos_computer_use::{DisplayGrant, DisplaySelection, Takeover};
use portos_linux_desktop::{ActivityMonitor, Injector, Monitor, Observer, Rect, TopWindow, X11Session};
use skydive::{Button, InputError, InputSink, Key};

use crate::input::{DesktopInput, lock};

/// The policy state the sink and the activity monitor share.
struct Guard {
    grant: DisplayGrant,
    takeover: Takeover,
    /// Set once the grant ends (revoked, or its monitor gone); it never resumes.
    ended: Option<EndReason>,
}

impl Guard {
    fn event(&mut self, event: SessionEvent) -> Result<(), EndReason> {
        if let GrantDecision::End(why) = self.grant.on_session_event(event) {
            self.ended = Some(why);
            return Err(why);
        }
        Ok(())
    }
}

struct Shared {
    guard: Mutex<Guard>,
    injector: Arc<Mutex<Injector>>,
}

impl Shared {
    fn guard(&self) -> MutexGuard<'_, Guard> {
        self.guard.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Whether the agent may act now: the grant has not ended and the person is still.
    fn may_act(&self) -> Result<(), InputError> {
        let g = self.guard();
        if let Some(why) = g.ended {
            return Err(grant_refused(&GrantRefusal::Ended(why)));
        }
        g.takeover.check(Instant::now()).map_err(|r| {
            let e = r.to_rpc_error();
            InputError(format!("{}: {}", portos_computer_use::UserActive::REASON, e.message))
        })
    }
}

/// Ends a guarded input's display grant from anywhere (a stop button, a signal handler's thread):
/// held input is let go at once and every later step is refused. Cloning shares the input.
#[derive(Clone)]
pub struct Revoke(Arc<Shared>);

impl Revoke {
    pub fn revoke(&self) {
        let _ = self.0.guard().event(SessionEvent::Revoked);
        lock(&self.0.injector).release_all();
    }
}

/// The XTEST sink with the display grant, physical takeover and revocation in front of it. Made
/// by [`crate::Desktop::guarded_input`].
pub struct GuardedInput {
    inner: DesktopInput,
    observer: Observer,
    shared: Arc<Shared>,
    _monitor: ActivityMonitor,
}

fn grant_refused(r: &GrantRefusal) -> InputError {
    InputError(format!("{}: {}", r.reason(), r.to_rpc_error().message))
}

fn x_refused(e: io::Error) -> InputError {
    InputError(format!("X11: {e}"))
}

fn screen_rect(r: Rect) -> ScreenRect {
    ScreenRect { x: r.x, y: r.y, width: r.width, height: r.height }
}

fn displays(monitors: &[Monitor]) -> Vec<DisplayInfo> {
    monitors.iter().map(|m| DisplayInfo { id: m.name.clone(), primary: m.primary, bounds: screen_rect(m.rect) }).collect()
}

/// The overlap of two rectangles, in pixels.
fn overlap(a: Rect, b: Rect) -> u64 {
    let x = (i64::from(a.x).max(i64::from(b.x)), (i64::from(a.x) + i64::from(a.width)).min(i64::from(b.x) + i64::from(b.width)));
    let y = (i64::from(a.y).max(i64::from(b.y)), (i64::from(a.y) + i64::from(a.height)).min(i64::from(b.y) + i64::from(b.height)));
    u64::try_from((x.1 - x.0).max(0) * (y.1 - y.0).max(0)).unwrap_or(0)
}

/// The monitor a window is mostly on.
fn monitor_of(window: Rect, monitors: &[Monitor]) -> Option<String> {
    monitors.iter().map(|m| (overlap(window, m.rect), m)).filter(|(n, _)| *n > 0).max_by_key(|(n, _)| *n).map(|(_, m)| m.name.clone())
}

/// What the grant needs to know about a window.
fn info(w: &TopWindow, monitors: &[Monitor]) -> WindowInfo {
    WindowInfo {
        window_id: WindowId(u64::from(w.id)),
        process_id: w.pid.unwrap_or(0),
        app_id: if w.app_id.is_empty() { format!("window {:#x}", w.id) } else { w.app_id.clone() },
        elevation: Elevation::No,
        monitor: monitor_of(w.outer, monitors),
    }
}

/// The root window (no window there): nobody's, on whichever monitor the point is.
fn root_info(at: (i32, i32), monitors: &[Monitor]) -> WindowInfo {
    WindowInfo {
        window_id: WindowId(0),
        process_id: 0,
        app_id: "the desktop".into(),
        elevation: Elevation::No,
        monitor: monitors.iter().find(|m| m.rect.contains(at.0, at.1)).map(|m| m.name.clone()),
    }
}

impl GuardedInput {
    /// Binds the grant to the monitor `selection` names and starts watching for the person.
    pub(crate) fn open(session: &X11Session, inner: DesktopInput, selection: DisplaySelection) -> io::Result<GuardedInput> {
        let observer = Observer::open(session)?;
        let monitors = observer.monitors()?;
        let mut grant = DisplayGrant::new(selection).with_own_processes(vec![std::process::id()]);
        if let Err(r) = grant.bind(&displays(&monitors)) {
            let names: Vec<_> = monitors.iter().map(|m| m.name.as_str()).collect();
            return Err(io::Error::new(
                io::ErrorKind::PermissionDenied,
                format!("{}: {} (monitors: {})", r.reason(), r.to_rpc_error().message, names.join(", ")),
            ));
        }
        let shared =
            Arc::new(Shared { guard: Mutex::new(Guard { grant, takeover: Takeover::default(), ended: None }), injector: inner.injector() });
        let watcher = Arc::clone(&shared);
        let monitor = ActivityMonitor::start(session, move |_| {
            let interrupts = watcher.guard().takeover.physical(Instant::now());
            if interrupts {
                lock(&watcher.injector).release_all();
            }
        })?;
        let gate = Arc::clone(&shared);
        let inner = inner.gated(Box::new(move || gate.may_act()));
        Ok(GuardedInput { inner, observer, shared, _monitor: monitor })
    }

    /// A handle that ends the grant.
    #[must_use]
    pub fn revoke_handle(&self) -> Revoke {
        Revoke(Arc::clone(&self.shared))
    }

    /// The granted monitor's name and area.
    #[must_use]
    pub fn granted(&self) -> Option<(String, (i32, i32, u32, u32))> {
        let g = self.shared.guard();
        g.grant.display().map(|d| (d.id.clone(), (d.bounds.x, d.bounds.y, d.bounds.width, d.bounds.height)))
    }

    /// How many times the person has taken over.
    #[must_use]
    pub fn interruptions(&self) -> u64 {
        self.shared.guard().takeover.interruptions()
    }

    /// The monitors now, with the grant told if they changed (which may end it).
    fn monitors(&mut self) -> Result<Vec<Monitor>, InputError> {
        let monitors = self.observer.monitors().map_err(x_refused)?;
        let changed = self.shared.guard().event(SessionEvent::DisplaysChanged(displays(&monitors)));
        if let Err(why) = changed {
            return Err(self.refuse(&GrantRefusal::Ended(why)));
        }
        Ok(monitors)
    }

    /// Lets go of held input and says why the step was refused.
    fn refuse(&self, r: &GrantRefusal) -> InputError {
        self.inner.let_go();
        grant_refused(r)
    }

    /// A pointer step at screen point `at` must be on the granted monitor, over a window that
    /// is not ours.
    fn check_point(&mut self, at: (i32, i32)) -> Result<(), InputError> {
        self.inner.live()?;
        let monitors = self.monitors()?;
        let under = self.observer.window_at(at.0, at.1).map_err(x_refused)?;
        let under = under.map_or_else(|| root_info(at, &monitors), |w| info(&w, &monitors));
        let checked = self.shared.guard().grant.check(ScreenPoint { x: at.0, y: at.1 }, under);
        checked.map_err(|r| self.refuse(&r))
    }

    /// A key step goes to the focused window, which must be on the granted monitor and not ours.
    fn check_keys(&mut self) -> Result<(), InputError> {
        self.inner.live()?;
        let monitors = self.monitors()?;
        let Some(focused) = self.observer.focused().map_err(x_refused)? else {
            self.inner.let_go();
            return Err(InputError("NO_TARGET: no window has the keyboard; nothing was sent".into()));
        };
        let checked = self.shared.guard().grant.check_keys(info(&focused, &monitors));
        checked.map_err(|r| self.refuse(&r))
    }
}

impl InputSink for GuardedInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.check_point(self.inner.point(x, y))?;
        self.inner.pointer(x, y)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        self.check_point(self.inner.at())?;
        self.inner.button(button, down)
    }

    fn wheel(&mut self, dx: i32, dy: i32) -> Result<(), InputError> {
        self.check_point(self.inner.at())?;
        self.inner.wheel(dx, dy)
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        self.check_keys()?;
        self.inner.key(key, down)
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        self.check_keys()?;
        self.inner.text(text)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn monitor(name: &str, x: i32, width: u32) -> Monitor {
        Monitor { name: name.into(), primary: x == 0, rect: Rect { x, y: 0, width, height: 1000 } }
    }

    #[test]
    fn a_window_is_on_the_monitor_it_mostly_covers() {
        let monitors = [monitor("left", 0, 1000), monitor("right", 1000, 1000)];
        let w = |x, width| Rect { x, y: 100, width, height: 100 };
        assert_eq!(monitor_of(w(100, 200), &monitors).as_deref(), Some("left"));
        assert_eq!(monitor_of(w(900, 300), &monitors).as_deref(), Some("right"));
        assert_eq!(monitor_of(w(3000, 100), &monitors), None);
        assert_eq!(root_info((1500, 10), &monitors).monitor.as_deref(), Some("right"));
    }

    #[test]
    fn monitors_become_display_infos() {
        let d = displays(&[monitor("DP-1", 0, 1920)]);
        assert_eq!(d[0].id, "DP-1");
        assert!(d[0].primary);
        assert_eq!(d[0].bounds, ScreenRect { x: 0, y: 0, width: 1920, height: 1000 });
    }
}
