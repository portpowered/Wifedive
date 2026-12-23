//! W12, the physical input monitor: low-level mouse and keyboard hooks on a thread of their own
//! with a message loop (windows plan §5.2, §5.3). The input crate (`portos-skydive-input`) holds
//! what it decides with: the classifier, the chord, the dead zone and the epoch.
//!
//! The hooks skip injected events, including lower-integrity injections. Physical key-downs
//! can be session controls, which bypass the guard and the executor's [`InputEpoch`]. When
//! the droid owns a shortcut, the executor pauses on a potential modifier (see [`Chord`]).
//! Other physical events bump the epoch immediately and the monitor tries to queue a
//! [`PhysicalInput`] according to [`portos_skydive_input::classify`]. A full queue cannot delay the reflex.
//! The callbacks never block and always pass the event to the next hook.
//!
//! Pointer motion passes the [`DeadZone`] first: a motion that does not leave it bumps nothing and
//! queues nothing (counted in [`MonitorStats::deadzone`]); injected mouse events move its anchor.
//!
//! The hooks can miss an event, so the thread reconciles with the OS: it seeds the classifier
//! from `GetAsyncKeyState` when the hooks are installed, and every [`RECONCILE_MS`] it releases
//! anything the classifier holds that the OS says is up ([`Classifier::reconcile`]).
//!
//! The thread runs at `THREAD_PRIORITY_TIME_CRITICAL`. It does microseconds of work per event and
//! otherwise waits, so it cannot starve anyone; but while it runs the user's input waits for it,
//! and Windows silently removes a low-level hook that answers too slowly (`LowLevelHooksTimeout`).
//! The highest priority in the process class keeps a busy machine from making it late. Callbacks
//! that answer later than [`SLOW_MS`] after the event are counted in [`MonitorStats::slow`].

use std::cell::RefCell;
use std::io;
use std::ptr;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Instant;

use windows_sys::Win32::Foundation::{LPARAM, LRESULT, POINT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONEAREST, MonitorFromPoint};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::System::SystemInformation::GetTickCount;
use windows_sys::Win32::System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_TIME_CRITICAL};
use windows_sys::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_LBUTTON, VK_MBUTTON, VK_RBUTTON, VK_XBUTTON1, VK_XBUTTON2};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, GetCursorPos, GetMessageW, GetSystemMetrics, HC_ACTION, KBDLLHOOKSTRUCT, KillTimer, LLKHF_INJECTED,
    LLKHF_LOWER_IL_INJECTED, LLMHF_INJECTED, LLMHF_LOWER_IL_INJECTED, MSG, MSLLHOOKSTRUCT, PM_NOREMOVE, PeekMessageW, PostThreadMessageW,
    SM_SWAPBUTTON, SetTimer, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_KEYDOWN, WM_KEYUP, WM_LBUTTONDOWN,
    WM_LBUTTONUP, WM_MBUTTONDOWN, WM_MBUTTONUP, WM_MOUSEMOVE, WM_QUIT, WM_RBUTTONDOWN, WM_RBUTTONUP, WM_SYSKEYDOWN, WM_SYSKEYUP, WM_TIMER,
    WM_USER, WM_XBUTTONDOWN, WM_XBUTTONUP,
};

use portos_skydive_input::chord::{Chord, shortcut_keys};
use portos_skydive_input::classify::{Button, Classifier, HookEvent, KeyState};
use portos_skydive_input::deadzone::{DEFAULT_DEADZONE_PX, DeadZone, Point};
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput, Scope};
use portos_skydive_input::timing::{AtomicSpread, Spread};

/// How often the hook thread reconciles what the classifier holds with the OS.
pub const RECONCILE_MS: u32 = 250;
/// A callback that answers later than this after its event is counted as slow.
pub const SLOW_MS: u32 = 50;
/// A reconcile waits this long after the last edge the hooks reported: the OS updates its key
/// state only after the hook has answered.
const SETTLE: std::time::Duration = std::time::Duration::from_millis(20);

/// What the hooks have seen, for tests and diagnostics.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MonitorStats {
    /// Events with an injected flag (ours, or another program's): skipped.
    pub injected: u64,
    /// Real events: counted, bumped the epoch, queued.
    pub physical: u64,
    /// Real events whose report did not fit the channel (the epoch was bumped anyway).
    pub dropped: u64,
    /// Real events that are no edge and no motion (a key's auto-repeat): the epoch was bumped,
    /// nothing was queued.
    pub repeats: u64,
    /// Callbacks that answered more than [`SLOW_MS`] after their event: Windows removes a hook
    /// that is too slow, without telling it.
    pub slow: u64,
    /// Ups the hooks missed, sent by a reconcile because the OS said the key or button was up.
    pub reconciled: u64,
    /// Real pointer motion inside the dead zone (jitter, a resting hand, a move with no change):
    /// ignored, so it bumped nothing and queued nothing.
    pub deadzone: u64,
    /// How long each callback's own work took, in microseconds (entry to handing the event on).
    pub callback_us: Spread,
    /// How late each callback started after its event's time stamp, in milliseconds (the
    /// event's `time` against `GetTickCount`, so at the tick's resolution).
    pub late_ms: Spread,
}

#[derive(Debug, Default)]
struct Counters {
    injected: AtomicU64,
    physical: AtomicU64,
    dropped: AtomicU64,
    repeats: AtomicU64,
    slow: AtomicU64,
    reconciled: AtomicU64,
    deadzone: AtomicU64,
    callback_us: AtomicSpread,
    late_ms: AtomicSpread,
}

impl Counters {
    fn snapshot(&self) -> MonitorStats {
        MonitorStats {
            injected: self.injected.load(Ordering::Relaxed),
            physical: self.physical.load(Ordering::Relaxed),
            dropped: self.dropped.load(Ordering::Relaxed),
            repeats: self.repeats.load(Ordering::Relaxed),
            slow: self.slow.load(Ordering::Relaxed),
            reconciled: self.reconciled.load(Ordering::Relaxed),
            deadzone: self.deadzone.load(Ordering::Relaxed),
            callback_us: self.callback_us.snapshot(),
            late_ms: self.late_ms.snapshot(),
        }
    }
}

type Reporter = Box<dyn Fn(PhysicalInput) -> Result<(), TrySendError<PhysicalInput>> + Send>;

struct Ctx {
    epoch: InputEpoch,
    tx: Reporter,
    plain_key: Box<dyn Fn(u8) -> bool + Send>,
    counters: Arc<Counters>,
    classifier: Classifier,
    hotkey: Option<[u8; 2]>,
    start_press: Option<[u32; 2]>,
    chord: Chord,
    /// When the hooks last reported an edge.
    last_edge: Instant,
    /// Which pointer motion is the user's own.
    deadzone: DeadZone,
}

/// Queues an edge or motion; false if it did not fit (or the pump is gone).
fn send(tx: &Reporter, scope: Scope, kind: Kind) -> bool {
    tx(PhysicalInput { scope, kind, at: Instant::now() }).is_ok()
}

/// The OS's key state: `GetAsyncKeyState`, which reads the physical buttons, so a [`Button`] (a
/// logical one, as the hook messages name it) is looked up through the swap setting.
struct OsKeys {
    swapped: bool,
}

impl OsKeys {
    fn now() -> Self {
        // SAFETY: reads a system metric; no pointers.
        Self { swapped: unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0 }
    }
}

fn async_key_down(vk: u8) -> bool {
    // SAFETY: reads the key state; no pointers. The high bit is "down now".
    let state = unsafe { GetAsyncKeyState(i32::from(vk)) };
    state < 0
}

impl KeyState for OsKeys {
    fn key_down(&self, vk: u8) -> bool {
        async_key_down(vk)
    }

    fn button_down(&self, b: Button) -> bool {
        let vk = match (b.0, self.swapped) {
            (0, false) | (1, true) => VK_LBUTTON,
            (1, false) | (0, true) => VK_RBUTTON,
            (2, _) => VK_MBUTTON,
            (3, _) => VK_XBUTTON1,
            (4, _) => VK_XBUTTON2,
            _ => return false,
        };
        u8::try_from(vk).is_ok_and(|vk| self.key_down(vk))
    }
}

/// Holds what the OS holds now (the hooks were just installed).
fn seed() {
    CTX.with(|c| {
        let Ok(mut guard) = c.try_borrow_mut() else { return };
        let Some(ctx) = guard.as_mut() else { return };
        if let Some(at) = cursor() {
            ctx.deadzone.seed(at);
        }
        refresh_dpi(&mut ctx.deadzone);
        let tx = &ctx.tx;
        let os = OsKeys::now();
        if let Some((binding, id)) = ctx.hotkey.zip(ctx.start_press) {
            let press = portos_windows_desktop::CallHotkey::held_press(std::process::id(), binding, id);
            ctx.chord.seed(&os, press, &ctx.epoch);
        }
        ctx.chord.seed_classifier(&os, &mut ctx.classifier, |scope, kind| send(tx, scope, kind));
    });
}

/// Releases what the classifier holds and the OS says is up.
fn reconcile() {
    CTX.with(|c| {
        let Ok(mut guard) = c.try_borrow_mut() else { return };
        let Some(ctx) = guard.as_mut() else { return };
        refresh_dpi(&mut ctx.deadzone);
        if ctx.last_edge.elapsed() < SETTLE {
            return;
        }
        let mut chord = std::mem::take(&mut ctx.chord);
        chord.reconcile(&OsKeys::now(), &ctx.epoch.clone(), |e| physical(ctx, e));
        ctx.chord = chord;
        let tx = &ctx.tx;
        let released = ctx.classifier.reconcile(&OsKeys::now(), |scope, kind| send(tx, scope, kind));
        ctx.counters.reconciled.fetch_add(released, Ordering::Relaxed);
    });
}

/// Where the cursor is now, in physical pixels.
fn cursor() -> Option<Point> {
    let mut p = POINT { x: 0, y: 0 };
    // SAFETY: `p` is a live POINT written only for this call.
    (unsafe { GetCursorPos(&raw mut p) } != 0).then_some(Point::new(p.x, p.y))
}

/// Scales the dead zone to the DPI of the display where the cursor rests (its anchor).
fn refresh_dpi(zone: &mut DeadZone) {
    let Some(at) = zone.anchor() else { return };
    // SAFETY: plain values; the nearest monitor is always returned.
    let monitor = unsafe { MonitorFromPoint(POINT { x: at.x, y: at.y }, MONITOR_DEFAULTTONEAREST) };
    let (mut dpi_x, mut dpi_y) = (0, 0);
    // SAFETY: `monitor` came from MonitorFromPoint just above; both outputs are live u32s.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) } == 0 {
        zone.set_dpi(dpi_x);
    }
}

/// Counts a callback that answered more than [`SLOW_MS`] after its event (`time`, on the tick
/// count). A time stamp ahead of the tick count is not late.
/// Runs a callback's work for an event stamped `time`, recording how late it started and how long
/// it took (two clock reads and a few atomic adds: nothing allocates).
fn timed(time: u32, work: impl FnOnce()) {
    let started = Instant::now();
    // SAFETY: no arguments.
    let late = unsafe { GetTickCount() }.wrapping_sub(time);
    work();
    let took = u64::try_from(started.elapsed().as_micros()).unwrap_or(u64::MAX);
    CTX.with(|c| {
        if let Ok(guard) = c.try_borrow()
            && let Some(ctx) = guard.as_ref()
        {
            ctx.counters.callback_us.record(took);
            // A time stamp ahead of the tick count (or wrapped) is no lateness.
            if late < u32::MAX / 2 {
                ctx.counters.late_ms.record(u64::from(late));
            }
        }
    });
    time_answer(time);
}

fn time_answer(time: u32) {
    // SAFETY: no arguments.
    let late = unsafe { GetTickCount() }.wrapping_sub(time);
    if late > SLOW_MS && late < u32::MAX / 2 {
        CTX.with(|c| {
            if let Ok(guard) = c.try_borrow()
                && let Some(ctx) = guard.as_ref()
            {
                ctx.counters.slow.fetch_add(1, Ordering::Relaxed);
            }
        });
    }
}

thread_local! {
    // Hook procedures are plain functions, so what they need lives on the hook thread.
    static CTX: RefCell<Option<Ctx>> = const { RefCell::new(None) };
}

/// A hook event; `at`, where a mouse event puts the cursor (none for a key).
fn report(event: HookEvent, at: Option<Point>, injected: bool, down: impl Fn(u8) -> bool) {
    // `try_borrow_mut` so a hook entered re-entrantly (it should not be) cannot panic.
    CTX.with(|c| {
        let Ok(mut guard) = c.try_borrow_mut() else { return };
        let Some(ctx) = guard.as_mut() else { return };
        if injected {
            if let Some(at) = at {
                ctx.deadzone.injected(at);
            }
            ctx.counters.injected.fetch_add(1, Ordering::Relaxed);
            return;
        }
        let pointer_motion = event == HookEvent::MouseMove && !ctx.classifier.dragging();
        if let Some(at) = at
            && !ctx.deadzone.real(at, pointer_motion)
        {
            ctx.counters.deadzone.fetch_add(1, Ordering::Relaxed);
            return;
        }
        // A pending shortcut and injected holds are absent from the guard's key set.
        // Windows has applied the earlier modifiers when the Tab callback runs.
        if ctx
            .classifier
            .session_control(event, |vk| ctx.chord.empty() && !portos_skydive_input::classify::modifier_down(down) && (ctx.plain_key)(vk))
        {
            ctx.last_edge = Instant::now();
            return;
        }
        let Some(binding) = ctx.hotkey else {
            return physical(ctx, event);
        };
        let eligible = if matches!(event, HookEvent::KeyDown(vk) if shortcut_keys(binding).contains(&vk)) && !ctx.classifier.holding() {
            // Pause before checking whether the avatar owns the binding.
            ctx.epoch.chord(true);
            portos_windows_desktop::CallHotkey::present(std::process::id(), binding).then_some(binding)
        } else {
            None
        };
        let mut chord = std::mem::take(&mut ctx.chord);
        chord.feed(event, eligible, &ctx.epoch.clone(), |e| physical(ctx, e));
        ctx.chord = chord;
        if matches!(event, HookEvent::KeyDown(_) | HookEvent::KeyUp(_)) {
            ctx.last_edge = Instant::now();
        }
    });
}

fn physical(ctx: &mut Ctx, event: HookEvent) {
    ctx.epoch.bump();
    ctx.counters.physical.fetch_add(1, Ordering::Relaxed);
    let Some((scope, kind)) = ctx.classifier.class(event) else {
        ctx.counters.repeats.fetch_add(1, Ordering::Relaxed);
        return;
    };
    match (ctx.tx)(PhysicalInput { scope, kind, at: Instant::now() }) {
        Ok(()) if kind == Kind::Motion => {}
        Ok(()) => ctx.last_edge = Instant::now(),
        Err(TrySendError::Full(_)) => {
            ctx.counters.dropped.fetch_add(1, Ordering::Relaxed);
            // The core never hears this edge, so the classifier forgets it too.
            ctx.classifier.undo(event);
        }
        Err(TrySendError::Disconnected(_)) => {}
    }
}

/// The event a mouse hook message is. A message the table does not name (a gesture) is `Wheel`:
/// `all` motion.
fn mouse_event(message: u32, info: &MSLLHOOKSTRUCT) -> HookEvent {
    // The X button is the high word of `mouseData`: 1 for X1, 2 for X2.
    let x = Button(if info.mouseData >> 16 == 2 { 4 } else { 3 });
    match message {
        WM_MOUSEMOVE => HookEvent::MouseMove,
        WM_LBUTTONDOWN => HookEvent::ButtonDown(Button(0)),
        WM_LBUTTONUP => HookEvent::ButtonUp(Button(0)),
        WM_RBUTTONDOWN => HookEvent::ButtonDown(Button(1)),
        WM_RBUTTONUP => HookEvent::ButtonUp(Button(1)),
        WM_MBUTTONDOWN => HookEvent::ButtonDown(Button(2)),
        WM_MBUTTONUP => HookEvent::ButtonUp(Button(2)),
        WM_XBUTTONDOWN => HookEvent::ButtonDown(x),
        WM_XBUTTONUP => HookEvent::ButtonUp(x),
        _ => HookEvent::Wheel,
    }
}

/// The event a keyboard hook message is (the hook sends only these four).
fn key_event(message: u32, info: &KBDLLHOOKSTRUCT) -> Option<HookEvent> {
    let vk = u8::try_from(info.vkCode).ok()?;
    match message {
        WM_KEYDOWN | WM_SYSKEYDOWN => Some(HookEvent::KeyDown(vk)),
        WM_KEYUP | WM_SYSKEYUP => Some(HookEvent::KeyUp(vk)),
        _ => None,
    }
}

/// The hook message in `wparam`; a value that is no message is 0 (no event).
fn message(wparam: WPARAM) -> u32 {
    u32::try_from(wparam).unwrap_or(0)
}

/// The hook edge of an injected event, for the executor's step stamps.
fn edge(event: HookEvent) -> portos_skydive_input::timing::HookEdge {
    match event {
        HookEvent::ButtonDown(_) | HookEvent::KeyDown(_) => portos_skydive_input::timing::HookEdge::Down,
        HookEvent::ButtonUp(_) | HookEvent::KeyUp(_) => portos_skydive_input::timing::HookEdge::Up,
        HookEvent::MouseMove | HookEvent::Wheel => portos_skydive_input::timing::HookEdge::Other,
    }
}

unsafe extern "system" fn mouse_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() && lparam != 0 {
        let entered = Instant::now();
        // SAFETY: for WH_MOUSE_LL with HC_ACTION, `lparam` points to an MSLLHOOKSTRUCT that stays
        // valid for the duration of this call.
        let info = unsafe { &*(lparam as *const MSLLHOOKSTRUCT) };
        let injected = info.flags & (LLMHF_INJECTED | LLMHF_LOWER_IL_INJECTED) != 0;
        let event = mouse_event(message(wparam), info);
        timed(info.time, || report(event, Some(Point::new(info.pt.x, info.pt.y)), injected, async_key_down));
        if injected {
            portos_skydive_input::timing::hook_saw(edge(event), entered, Instant::now());
        }
    }
    // SAFETY: passes the hook arguments on unchanged; the hook handle may be null.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

unsafe extern "system" fn keyboard_proc(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION.cast_signed() && lparam != 0 {
        let entered = Instant::now();
        // SAFETY: for WH_KEYBOARD_LL with HC_ACTION, `lparam` points to a KBDLLHOOKSTRUCT that
        // stays valid for the duration of this call.
        let info = unsafe { &*(lparam as *const KBDLLHOOKSTRUCT) };
        let injected = info.flags & (LLKHF_INJECTED | LLKHF_LOWER_IL_INJECTED) != 0;
        let event = key_event(message(wparam), info);
        timed(info.time, || {
            if let Some(event) = event {
                report(event, None, injected, async_key_down);
            }
        });
        if let Some(event) = event.filter(|_| injected) {
            portos_skydive_input::timing::hook_saw(edge(event), entered, Instant::now());
        }
    }
    // SAFETY: passes the hook arguments on unchanged; the hook handle may be null.
    unsafe { CallNextHookEx(ptr::null_mut(), code, wparam, lparam) }
}

/// The running monitor. Dropping it (or [`Monitor::shutdown`]) removes the hooks and ends the
/// thread.
pub struct Monitor {
    thread_id: u32,
    counters: Arc<Counters>,
    join: Option<JoinHandle<()>>,
}

impl Monitor {
    /// Installs both hooks on a new thread. Real input bumps `epoch` and is queued on `tx`.
    /// Fails if Windows refuses either hook.
    pub fn start(epoch: InputEpoch, tx: SyncSender<PhysicalInput>) -> io::Result<Self> {
        Self::start_reporting(epoch, move |p| tx.try_send(p))
    }

    /// Starts the monitor with a reporter that must never block the Windows hook.
    /// Fails if Windows refuses the hooks or their thread.
    pub fn start_reporting(
        epoch: InputEpoch,
        report: impl Fn(PhysicalInput) -> Result<(), TrySendError<PhysicalInput>> + Send + 'static,
    ) -> io::Result<Self> {
        Self::with_hotkey(epoch, report, None, None)
    }

    /// As above, recognizing session controls only while the avatar owns the chord.
    pub fn with_hotkey(
        epoch: InputEpoch,
        report: impl Fn(PhysicalInput) -> Result<(), TrySendError<PhysicalInput>> + Send + 'static,
        hotkey: Option<[u8; 2]>,
        start_press: Option<[u32; 2]>,
    ) -> io::Result<Self> {
        Self::with_controls(epoch, report, hotkey, start_press, |_| false, DEFAULT_DEADZONE_PX)
    }

    /// As above, with a nonblocking callback for unmodified physical key-downs (return true for a
    /// session control instead of a guard event) and the pointer dead zone's radius in logical
    /// pixels (0: every motion counts).
    pub fn with_controls(
        epoch: InputEpoch,
        report: impl Fn(PhysicalInput) -> Result<(), TrySendError<PhysicalInput>> + Send + 'static,
        hotkey: Option<[u8; 2]>,
        start_press: Option<[u32; 2]>,
        plain_key: impl Fn(u8) -> bool + Send + 'static,
        deadzone_px: u32,
    ) -> io::Result<Self> {
        let tx = Box::new(report);
        let counters = Arc::new(Counters::default());
        let ctx = Ctx {
            plain_key: Box::new(plain_key),
            hotkey,
            start_press,
            chord: Chord::default(),
            epoch,
            tx,
            counters: Arc::clone(&counters),
            classifier: Classifier::new(),
            last_edge: Instant::now(),
            deadzone: DeadZone::new(deadzone_px, portos_skydive_media::BASE_DPI),
        };
        let (ready_tx, ready_rx) = sync_channel::<io::Result<u32>>(1);
        let join = std::thread::Builder::new().name("skydive-hooks".to_owned()).spawn(move || hook_thread(ctx, &ready_tx))?;
        match ready_rx.recv() {
            Ok(Ok(thread_id)) => Ok(Self { thread_id, counters, join: Some(join) }),
            Ok(Err(e)) => {
                let _ = join.join();
                Err(e)
            }
            Err(_) => {
                let _ = join.join();
                Err(io::Error::other("the hook thread ended before it was ready"))
            }
        }
    }

    #[must_use]
    pub fn stats(&self) -> MonitorStats {
        self.counters.snapshot()
    }

    /// Reads [`Self::stats`] from anywhere, for as long as the reader is kept (after the
    /// monitor has stopped, the last counts).
    pub fn stats_reader(&self) -> impl Fn() -> MonitorStats + Send + Sync + 'static {
        let counters = Arc::clone(&self.counters);
        move || counters.snapshot()
    }

    /// Removes the hooks and waits for the thread.
    pub fn shutdown(mut self) {
        self.stop();
    }

    fn stop(&mut self) {
        if let Some(join) = self.join.take() {
            // SAFETY: posts a message to a thread ID; if the thread has gone the call fails.
            unsafe { PostThreadMessageW(self.thread_id, WM_QUIT, 0, 0) };
            let _ = join.join();
        }
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        self.stop();
    }
}

fn hook_thread(ctx: Ctx, ready: &SyncSender<io::Result<u32>>) {
    CTX.with(|c| *c.borrow_mut() = Some(ctx));
    // Create this thread's message queue before anyone can post to it.
    let mut msg = MSG { hwnd: ptr::null_mut(), message: 0, wParam: 0, lParam: 0, time: 0, pt: POINT { x: 0, y: 0 } };
    // SAFETY: `msg` is a live MSG written only for this call; a null window means this thread.
    unsafe { PeekMessageW(&raw mut msg, ptr::null_mut(), WM_USER, WM_USER, PM_NOREMOVE) };
    // SAFETY: no arguments; the pseudo-handle of this thread.
    let this = unsafe { GetCurrentThread() };
    // SAFETY: `this` is a live thread handle; a failure leaves the normal priority.
    unsafe { SetThreadPriority(this, THREAD_PRIORITY_TIME_CRITICAL) };
    // SAFETY: a null name asks for this executable's module handle.
    let module = unsafe { GetModuleHandleW(ptr::null()) };
    // SAFETY: `mouse_proc` has the HOOKPROC signature and lives for the whole program; a
    // low-level hook runs on this thread, which pumps messages below.
    let mouse_hook = unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse_proc), module, 0) };
    if mouse_hook.is_null() {
        let _ = ready.send(Err(io::Error::last_os_error()));
        return;
    }
    // SAFETY: as above for `keyboard_proc`.
    let keyboard_hook = unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard_proc), module, 0) };
    if keyboard_hook.is_null() {
        let err = io::Error::last_os_error();
        // SAFETY: `mouse_hook` was returned by SetWindowsHookExW just above and is unhooked once.
        unsafe { UnhookWindowsHookEx(mouse_hook) };
        let _ = ready.send(Err(err));
        return;
    }
    seed();
    // SAFETY: a thread timer (no window, no callback): WM_TIMER comes to this thread's queue.
    let timer = unsafe { SetTimer(ptr::null_mut(), 0, RECONCILE_MS, None) };
    // SAFETY: no arguments.
    let thread_id = unsafe { GetCurrentThreadId() };
    let _ = ready.send(Ok(thread_id));
    loop {
        // SAFETY: `msg` is a live MSG written only for this call. 0 is WM_QUIT, -1 an error.
        let got = unsafe { GetMessageW(&raw mut msg, ptr::null_mut(), 0, 0) };
        if got <= 0 {
            break;
        }
        if msg.message == WM_TIMER && msg.hwnd.is_null() {
            reconcile();
        }
    }
    if timer != 0 {
        // SAFETY: `timer` was returned by SetTimer above on this thread and is killed once.
        unsafe { KillTimer(ptr::null_mut(), timer) };
    }
    // SAFETY: each handle was returned by SetWindowsHookExW above and is unhooked once.
    unsafe { UnhookWindowsHookEx(keyboard_hook) };
    // SAFETY: as above.
    unsafe { UnhookWindowsHookEx(mouse_hook) };
    CTX.with(|c| *c.borrow_mut() = None);
}

#[cfg(test)]
mod tests;
