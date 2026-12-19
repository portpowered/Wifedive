//! The hooks edge (wire Task 17): the physical input monitor's reports become the core's
//! `InputKind::Physical` on the hooks ring, where the Guard turns them into `interrupted` results and
//! NACKs. The only place that names both the input crate's `PhysicalInput` and the core's.
//!
//! The reflex does not wait for the loop: the monitor bumps the executor's [`InputEpoch`] itself,
//! so a command stops at its next step whatever the loop is doing. The edge reports what the hooks
//! saw, except that plain Tab while the review is visible goes directly to Review. That press
//! never reaches the reflex or Guard. Windows still delivers it to the foreground application.
//!
//! Motion coalesces per scope beside the hooks ring (`rings::motion_scope`). A key or button edge
//! consumes a slot in the edge queue. If that queue fills, its reserved slot reports the failure
//! because the core must know what the user holds.

use std::io;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::TrySendError;
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Instant;

use portos_skydive_core::input::{FullRing, InputKind, PhysicalInput as CoreInput, PhysicalKind, Scope as CoreScope};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::time::MonoTime;
use portos_skydive_input::classify::{Classifier, HookEvent};
use portos_skydive_input::deadzone::{DEFAULT_DEADZONE_PX, DeadZone, Point};
use portos_skydive_input::edge::{InputEpoch, Kind, PhysicalInput, Scope};

use super::input::InstantMap;
use crate::rings::{InRing, SendError};

const VK_TAB: u8 = 0x09;

const fn scope(s: Scope) -> CoreScope {
    match s {
        Scope::Pointer => CoreScope::Pointer,
        Scope::Keyboard => CoreScope::Keyboard,
        Scope::All => CoreScope::All,
    }
}

const fn kind(k: Kind) -> PhysicalKind {
    match k {
        Kind::Motion => PhysicalKind::Motion,
        Kind::Down => PhysicalKind::Down,
        Kind::Up => PhysicalKind::Up,
    }
}

/// The hooks' report as the core's input, its time on the session's clock.
#[must_use]
pub fn to_core(p: PhysicalInput, map: &InstantMap) -> CoreInput {
    CoreInput { scope: scope(p.scope), kind: kind(p.kind), at: map.at(p.at) }
}

/// What a hook source counted (the monitor's counters; zero for a source that has none).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct SourceStats {
    /// Real events: each bumped the epoch.
    pub physical: u64,
    /// Events with an injected flag (ours, or another program's): skipped.
    pub injected: u64,
    /// Real edges whose report did not fit the hooks queue.
    pub dropped: u64,
    /// Real events that were no edge and no motion (a key's auto-repeat): nothing was queued.
    pub repeats: u64,
    /// Callbacks that answered late enough that Windows may have removed the hook.
    pub slow: u64,
    /// Ups the hooks missed, released because the OS said the key or button was up.
    pub reconciled: u64,
    /// Real pointer motion inside the dead zone (jitter, a resting hand): ignored, not input.
    pub deadzone: u64,
    /// Our hook callbacks' own work, in microseconds.
    pub callback_us: portos_skydive_input::timing::Spread,
    /// How late our hook callbacks started after their events, in milliseconds.
    pub late_ms: portos_skydive_input::timing::Spread,
}

/// Reads a source's counts from any thread, during the call and after it.
pub type StatsReader = Arc<dyn Fn() -> SourceStats + Send + Sync>;

/// A running source of real input: the hooks, or a test's fake.
pub trait HookSource: Send {
    fn stats(&self) -> SourceStats {
        SourceStats::default()
    }

    /// A reader of [`Self::stats`] that outlives the source (the session's status keeps one).
    fn reader(&self) -> StatsReader {
        Arc::new(SourceStats::default)
    }

    /// Stops reporting and drops its end of the channel; joins its thread. Never on the loop thread.
    fn shutdown(self: Box<Self>);
}

/// A source of real input the session can start: the low-level hooks ([`WindowsHooks`]), none
/// ([`NoHooks`]), or a test's fake ([`FakeHooks`]).
pub trait HookStart: Send {
    /// Wifedive's confirmed shortcut press that opened this call.
    fn start_press(&mut self, _press: [u32; 2]) {}

    /// Physical input bumps the executor's `epoch` and reports edges and motion on `tx`
    /// without blocking. Review controls bypass the epoch and Guard. Only the initial
    /// plain Tab down queues a continuation for the painted generation.
    ///
    /// # Errors
    /// The OS refused the hooks or their thread.
    fn start(self: Box<Self>, epoch: InputEpoch, tx: HookReports) -> io::Result<Box<dyn HookSource>>;
}

/// No source: nothing reports real input (a session without a desktop to guard).
#[derive(Debug, Default, Clone, Copy)]
pub struct NoHooks;

struct Nothing;

impl HookSource for Nothing {
    fn shutdown(self: Box<Self>) {}
}

impl HookStart for NoHooks {
    fn start(self: Box<Self>, _epoch: InputEpoch, _tx: HookReports) -> io::Result<Box<dyn HookSource>> {
        Ok(Box::new(Nothing))
    }
}

/// The low-level mouse and keyboard hooks (`WH_MOUSE_LL`, `WH_KEYBOARD_LL`) on their own thread.
#[cfg(windows)]
#[derive(Debug, Clone, Copy)]
pub struct WindowsHooks {
    pub hotkey: Option<[u8; 2]>,
    pub start_press: Option<[u32; 2]>,
    /// The pointer dead zone's radius in logical pixels (`pointer_deadzone_px`); 0: off.
    pub pointer_deadzone_px: u32,
}

#[cfg(windows)]
impl Default for WindowsHooks {
    fn default() -> Self {
        Self { hotkey: None, start_press: None, pointer_deadzone_px: DEFAULT_DEADZONE_PX }
    }
}

#[cfg(windows)]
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

#[cfg(windows)]
impl HookSource for portos_skydive_input::Monitor {
    fn stats(&self) -> SourceStats {
        source_stats(&portos_skydive_input::Monitor::stats(self))
    }

    fn reader(&self) -> StatsReader {
        let read = self.stats_reader();
        Arc::new(move || source_stats(&read()))
    }

    fn shutdown(self: Box<Self>) {
        portos_skydive_input::Monitor::shutdown(*self);
    }
}

#[cfg(windows)]
impl HookStart for WindowsHooks {
    fn start_press(&mut self, press: [u32; 2]) {
        self.start_press = Some(press);
    }

    fn start(self: Box<Self>, epoch: InputEpoch, tx: HookReports) -> io::Result<Box<dyn HookSource>> {
        let controls = tx.clone();
        Ok(Box::new(portos_skydive_input::Monitor::with_controls(
            epoch,
            move |p| tx.try_send(p),
            self.hotkey,
            self.start_press,
            move |vk| controls.plain_key(vk),
            self.pointer_deadzone_px,
        )?))
    }
}

struct FakeMonitor {
    epoch: InputEpoch,
    tx: HookReports,
    classifier: Classifier,
    deadzone: DeadZone,
    ignored: Arc<AtomicU64>,
}

type FakeEnd = Arc<Mutex<Option<FakeMonitor>>>;

/// A test's source of real input: what it [`FakePhysical::send`]s is reported as the hooks
/// report it, the epoch bumped first.
pub struct FakeHooks {
    end: FakeEnd,
    deadzone: DeadZone,
    ignored: Arc<AtomicU64>,
}

/// The test's end of [`FakeHooks`].
#[derive(Clone)]
pub struct FakePhysical {
    end: FakeEnd,
}

impl FakeHooks {
    /// A fake whose dead zone is the default radius at 96 dpi.
    #[must_use]
    pub fn new() -> (Self, FakePhysical) {
        Self::with_deadzone(DeadZone::new(DEFAULT_DEADZONE_PX, portos_skydive_media::BASE_DPI))
    }

    /// A fake whose positioned motion ([`FakePhysical::event_at`]) passes `deadzone`, as the
    /// monitor's does.
    #[must_use]
    pub fn with_deadzone(deadzone: DeadZone) -> (Self, FakePhysical) {
        let end = FakeEnd::default();
        (Self { end: Arc::clone(&end), deadzone, ignored: Arc::default() }, FakePhysical { end })
    }
}

impl Default for FakeHooks {
    fn default() -> Self {
        Self::new().0
    }
}

impl FakePhysical {
    /// Reports `p` as a hook would: bumps the epoch, then queues it without blocking. False when
    /// the source is not running or the channel is full.
    pub fn send(&self, p: PhysicalInput) -> bool {
        let end = self.end.lock().unwrap_or_else(PoisonError::into_inner);
        end.as_ref().is_some_and(|m| {
            m.epoch.bump();
            m.tx.try_send(p).is_ok()
        })
    }

    /// Feed a non-injected event through the same session controls and classifier as Windows.
    #[must_use]
    pub fn event(&self, event: HookEvent) -> bool {
        self.event_at(event, None)
    }

    /// As [`Self::event`], with the cursor at `at` for a mouse event: pointer motion passes the
    /// dead zone first, as the monitor's does (a motion it ignores is taken, and reports nothing).
    pub fn event_at(&self, event: HookEvent, at: Option<Point>) -> bool {
        let mut end = self.end.lock().unwrap_or_else(PoisonError::into_inner);
        end.as_mut().is_some_and(|m| {
            if m.classifier.session_control(event, |vk| m.tx.plain_key(vk)) {
                return true;
            }
            let pointer_motion = event == HookEvent::MouseMove && !m.classifier.dragging();
            if let Some(at) = at
                && !m.deadzone.real(at, pointer_motion)
            {
                m.ignored.fetch_add(1, Ordering::Relaxed);
                return true;
            }
            m.epoch.bump();
            let Some((scope, kind)) = m.classifier.class(event) else { return true };
            if m.tx.try_send(PhysicalInput { scope, kind, at: Instant::now() }).is_err() {
                m.classifier.undo(event);
                return false;
            }
            true
        })
    }

    /// Our own injected mouse event put the cursor at `at`: it moves the dead zone's anchor and is
    /// never input. False when the source is not running.
    pub fn injected(&self, at: Point) -> bool {
        let mut end = self.end.lock().unwrap_or_else(PoisonError::into_inner);
        end.as_mut().is_some_and(|m| {
            m.deadzone.injected(at);
            true
        })
    }

    /// Whether the source is running (started and not yet shut down).
    #[must_use]
    pub fn is_running(&self) -> bool {
        self.end.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }
}

struct FakeSource(FakeEnd, Arc<AtomicU64>);

impl HookSource for FakeSource {
    fn stats(&self) -> SourceStats {
        SourceStats { deadzone: self.1.load(Ordering::Relaxed), ..SourceStats::default() }
    }

    fn reader(&self) -> StatsReader {
        let ignored = Arc::clone(&self.1);
        Arc::new(move || SourceStats { deadzone: ignored.load(Ordering::Relaxed), ..SourceStats::default() })
    }

    fn shutdown(self: Box<Self>) {
        self.0.lock().unwrap_or_else(PoisonError::into_inner).take();
    }
}

impl HookStart for FakeHooks {
    fn start(self: Box<Self>, epoch: InputEpoch, tx: HookReports) -> io::Result<Box<dyn HookSource>> {
        let ignored = Arc::clone(&self.ignored);
        let monitor = FakeMonitor { epoch, tx, classifier: Classifier::new(), deadzone: self.deadzone, ignored: Arc::clone(&ignored) };
        *self.end.lock().unwrap_or_else(PoisonError::into_inner) = Some(monitor);
        Ok(Box::new(FakeSource(self.end, ignored)))
    }
}

/// One nonblocking destination for the OS and fake hooks. Motion uses only the coalescing slots.
#[derive(Clone)]
pub struct HookReports {
    ring: InRing<InputKind>,
    map: InstantMap,
    forwarded: Arc<AtomicU64>,
    edge_overflow: Arc<AtomicBool>,
    painted_review: Arc<AtomicU64>,
}

impl HookReports {
    fn plain_key(&self, vk: u8) -> bool {
        let painted = self.painted_review.load(Ordering::Acquire);
        if vk != VK_TAB || painted == 0 {
            return false;
        }
        // A full ring uses the same reserved failure report as any other discrete edge.
        let _ = self.report(self.map.at(Instant::now()), InputKind::ReviewContinue(painted));
        true
    }

    /// Reports the event, or returns it on a full edge queue or a closed loop.
    ///
    /// # Errors
    /// The hook ring is full or the loop stopped.
    pub fn try_send(&self, event: PhysicalInput) -> Result<(), TrySendError<PhysicalInput>> {
        let p = to_core(event, &self.map);
        self.report(p.at, InputKind::Physical(p)).map_err(|error| match error {
            TrySendError::Disconnected(()) => TrySendError::Disconnected(event),
            TrySendError::Full(()) => TrySendError::Full(event),
        })
    }

    fn report(&self, at: MonoTime, input: InputKind) -> Result<(), TrySendError<()>> {
        match self.ring.send_at(at, input) {
            Ok(()) => {
                self.forwarded.fetch_add(1, Ordering::Release);
                Ok(())
            }
            Err(SendError::Disconnected(_)) => Err(TrySendError::Disconnected(())),
            Err(SendError::Full(dropped)) => {
                if crate::rings::motion_scope(&dropped).is_none() && !self.edge_overflow.swap(true, Ordering::Relaxed) {
                    let overflow = Overflow::full(OverflowSource::HookReports, self.ring.capacity());
                    let _ = self.ring.send_last(InputKind::RingFull(FullRing::Hooks, overflow));
                }
                Err(TrySendError::Full(()))
            }
        }
    }
}

/// The running source. Dropping it stops and joins its hook thread.
pub struct HookLane {
    source: Option<Box<dyn HookSource>>,
    forwarded: Arc<AtomicU64>,
}

impl HookLane {
    /// Starts hooks on the executor's epoch and reports on the session's clock.
    ///
    /// # Errors
    /// The OS refused to start the hooks or their thread.
    pub fn spawn(start: Box<dyn HookStart>, epoch: InputEpoch, ring: InRing<InputKind>, map: InstantMap) -> io::Result<Self> {
        Self::with_review(start, epoch, ring, map, Arc::default())
    }

    pub(crate) fn with_review(
        start: Box<dyn HookStart>,
        epoch: InputEpoch,
        ring: InRing<InputKind>,
        map: InstantMap,
        painted_review: Arc<AtomicU64>,
    ) -> io::Result<Self> {
        let forwarded = Arc::new(AtomicU64::new(0));
        let reports = HookReports { ring, map, forwarded: Arc::clone(&forwarded), edge_overflow: Arc::default(), painted_review };
        Ok(Self { source: Some(start.start(epoch, reports)?), forwarded })
    }

    /// What the source counted.
    #[must_use]
    pub fn stats(&self) -> SourceStats {
        self.source.as_ref().map_or_default(|s| s.stats())
    }

    /// A reader of [`Self::stats`] that outlives the lane.
    #[must_use]
    pub fn stats_reader(&self) -> StatsReader {
        self.source.as_ref().map_or_else(|| -> StatsReader { Arc::new(SourceStats::default) }, |s| s.reader())
    }

    /// Reports handed to the hooks ring (including coalesced motion).
    #[must_use]
    pub fn forwarded(&self) -> u64 {
        self.forwarded.load(Ordering::Acquire)
    }

    /// The session ended: stops the source and joins its thread.
    pub fn end(self) {}
}

impl Drop for HookLane {
    fn drop(&mut self) {
        if let Some(s) = self.source.take() {
            s.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use std::time::{Duration, Instant};

    use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};

    use super::*;
    use crate::edge::{LoopClock, ManualClock};
    use crate::rings::{Policy, RingRx, Stamped, motion_scope};

    /// A hooks lane on a fake source into a hooks ring of `cap` items.
    fn lane(cap: usize) -> (HookLane, FakePhysical, InRing<InputKind>, RingRx<InputKind>, Instant) {
        review_lane(cap, InputEpoch::new(), Arc::default())
    }

    fn review_lane(
        cap: usize,
        epoch: InputEpoch,
        showing: Arc<AtomicU64>,
    ) -> (HookLane, FakePhysical, InRing<InputKind>, RingRx<InputKind>, Instant) {
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(MonoTime(0), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }));
        let (ring, rx) = InRing::new(cap, 1, Policy::Coalesce { key: motion_scope, keys: 3 }, clock);
        let (hooks, phys) = FakeHooks::new();
        let t = Instant::now();
        let lane = HookLane::with_review(Box::new(hooks), epoch, ring.clone(), InstantMap::new(t, MonoTime(0)), showing).unwrap();
        (lane, phys, ring, rx, t)
    }

    #[test]
    fn tab_during_paint_reports_only_the_last_presented_generation() {
        use crate::edge::overlay::FakeOverlay;
        use portos_skydive_overlay::BitmapFont;
        use portos_skydive_overlay::window::{Overlay, Rect};
        let rect = Rect { left: 0, top: 0, width: 480, height: 240 };
        let mut overlay = Overlay::new(FakeOverlay::default(), BitmapFont, rect).unwrap();
        let epoch = InputEpoch::new();
        let (_lane, phys, _ring, mut rx, _) = review_lane(4, epoch.clone(), overlay.painted_review());
        let end = Duration::from_secs(5);
        overlay.show_review(3, "First", None, Duration::ZERO, end, || true).unwrap();
        let press = || {
            assert!(phys.event(HookEvent::KeyDown(VK_TAB)));
            assert!(phys.event(HookEvent::KeyUp(VK_TAB)));
        };
        // Pause synchronously at the first validity check, before the offscreen upload.
        let pending = std::cell::Cell::new(true);
        overlay
            .show_review(4, "Replacement", None, Duration::ZERO, end, || {
                if pending.replace(false) {
                    press();
                }
                true
            })
            .unwrap();
        press();
        assert_eq!(rx.try_next().map(|s| s.item), Some(InputKind::ReviewContinue(3)));
        assert_eq!(rx.try_next().map(|s| s.item), Some(InputKind::ReviewContinue(4)));
        assert!(rx.try_next().is_none());
        assert_eq!(epoch.get(), 0);
    }

    #[test]
    fn only_a_fresh_plain_tab_on_a_visible_card_bypasses_the_reflex() {
        use HookEvent::{KeyDown, KeyUp};
        let showing = Arc::new(AtomicU64::new(0));
        let epoch = InputEpoch::new();
        let (_lane, phys, _ring, mut rx, _) = review_lane(8, epoch.clone(), showing.clone());
        assert!(phys.event(KeyDown(VK_TAB)));
        showing.store(7, Ordering::Release);
        assert!(phys.event(KeyDown(VK_TAB))); // a repeat of a pre-card Tab
        assert!(phys.event(KeyUp(VK_TAB)));
        let down = (CoreScope::Keyboard, PhysicalKind::Down);
        let up = (CoreScope::Keyboard, PhysicalKind::Up);
        assert_eq!(kinds(&mut rx), [down, up]);
        for (_, sides) in portos_skydive_input::chord::SHORTCUT_MODIFIERS {
            for modifier in sides {
                for event in [KeyDown(modifier), KeyDown(VK_TAB), KeyUp(VK_TAB), KeyUp(modifier)] {
                    assert!(phys.event(event));
                }
                assert_eq!(kinds(&mut rx), [down, down, up, up]);
            }
        }
        let before = epoch.get();
        assert!(phys.event(KeyDown(VK_TAB)));
        showing.store(0, Ordering::Release);
        assert!(phys.event(KeyDown(VK_TAB)));
        assert!(phys.event(KeyUp(VK_TAB)));
        assert_eq!(epoch.get(), before);
        assert_eq!(rx.try_next().map(|s| s.item), Some(InputKind::ReviewContinue(7)));
        assert!(rx.try_next().is_none());
        showing.store(7, Ordering::Release);
        let button = portos_skydive_input::classify::Button(0);
        for event in [KeyDown(b'A'), KeyUp(b'A'), HookEvent::ButtonDown(button), HookEvent::ButtonUp(button)] {
            assert!(phys.event(event));
        }
        assert_eq!(kinds(&mut rx), [down, up, (CoreScope::All, PhysicalKind::Down), (CoreScope::All, PhysicalKind::Up)]);
        assert_eq!(epoch.get(), before + 4);
    }

    fn kinds(rx: &mut RingRx<InputKind>) -> Vec<(CoreScope, PhysicalKind)> {
        std::iter::from_fn(|| rx.try_next())
            .map(|Stamped { item, .. }| match item {
                InputKind::Physical(p) => (p.scope, p.kind),
                other => panic!("not physical: {other:?}"),
            })
            .collect()
    }

    #[test]
    fn motion_uses_no_edge_slots_and_preserves_first_and_latest() {
        let (lane, phys, _ring, mut rx, t) = lane(2);
        for n in 0..5_000 {
            assert!(phys.send(PhysicalInput { scope: Scope::Pointer, kind: Kind::Motion, at: t + Duration::from_millis(n) }));
        }
        assert_eq!(rx.queued(), 0);
        for kind in [Kind::Down, Kind::Up] {
            assert!(phys.send(PhysicalInput { scope: Scope::Keyboard, kind, at: t }));
        }
        assert_eq!(
            kinds(&mut rx),
            [
                (CoreScope::Keyboard, PhysicalKind::Down),
                (CoreScope::Keyboard, PhysicalKind::Up),
                (CoreScope::Pointer, PhysicalKind::Motion),
                (CoreScope::Pointer, PhysicalKind::Motion)
            ]
        );
        assert_eq!(rx.stats().dropped, 4_998);
        assert_eq!(lane.forwarded(), 5_002);
    }

    #[test]
    fn a_true_edge_overflow_reaches_the_loop_through_the_reserve_once() {
        let (lane, phys, _ring, mut rx, t) = lane(2);
        let edge = PhysicalInput { scope: Scope::Keyboard, kind: Kind::Down, at: t };
        assert!(phys.send(edge));
        assert!(phys.send(edge));
        assert!(!phys.send(edge));
        assert!(!phys.send(edge));
        let overflow = Overflow::full(OverflowSource::HookReports, 2);
        assert!(rx.try_next().is_some());
        assert!(rx.try_next().is_some());
        assert_eq!(rx.try_next().map(|s| s.item), Some(InputKind::RingFull(FullRing::Hooks, overflow)));
        assert!(rx.try_next().is_none());
        drop(rx);
        assert!(!phys.send(edge));
        lane.end();
        assert!(!phys.is_running());
    }

    #[test]
    fn every_class_converts() {
        let t = Instant::now();
        let map = InstantMap::new(t, MonoTime(5_000));
        let p = |scope, kind| to_core(PhysicalInput { scope, kind, at: t + Duration::from_nanos(7) }, &map);
        assert_eq!(
            p(Scope::Pointer, Kind::Motion),
            CoreInput { scope: CoreScope::Pointer, kind: PhysicalKind::Motion, at: MonoTime(5_007) }
        );
        assert_eq!(p(Scope::Keyboard, Kind::Down).scope, CoreScope::Keyboard);
        assert_eq!(p(Scope::All, Kind::Up), CoreInput { scope: CoreScope::All, kind: PhysicalKind::Up, at: MonoTime(5_007) });
    }
}
