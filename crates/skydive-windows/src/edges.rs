//! The Windows implementations of the session engine's edge traits: the low-level input hooks
//! ([`WindowsHooks`], a [`HookStart`]), the session watch ([`OsDesktop`], a [`DesktopStart`]) and
//! the display grant's window probe ([`OsProbe`], a [`WindowProbe`]). The Wifedive worker's deps
//! build them for a call to the real server; the engine knows only the traits.

use std::io;
use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_computer_use::grant::{DisplayInfo, ScreenPoint, WindowInfo};
use portos_jsonrpc::RpcError;
use portos_skydive_input::deadzone::DEFAULT_DEADZONE_PX;
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_session::edge::desktop::{
    CallFlags, DESKTOP_POLL, DesktopCtx, DesktopGuard, DesktopLane, DesktopNotice, DesktopStart, THREAD_NAME, power_notice, wts_notice,
};
use portos_skydive_session::edge::grant::{SharedGrant, WindowProbe};
use portos_skydive_session::edge::hooks::{HookReports, HookSource, HookStart, SourceStats, StatsReader};
use portos_skydive_session::edge::spotlight;

use crate::os::{self, NoticeThread, OsNotice};

/// The low-level mouse and keyboard hooks (`WH_MOUSE_LL`, `WH_KEYBOARD_LL`) on their own thread.
#[derive(Debug, Clone, Copy)]
pub struct WindowsHooks {
    pub hotkey: Option<[u8; 2]>,
    pub start_press: Option<[u32; 2]>,
    /// The pointer dead zone's radius in logical pixels (`pointer_deadzone_px`); 0: off.
    pub pointer_deadzone_px: u32,
}

impl Default for WindowsHooks {
    fn default() -> Self {
        Self { hotkey: None, start_press: None, pointer_deadzone_px: DEFAULT_DEADZONE_PX }
    }
}

const fn source_stats(s: &portos_skydive_input::MonitorStats) -> SourceStats {
    SourceStats {
        physical: s.physical,
        injected: s.injected,
        dropped: s.dropped,
        repeats: s.repeats,
        slow: s.slow,
        reconciled: s.reconciled,
        deadzone: s.deadzone,
        callback_us: s.callback_us,
        late_ms: s.late_ms,
    }
}

/// The running hooks ([`portos_skydive_input::Monitor`]) as the engine's [`HookSource`].
struct Hooks(portos_skydive_input::Monitor);

impl HookSource for Hooks {
    fn stats(&self) -> SourceStats {
        source_stats(&self.0.stats())
    }

    fn reader(&self) -> StatsReader {
        let read = self.0.stats_reader();
        Arc::new(move || source_stats(&read()))
    }

    fn shutdown(self: Box<Self>) {
        self.0.shutdown();
    }
}

impl HookStart for WindowsHooks {
    fn start_press(&mut self, press: [u32; 2]) {
        self.start_press = Some(press);
    }

    fn start(self: Box<Self>, epoch: InputEpoch, tx: HookReports) -> io::Result<Box<dyn HookSource>> {
        let controls = tx.clone();
        Ok(Box::new(Hooks(portos_skydive_input::Monitor::with_controls(
            epoch,
            move |p| tx.try_send(p),
            self.hotkey,
            self.start_press,
            move |vk| controls.plain_key(vk),
            self.pointer_deadzone_px,
        )?)))
    }
}

/// The real desktop's watch: session and sleep notifications and the secure-desktop poll, on
/// [`THREAD_NAME`]. `flags` are the ones the call's [`GrantedMaps`](portos_skydive_session::edge::grant::GrantedMaps) read.
pub struct OsDesktop {
    pub flags: Arc<CallFlags>,
    pub grant: SharedGrant,
    /// `secure_desktop_wait_ms`.
    pub secure_wait: Duration,
}

impl DesktopStart for OsDesktop {
    fn start(self: Box<Self>, ctx: DesktopCtx) -> io::Result<DesktopLane> {
        let mut guard = DesktopGuard::new(ctx, Arc::clone(&self.flags), Some(self.grant)).with_secure_wait(self.secure_wait);
        let flags = Arc::clone(&self.flags);
        let on = move |n: OsNotice| match n {
            OsNotice::Session(code) => {
                if let Some(n) = wts_notice(code) {
                    guard.on(n);
                }
            }
            OsNotice::Power(code) => {
                if let Some(n) = power_notice(code) {
                    guard.on(n);
                }
            }
            OsNotice::Tick { secure } => {
                guard.on(DesktopNotice::Secure { secure, at: Instant::now() });
                if !secure && let Some(id) = os::foreground_id() {
                    flags.recent.observe(id);
                }
                // Message-only windows get no WM_DISPLAYCHANGE: the displays are read each poll.
                guard.on_displays(os::displays());
            }
        };
        let thread = NoticeThread::spawn(THREAD_NAME, DESKTOP_POLL, Box::new(on))?;
        Ok(DesktopLane::watching(self.flags, Box::new(thread)))
    }
}

/// The display grant's window probe: the real desktop, through `os`.
pub struct OsProbe;

impl WindowProbe for OsProbe {
    fn candidates(&self) -> Option<Vec<spotlight::Candidate>> {
        os::windows()
    }

    fn refresh(&self, id: portos_computer_use::grant::WindowId) -> Option<WindowInfo> {
        os::window_info(id)
    }

    fn allow_foreground(&self, activator: u32) -> bool {
        os::allow_foreground(activator)
    }

    fn minimized(&self, window: &WindowInfo) -> bool {
        os::minimized(window)
    }

    fn restore(&self, window: &WindowInfo) -> bool {
        os::restore(window)
    }

    fn focus(&self, window: &WindowInfo) -> bool {
        os::focus(window)
    }

    fn in_front(&self, target: &WindowInfo) -> bool {
        os::in_front(target)
    }

    fn open(&self, grant: &SharedGrant, query: &str, permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
        open_application(grant, query, permitted)
    }

    fn window_at(&self, at: ScreenPoint) -> Option<WindowInfo> {
        os::window_at(at)
    }

    fn foreground(&self) -> Option<WindowInfo> {
        os::foreground()
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        os::displays()
    }
}

/// Opens the application `query` names through the computer-use engine's native backend, on the
/// grant's display; the engine's `DisplayGrant::open_application` decides whether it may.
fn open_application(grant: &SharedGrant, query: &str, permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
    use portos_computer_use::{DisplayGrant, LocalBackend};
    let backend = LocalBackend::named("native").ok_or_else(spotlight::unavailable)?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().map_err(|_| spotlight::unavailable())?;
    let result = runtime.block_on(DisplayGrant::open_application(grant, &backend, query, permitted));
    // A blocked shell operation already has the backend's timeout. Do not wait
    // indefinitely for a timed-out blocking task during executor shutdown.
    runtime.shutdown_background();
    result
}
