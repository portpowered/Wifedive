//! The session watch (wire Task 19, release table and CX C5): what happens to a call when the
//! desktop it acts on goes away.
//!
//! - Screen lock, user switch (console or remote disconnect), logoff: the grant ends, everything
//!   held is released at once, and the call ends (`UserStop` through the UI ring).
//! - The computer going to sleep (`PBT_APMSUSPEND`, wave 3 Task 46): the same as a lock, with reason
//!   `SKYDIVE_SUSPENDED` and no card (the user did it). The ups reach the desktop before the notice
//!   returns, so before the machine stops ([`SUSPEND_RELEASE_WAIT`] at most), and before the
//!   `UserStop` that closes the call. Nothing reconnects on resume: the next Talk starts a new call.
//! - A secure desktop (a UAC prompt, the sign-in screen): held input is released and the call is
//!   paused (`paused` in its status). The next desktop step waits on the executor's thread (never
//!   the loop's: [`CallFlags::wait_go`]) until the user's desktop comes back, then goes on. After
//!   the instance's `secure_desktop_wait_ms` ([`SECURE_WAIT`] by default) the call ends with reason
//!   `SECURE_DESKTOP` and the waiting step fails.
//! - The granted display goes away (unplugged, or the display set changed without it): held input
//!   is released and the call ends with reason `DISPLAY_GRANT_REQUIRED` (the droid's Choose a
//!   screen card) at the second look in a row without it. The watch reads the displays at each
//!   poll; the maps also look at a new display epoch. Steps are refused while it is missing.
//!
//! [`DesktopGuard`] decides (it is pure, tests drive it with their own times); the notices come
//! from `os::NoticeThread` (a message-only window and a timer on `skydive-desktop`), or from a test.

use std::io;
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_computer_use::DisplayGrant;
use portos_computer_use::grant::{DisplayInfo, GrantDecision, GrantRefusal, SessionEvent};

use super::UiIn;
use super::grant::SharedGrant;
use super::input::ReleaseHandle;
use super::overlay::Revocation;
use crate::rings::{InRing, SendError};

/// How long a secure desktop may hold the call before it ends (CX C5), unless the instance's
/// `secure_desktop_wait_ms` says otherwise.
pub const SECURE_WAIT: Duration = Duration::from_secs(30);
/// How often the watch looks whether the input desktop is still the user's.
pub const DESKTOP_POLL: Duration = Duration::from_millis(250);
/// The watch's thread.
pub const THREAD_NAME: &str = "skydive-desktop";

/// `WM_WTSSESSION_CHANGE` codes (`WinUser.h`).
const WTS_CONSOLE_DISCONNECT: u32 = 2;
const WTS_REMOTE_DISCONNECT: u32 = 4;
const WTS_SESSION_LOGOFF: u32 = 6;
const WTS_SESSION_LOCK: u32 = 7;
/// The `WM_POWERBROADCAST` code of the computer going to sleep (`PBT_APMSUSPEND`, `WinUser.h`).
const PBT_APMSUSPEND: u32 = 4;

/// The end reason of a call the computer's sleep ended: no card, the user did it.
pub const SUSPENDED_END: &str = "SKYDIVE_SUSPENDED";
/// How long the sleep notice waits for the executor's ups: Windows gives a `PBT_APMSUSPEND`
/// handler about 2 s before it sleeps anyway.
pub const SUSPEND_RELEASE_WAIT: Duration = Duration::from_secs(1);
/// Maximum wait for the overlay thread to clear and hide its window after revocation.
pub(super) const OVERLAY_HIDE_WAIT: Duration = Duration::from_millis(250);

/// The end reason of a call a secure desktop held for the secure-desktop wait.
pub const SECURE_DESKTOP_END: &str = "SECURE_DESKTOP";
/// The end reason of a call whose granted display went away.
pub const DISPLAY_LOST_END: &str = "DISPLAY_GRANT_REQUIRED";
/// Looks in a row without the granted display that end the call.
pub const DISPLAY_MISSES: u8 = 2;

/// Whether `grant` keeps its monitor among `displays`, asked of a copy: the grant itself ends only
/// when the watch decides the display is gone.
#[must_use]
pub fn keeps_display(grant: &DisplayGrant, displays: &[DisplayInfo]) -> bool {
    matches!(grant.clone().bind(displays), Ok(_) | Err(GrantRefusal::NoGrant))
}

/// Why a waiting step fails when the call is over for a reason of the user's (a lock, End call).
pub const CALL_OVER: &str = "SKYDIVE_CALL_ENDED";

/// What a call's status reads from the watch, and what a step paused by a secure desktop waits on.
#[derive(Debug, Default)]
pub struct CallFlags {
    pub(super) recent: super::spotlight::Recent,
    state: Mutex<FlagState>,
    changed: Condvar,
    pub(super) elevated_refusals: std::sync::atomic::AtomicU64,
}

#[derive(Debug, Default)]
struct FlagState {
    paused: bool,
    /// The watch ended the call for a reason of its own.
    end: Option<&'static str>,
    /// The call is over (or ending): nothing waits any more.
    closed: bool,
    /// The granted display was not among the displays at the last look (the watch's or the maps'):
    /// steps are refused until it is back, and the watch ends the call at its second miss in a row.
    display_missing: bool,
    /// Steps waiting on the pause now.
    waiting: usize,
}

impl CallFlags {
    fn state(&self) -> MutexGuard<'_, FlagState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn set(&self, f: impl FnOnce(&mut FlagState)) {
        f(&mut self.state());
        self.changed.notify_all();
    }

    /// A secure desktop is up: the call waits.
    #[must_use]
    pub fn paused(&self) -> bool {
        self.state().paused
    }

    /// Recheck during a bounded foreground wait without waiting out a secure desktop.
    pub(super) fn can_act(&self) -> bool {
        let s = self.state();
        !s.paused && !s.closed && s.end.is_none() && !s.display_missing
    }

    /// Why the watch ended the call, if it did by a reason of its own: [`SECURE_DESKTOP_END`],
    /// [`DISPLAY_LOST_END`] or [`SUSPENDED_END`].
    #[must_use]
    pub fn end_reason(&self) -> Option<&'static str> {
        self.state().end
    }

    /// How many steps are waiting on the pause now (0 or 1: there is one executor).
    #[must_use]
    pub fn waiting(&self) -> usize {
        self.state().waiting
    }

    /// Whether the granted display was missing at the last look.
    #[must_use]
    pub fn display_missing(&self) -> bool {
        self.state().display_missing
    }

    /// The maps' look at a new display epoch: whether the granted display is missing.
    pub fn set_display_missing(&self, missing: bool) {
        self.set(|s| s.display_missing = missing);
    }

    /// The call is over: a waiting step stops waiting and fails.
    pub fn close(&self) {
        self.set(|s| (s.closed, s.paused) = (true, false));
    }

    /// Waits while the call is paused, on the executor's thread. `Ok` at once when it is not, or
    /// once the user's desktop is back; the reason when the call ended meanwhile.
    ///
    /// # Errors
    /// The call's end reason ([`SECURE_DESKTOP_END`], [`DISPLAY_LOST_END`], [`SUSPENDED_END`]) or
    /// [`CALL_OVER`].
    pub fn wait_go(&self) -> Result<(), &'static str> {
        let mut s = self.state();
        loop {
            if let Some(reason) = s.end {
                return Err(reason);
            }
            if s.closed {
                return Err(CALL_OVER);
            }
            if !s.paused {
                return Ok(());
            }
            s.waiting += 1;
            s = self.changed.wait(s).unwrap_or_else(PoisonError::into_inner);
            s.waiting -= 1;
        }
    }
}

/// What the desktop did.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DesktopNotice {
    Lock,
    Logoff,
    /// Another user took the console, or a remote session was disconnected.
    Disconnect,
    /// The computer is going to sleep.
    Suspend,
    /// Whether the input desktop is someone else's (a secure desktop), as seen at `at`.
    Secure {
        secure: bool,
        at: Instant,
    },
}

/// The notice for a `WM_WTSSESSION_CHANGE` code; codes that change nothing are `None`.
#[must_use]
pub const fn wts_notice(code: u32) -> Option<DesktopNotice> {
    match code {
        WTS_SESSION_LOCK => Some(DesktopNotice::Lock),
        WTS_SESSION_LOGOFF => Some(DesktopNotice::Logoff),
        WTS_CONSOLE_DISCONNECT | WTS_REMOTE_DISCONNECT => Some(DesktopNotice::Disconnect),
        _ => None,
    }
}

/// The notice for a `WM_POWERBROADCAST` code: only the computer going to sleep. A resume
/// (`PBT_APMRESUMESUSPEND`, `PBT_APMRESUMEAUTOMATIC`) changes nothing: the call ended at the
/// sleep, and nothing reconnects (plan Open question 16).
#[must_use]
pub const fn power_notice(code: u32) -> Option<DesktopNotice> {
    if code == PBT_APMSUSPEND { Some(DesktopNotice::Suspend) } else { None }
}

/// What the watch acts on.
pub struct DesktopCtx {
    /// Ink surface to clear when this watch ends the grant.
    pub overlay: Option<Revocation>,
    /// The executor's release handle.
    pub release: ReleaseHandle,
    /// The UI ring: the watch ends the call with `UserStop`.
    pub ui: InRing<UiIn>,
}

/// Decides what each notice does to the call.
pub struct DesktopGuard {
    ctx: DesktopCtx,
    flags: Arc<CallFlags>,
    grant: Option<SharedGrant>,
    /// How long a secure desktop may hold the call: [`SECURE_WAIT`] unless set.
    secure_wait: Duration,
    secure_since: Option<Instant>,
    /// Looks in a row that missed the granted display.
    misses: u8,
    /// `UserStop` is due but the UI ring was full: sent again with the next notice.
    stop_due: bool,
    ended: bool,
}

impl DesktopGuard {
    #[must_use]
    pub fn new(ctx: DesktopCtx, flags: Arc<CallFlags>, grant: Option<SharedGrant>) -> Self {
        Self { ctx, flags, grant, secure_wait: SECURE_WAIT, secure_since: None, misses: 0, stop_due: false, ended: false }
    }

    /// The same, ending a call a secure desktop holds for `wait` (`secure_desktop_wait_ms`).
    #[must_use]
    pub const fn with_secure_wait(mut self, wait: Duration) -> Self {
        self.secure_wait = wait;
        self
    }

    /// Acts on `n`.
    pub fn on(&mut self, n: DesktopNotice) {
        if self.stop_due {
            self.stop();
        }
        if self.ended {
            return;
        }
        match n {
            DesktopNotice::Lock | DesktopNotice::Logoff | DesktopNotice::Disconnect | DesktopNotice::Suspend => self.end_session(n),
            DesktopNotice::Secure { secure: true, at } => match self.secure_since {
                None => {
                    self.secure_since = Some(at);
                    self.ctx.release.release_all();
                    // A call already over (its watch being dropped) never pauses again.
                    self.flags.set(|s| s.paused = !s.closed && s.end.is_none());
                    tracing::info!("skydive: a secure desktop is up; the call waits");
                }
                Some(since) if at.saturating_duration_since(since) >= self.secure_wait => {
                    tracing::info!("skydive: the secure desktop stayed up {} ms; the call ends", self.secure_wait.as_millis());
                    self.end_with(SECURE_DESKTOP_END);
                }
                Some(_) => {}
            },
            DesktopNotice::Secure { secure: false, .. } => {
                if self.secure_since.take().is_some() {
                    // The pointer may have moved on the secure desktop, unseen by the hooks: the
                    // step that waited ends `Interrupted` (it checked an old point), and the core
                    // sends the next one under freshness and the quiet periods.
                    self.ctx.release.release_all();
                    self.flags.set(|s| s.paused = false);
                    tracing::info!("skydive: the user's desktop is back; the call goes on");
                }
            }
        }
    }

    /// Lock, logoff, a switch or sleep: the grant ends, held input goes now, and the call ends.
    fn end_session(&mut self, n: DesktopNotice) {
        let deadline = self.revoke_overlay();
        if n == DesktopNotice::Suspend {
            // The machine may stop once this returns: the ups go first, then the `UserStop`.
            if !self.ctx.release.release_now(SUSPEND_RELEASE_WAIT) {
                tracing::warn!("skydive: the computer is going to sleep before held input was confirmed released");
            }
        } else {
            self.ctx.release.release_all();
        }
        // Sleep ends the grant as a lock does.
        let event = if n == DesktopNotice::Logoff { SessionEvent::Logoff } else { SessionEvent::Lock };
        if let Some(grant) = &self.grant {
            let _ = grant.lock().unwrap_or_else(std::sync::PoisonError::into_inner).on_session_event(event);
        }
        if n == DesktopNotice::Suspend {
            self.flags.set(|s| (s.end, s.closed, s.paused) = (Some(SUSPENDED_END), true, false));
        } else {
            self.flags.close();
        }
        self.ended = true;
        self.wait_overlay(deadline);
        tracing::info!("skydive: the session was {}; held input released, the call ends", label(n));
        self.stop();
    }

    /// The displays now (the watch's poll, or a test). Without the granted one, steps are refused;
    /// [`DISPLAY_MISSES`] looks in a row without it end the call (one is a flicker: a mode change,
    /// a driver reset).
    pub fn on_displays(&mut self, displays: Vec<DisplayInfo>) {
        if self.stop_due {
            self.stop();
        }
        let Some(grant) = self.grant.clone().filter(|_| !self.ended) else { return };
        let mut grant = grant.lock().unwrap_or_else(PoisonError::into_inner);
        let missing = !keeps_display(&grant, &displays);
        self.flags.set_display_missing(missing);
        if !missing {
            self.misses = 0;
            return;
        }
        self.misses = self.misses.saturating_add(1);
        if self.misses < DISPLAY_MISSES {
            tracing::info!("skydive: the granted display is missing; steps wait for the next look");
            return;
        }
        if let GrantDecision::End(_) = grant.on_session_event(SessionEvent::DisplaysChanged(displays)) {
            drop(grant);
            self.end_with(DISPLAY_LOST_END);
        }
    }

    /// The watch ends the call for `reason`: held input goes now, a waiting step fails with it.
    fn end_with(&mut self, reason: &'static str) {
        let deadline = self.revoke_overlay();
        self.ctx.release.release_all();
        self.flags.set(|s| (s.end, s.paused) = (Some(reason), false));
        self.ended = true;
        self.wait_overlay(deadline);
        if reason == DISPLAY_LOST_END {
            tracing::info!("skydive: the granted display went away; held input released, the call ends");
        }
        self.stop();
    }

    fn revoke_overlay(&self) -> Instant {
        let deadline = Instant::now() + OVERLAY_HIDE_WAIT;
        if let Some(overlay) = &self.ctx.overlay {
            overlay.signal();
        }
        deadline
    }

    fn wait_overlay(&self, deadline: Instant) {
        if let Some(overlay) = &self.ctx.overlay {
            overlay.wait_hidden(deadline);
        }
    }

    fn stop(&mut self) {
        self.stop_due = matches!(self.ctx.ui.send(UiIn::Stop), Err(SendError::Full(_)));
    }
}

const fn label(n: DesktopNotice) -> &'static str {
    match n {
        DesktopNotice::Lock => "locked",
        DesktopNotice::Logoff => "logged off",
        DesktopNotice::Disconnect => "switched away",
        DesktopNotice::Suspend => "going to sleep",
        DesktopNotice::Secure { .. } => "on a secure desktop",
    }
}

/// A running watch. Dropping it wakes a step waiting on a pause (the call is over), then ends and
/// joins its thread.
pub struct DesktopLane {
    flags: Arc<CallFlags>,
    _watch: Option<Box<dyn Send>>,
}

impl Drop for DesktopLane {
    fn drop(&mut self) {
        self.flags.close();
    }
}

impl DesktopLane {
    /// A lane with no thread: nothing watches, the flags stay clear.
    #[must_use]
    pub fn idle() -> Self {
        Self { flags: Arc::default(), _watch: None }
    }

    /// The flags a call's status reads.
    #[must_use]
    pub fn flags(&self) -> Arc<CallFlags> {
        Arc::clone(&self.flags)
    }
}

/// A session watch the session can start, beside the input lane.
pub trait DesktopStart: Send {
    /// Starts the watch on `ctx`.
    ///
    /// # Errors
    /// The OS refused the thread, its window or the registration.
    fn start(self: Box<Self>, ctx: DesktopCtx) -> io::Result<DesktopLane>;
}

/// No watch: a call to a test server (the CLI tests), whose input goes to a fake desktop.
pub struct NoDesktop;

impl DesktopStart for NoDesktop {
    fn start(self: Box<Self>, _ctx: DesktopCtx) -> io::Result<DesktopLane> {
        Ok(DesktopLane::idle())
    }
}

/// The real desktop's watch: session and sleep notifications and the secure-desktop poll, on
/// [`THREAD_NAME`]. `flags` are the ones the call's [`super::grant::GrantedMaps`] read.
#[cfg(windows)]
pub struct OsDesktop {
    pub flags: Arc<CallFlags>,
    pub grant: SharedGrant,
    /// `secure_desktop_wait_ms`.
    pub secure_wait: Duration,
}

#[cfg(windows)]
impl DesktopStart for OsDesktop {
    fn start(self: Box<Self>, ctx: DesktopCtx) -> io::Result<DesktopLane> {
        use crate::os::{NoticeThread, OsNotice};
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
                if !secure && let Some(id) = crate::os::foreground_id() {
                    flags.recent.observe(id);
                }
                // Message-only windows get no WM_DISPLAYCHANGE: the displays are read each poll.
                guard.on_displays(crate::os::displays());
            }
        };
        let thread = NoticeThread::spawn(THREAD_NAME, DESKTOP_POLL, Box::new(on))?;
        Ok(DesktopLane { flags: self.flags, _watch: Some(Box::new(thread)) })
    }
}

/// What a test feeds a [`ScriptedDesktop`]'s watch.
#[cfg(any(test, feature = "test-util"))]
enum Fed {
    Notice(DesktopNotice),
    Displays(Vec<DisplayInfo>),
    End,
}

/// A watch a test feeds: each notice it sends reaches a real [`DesktopGuard`] on [`THREAD_NAME`].
#[cfg(any(test, feature = "test-util"))]
pub struct ScriptedDesktop {
    rx: std::sync::mpsc::Receiver<Fed>,
    tx: std::sync::mpsc::Sender<Fed>,
    flags: Arc<CallFlags>,
    grant: Option<SharedGrant>,
}

/// Sends notices to a [`ScriptedDesktop`]'s watch.
#[cfg(any(test, feature = "test-util"))]
#[derive(Clone)]
pub struct DesktopFeed(std::sync::mpsc::Sender<Fed>);

#[cfg(any(test, feature = "test-util"))]
impl DesktopFeed {
    pub fn send(&self, n: DesktopNotice) {
        let _ = self.0.send(Fed::Notice(n));
    }

    /// The displays now, as the real watch reads them at each poll.
    pub fn displays(&self, d: Vec<DisplayInfo>) {
        let _ = self.0.send(Fed::Displays(d));
    }
}

#[cfg(any(test, feature = "test-util"))]
impl ScriptedDesktop {
    /// A watch with flags of its own and no grant.
    #[must_use]
    pub fn new() -> (Self, DesktopFeed) {
        Self::with(Arc::default(), None)
    }

    /// A watch on `flags` and `grant`, the ones a call's `GrantedMaps` read, as `OsDesktop` is.
    #[must_use]
    pub fn with(flags: Arc<CallFlags>, grant: Option<SharedGrant>) -> (Self, DesktopFeed) {
        let (tx, rx) = std::sync::mpsc::channel();
        (Self { rx, tx: tx.clone(), flags, grant }, DesktopFeed(tx))
    }
}

/// The scripted watch's thread: ended and joined when dropped.
#[cfg(any(test, feature = "test-util"))]
struct ScriptedThread {
    tx: std::sync::mpsc::Sender<Fed>,
    join: Option<std::thread::JoinHandle<()>>,
}

#[cfg(any(test, feature = "test-util"))]
impl Drop for ScriptedThread {
    fn drop(&mut self) {
        let _ = self.tx.send(Fed::End);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
impl DesktopStart for ScriptedDesktop {
    fn start(self: Box<Self>, ctx: DesktopCtx) -> io::Result<DesktopLane> {
        let Self { rx, tx, flags, grant } = *self;
        let mut guard = DesktopGuard::new(ctx, Arc::clone(&flags), grant);
        let join = std::thread::Builder::new().name(THREAD_NAME.into()).spawn(move || {
            loop {
                match rx.recv() {
                    Ok(Fed::Notice(n)) => guard.on(n),
                    Ok(Fed::Displays(d)) => guard.on_displays(d),
                    Ok(Fed::End) | Err(_) => break,
                }
            }
        })?;
        Ok(DesktopLane { flags, _watch: Some(Box::new(ScriptedThread { tx, join: Some(join) })) })
    }
}

#[cfg(test)]
mod tests {
    use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};

    use super::*;
    use crate::edge::{LoopClock, ManualClock};
    use crate::rings::Policy;

    #[test]
    fn a_set_secure_wait_ends_the_call_when_it_runs_out() {
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(0), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }));
        let (ui, _rx) = InRing::new(4, 0, Policy::Fail, clock);
        let flags = Arc::new(CallFlags::default());
        let wait = Duration::from_secs(2);
        let mut guard = DesktopGuard::new(DesktopCtx { release: ReleaseHandle::default(), ui, overlay: None }, Arc::clone(&flags), None)
            .with_secure_wait(wait);
        let t0 = Instant::now();
        guard.on(DesktopNotice::Secure { secure: true, at: t0 });
        assert!(flags.paused(), "a secure desktop pauses the call");
        guard.on(DesktopNotice::Secure { secure: true, at: t0 + Duration::from_millis(1_999) });
        assert_eq!(flags.end_reason(), None, "not before the set wait");
        guard.on(DesktopNotice::Secure { secure: true, at: t0 + wait });
        assert_eq!(flags.end_reason(), Some(SECURE_DESKTOP_END), "the set wait, not the default 30 s");
    }
}
