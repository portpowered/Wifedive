//! The display grant at each step (wire Task 19): the executor asks its maps before each pointer and
//! key step (`MapSource::allow_pointer`, `allow_keys`); [`GrantedMaps`] answers with the
//! computer-use engine's [`DisplayGrant`], which holds the policy (the granted monitor, our own
//! windows, elevated targets). This file only gathers what the grant needs, from a
//! [`WindowProbe`], and logs a refusal by its reason (never a title, a path or an id; an elevated
//! target by its program's file name). While a secure desktop pauses the call, each step waits
//! here, on the executor's thread, until the call goes on or ends ([`CallFlags::wait_go`]).
//!
//! The model hears `failed`/`execution_failed` (`msg_command_result`). The droid gets a count
//! of elevated refusals to animate, with the fixed reason only.
//!
//! The input crate stays policy-free: it hears only "no, for this reason", and fails the command
//! with it.

use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use portos_computer_use::grant::{DisplayGrant, DisplayInfo, GrantRefusal, ScreenPoint, WindowInfo};
use portos_jsonrpc::RpcError;
use portos_skydive_input::coords::{Mapper, ScreenPx};
use portos_skydive_input::edge::{CoordEpoch, SpotlightError};
use portos_skydive_input::executor::MapSource;

use super::desktop::{CallFlags, DISPLAY_LOST_END, keeps_display};

/// One call's grant, shared by the maps (each step) and the session watch (lock, logoff).
pub type SharedGrant = Arc<Mutex<DisplayGrant>>;

impl CallFlags {
    /// How many steps this call refused because the target was elevated.
    pub(crate) fn elevated_refusals(&self) -> u64 {
        self.elevated_refusals.load(Ordering::Relaxed)
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

/// What the grant needs to know about the desktop. `OsProbe` asks Windows; tests answer for it.
pub trait WindowProbe: Send + Sync + 'static {
    /// The top-level window (its root owner) under `at`.
    fn window_at(&self, at: ScreenPoint) -> Option<WindowInfo>;
    /// The foreground window, which receives keys.
    fn foreground(&self) -> Option<WindowInfo>;
    /// The monitors now.
    fn displays(&self) -> Vec<DisplayInfo>;

    /// No desktop operations by default, including for fake probes.
    fn candidates(&self) -> Option<Vec<super::spotlight::Candidate>> {
        None
    }
    fn refresh(&self, _id: portos_computer_use::grant::WindowId) -> Option<WindowInfo> {
        None
    }
    fn allow_foreground(&self, _activator: u32) -> bool {
        false
    }
    fn minimized(&self, _window: &WindowInfo) -> bool {
        false
    }
    fn restore(&self, _window: &WindowInfo) -> bool {
        false
    }
    fn focus(&self, _window: &WindowInfo) -> bool {
        false
    }
    fn in_front(&self, target: &WindowInfo) -> bool {
        self.foreground().is_some_and(|w| w.window_id == target.window_id && w.process_id == target.process_id)
    }
    fn open(&self, _grant: &SharedGrant, _query: &str, _permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
        Ok(false)
    }
}

/// The real desktop, through `os`.
#[cfg(windows)]
pub struct OsProbe;

#[cfg(windows)]
impl WindowProbe for OsProbe {
    fn candidates(&self) -> Option<Vec<super::spotlight::Candidate>> {
        crate::os::windows()
    }

    fn refresh(&self, id: portos_computer_use::grant::WindowId) -> Option<WindowInfo> {
        crate::os::window_info(id)
    }

    fn allow_foreground(&self, activator: u32) -> bool {
        crate::os::allow_foreground(activator)
    }

    fn minimized(&self, window: &WindowInfo) -> bool {
        crate::os::minimized(window)
    }

    fn restore(&self, window: &WindowInfo) -> bool {
        crate::os::restore(window)
    }

    fn focus(&self, window: &WindowInfo) -> bool {
        crate::os::focus(window)
    }

    fn in_front(&self, target: &WindowInfo) -> bool {
        crate::os::in_front(target)
    }

    fn open(&self, grant: &SharedGrant, query: &str, permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
        super::spotlight::open(grant, query, permitted)
    }

    fn window_at(&self, at: ScreenPoint) -> Option<WindowInfo> {
        crate::os::window_at(at)
    }

    fn foreground(&self) -> Option<WindowInfo> {
        crate::os::foreground()
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        crate::os::displays()
    }
}

/// The capture lane's maps, with the grant asked before each step.
pub struct GrantedMaps {
    inner: Arc<dyn MapSource>,
    grant: SharedGrant,
    probe: Box<dyn WindowProbe>,
    flags: Arc<CallFlags>,
    /// The display epoch the last command mapped on: a new one means the displays changed.
    epoch: Mutex<Option<CoordEpoch>>,
}

impl GrantedMaps {
    /// `inner` asked for transforms, `grant` (bound to its monitor) for each step, `probe` for
    /// the windows; `flags` say whether the call is paused (a secure desktop).
    #[must_use]
    pub fn new(inner: Arc<dyn MapSource>, grant: SharedGrant, probe: Box<dyn WindowProbe>, flags: Arc<CallFlags>) -> Self {
        Self { inner, grant, probe, flags, epoch: Mutex::new(None) }
    }

    /// Waits out a pause; the reason the call ended meanwhile, or that the granted display is
    /// missing, logged.
    fn go(&self, kind: &str) -> Result<(), &'static str> {
        let go = self.flags.wait_go().and_then(|()| if self.flags.display_missing() { Err(DISPLAY_LOST_END) } else { Ok(()) });
        go.inspect_err(|reason| tracing::info!("skydive grant: a {kind} step was refused: {reason}"))
    }
}

/// A refusal's reason, logged by kind and reason only (an elevated target with its program's file
/// name, which the probe reads from the process, never a path or a title).
fn refused(kind: &str, r: &GrantRefusal, flags: &CallFlags) -> &'static str {
    let reason = r.reason();
    if let GrantRefusal::ElevatedTarget { app_id } = r {
        tracing::info!("skydive grant: a {kind} step was refused: {reason} ({app_id})");
        flags.elevated_refusals.fetch_add(1, Ordering::Relaxed);
    } else {
        tracing::info!("skydive grant: a {kind} step was refused: {reason}");
    }
    reason
}

impl MapSource for GrantedMaps {
    fn spotlight(&self, query: &str, permitted: &dyn Fn() -> bool) -> Result<(), SpotlightError> {
        self.go("spotlight").map_err(|reason| {
            use super::desktop::{SECURE_DESKTOP_END, SUSPENDED_END};
            use crate::session::{CALL_ENDED, DISPLAY_LOST, SECURE_DESKTOP, SUSPENDED};
            let refusal = match reason {
                DISPLAY_LOST_END => DISPLAY_LOST,
                SECURE_DESKTOP_END => SECURE_DESKTOP,
                SUSPENDED_END => SUSPENDED,
                _ => CALL_ENDED,
            };
            super::spotlight::failure(refusal.to_rpc_error())
        })?;
        let active = || permitted() && self.flags.can_act();
        #[cfg(windows)]
        if let Some(front) = self.probe.foreground() {
            self.flags.recent.observe(front.window_id);
        }
        super::spotlight::resolve(self.probe.as_ref(), &self.grant, &self.flags.recent, query, &active).map_err(super::spotlight::failure)
    }

    fn mapper(&self, epoch: CoordEpoch) -> Option<Mapper> {
        let changed = {
            let mut last = lock(&self.epoch);
            let changed = last.is_some_and(|l| l != epoch);
            *last = Some(epoch);
            changed
        };
        if changed {
            let displays = self.probe.displays();
            // Steps are refused while it is missing; the session watch decides whether it is gone.
            self.flags.set_display_missing(!keeps_display(&lock(&self.grant), &displays));
        }
        self.inner.mapper(epoch)
    }

    fn allow_pointer(&self, at: ScreenPx) -> Result<(), &'static str> {
        self.go("pointer")?;
        let p = ScreenPoint { x: at.x, y: at.y };
        // Asked before the lock: the grant is never held over a system call.
        let under = self.probe.window_at(p);
        let grant = lock(&self.grant);
        let checked = under.map_or(Err(GrantRefusal::OutsideGrant), |w| grant.check(p, w));
        checked.map_err(|r| refused("pointer", &r, &self.flags))
    }

    fn allow_keys(&self) -> Result<(), &'static str> {
        self.go("key")?;
        let foreground = self.probe.foreground();
        let grant = lock(&self.grant);
        let checked = foreground.map_or(Err(GrantRefusal::OutsideGrant), |w| grant.check_keys(w));
        checked.map_err(|r| refused("key", &r, &self.flags))
    }
}
