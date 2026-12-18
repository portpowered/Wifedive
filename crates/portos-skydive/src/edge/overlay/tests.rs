#![allow(clippy::unwrap_used)]

use std::io;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::time::{Duration, Instant};

use portos_skydive_core::bounded::BumpArena;
use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, IdStr};
use portos_skydive_core::time::{ClockMap, MonoTime, NtpMs};
use portos_skydive_core::wire::types::{Command, Ink, Points, ResultStatus};
use portos_skydive_input::coords::{DisplayRect, Mapper, Picture};
use portos_skydive_input::edge::CoordEpoch;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::{Overlay, Rect, WindowSurface, WindowTeardown};
use portos_skydive_overlay::{BitmapFont, Glyphs, Mask, Rgba};

use crate::edge::desktop::{CallFlags, DesktopCtx, DesktopGuard, DesktopNotice, SUSPENDED_END, ScriptedDesktop};
use crate::edge::input::ReleaseHandle;
use crate::edge::{ManualClock, MediaCtx, MediaStart};
use crate::rings::{Policy, RingRx};

use super::*;

const WAIT: Duration = Duration::from_secs(5);
const RECT: Rect = Rect { left: 0, top: 0, width: 100, height: 80 };
const NEXT: Rect = Rect { left: -240, top: 20, width: 200, height: 160 };

#[derive(Debug, PartialEq, Eq)]
enum Event {
    Update(Rect, bool),
    Visible(bool),
    Destroyed,
}

struct Gate {
    entered: SyncSender<()>,
    resume: Receiver<()>,
}

impl Gate {
    fn block(self) {
        self.entered.try_send(()).unwrap();
        // A dropped test sender releases the presenter during unwinding too.
        let _ = self.resume.recv_timeout(WAIT);
    }
}

fn gate() -> (Gate, Receiver<()>, SyncSender<()>) {
    let (entered, blocked) = sync_channel(1);
    let (resume, rx) = sync_channel(1);
    (Gate { entered, resume: rx }, blocked, resume)
}

struct Surface {
    visible: AtomicBool,
    destroyed: AtomicBool,
}

struct Window {
    events: SyncSender<Event>,
    surface: Arc<Surface>,
    gate: Option<(usize, Gate)>,
    updates: usize,
}

fn window(gate: Option<(usize, Gate)>) -> (Window, Arc<Surface>, Receiver<Event>) {
    let (events, seen) = sync_channel(32);
    let surface = Arc::new(Surface { visible: AtomicBool::new(false), destroyed: AtomicBool::new(false) });
    (Window { events, surface: surface.clone(), gate, updates: 0 }, surface, seen)
}

impl WindowSurface for Window {
    fn hwnd(&self) -> usize {
        1
    }

    fn update(&mut self, rect: Rect, pixels: &Rgba, valid: &dyn Fn() -> bool) -> io::Result<()> {
        let ink = pixels.data().iter().any(|&b| b != 0);
        if !valid() {
            return Err(io::ErrorKind::Interrupted.into());
        }
        if ink {
            self.updates += 1;
            if self.gate.as_ref().is_some_and(|(when, _)| *when == self.updates)
                && let Some((_, gate)) = self.gate.take()
            {
                gate.block();
            }
        }
        if self.surface.destroyed.load(Ordering::Acquire) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.events.try_send(Event::Update(rect, ink)).unwrap();
        Ok(())
    }

    fn set_visible(&mut self, visible: bool) -> io::Result<()> {
        if self.surface.destroyed.load(Ordering::Acquire) {
            return Err(io::ErrorKind::BrokenPipe.into());
        }
        self.surface.visible.store(visible, Ordering::Release);
        self.events.try_send(Event::Visible(visible)).unwrap();
        Ok(())
    }

    fn teardown(&self) -> WindowTeardown {
        let surface = self.surface.clone();
        let events = self.events.clone();
        Arc::new(move |_| {
            surface.destroyed.store(true, Ordering::Release);
            surface.visible.store(false, Ordering::Release);
            events.try_send(Event::Destroyed).unwrap();
            true
        })
    }

    fn cursor_position(&self) -> Option<(i32, i32)> {
        None
    }
}

fn mapper(rect: Rect, epoch: u32) -> Mapper {
    let display = DisplayRect::new(rect.left, rect.top, rect.width, rect.height, 96);
    let base = Mapper::new(display).unwrap();
    let letterbox =
        |picture| portos_skydive_media::geom::Letterbox { epoch: portos_skydive_media::Epoch(epoch), ..*base.letterbox(picture) };
    Mapper::from_letterboxes(display, letterbox(Picture::Context), letterbox(Picture::Inspect)).unwrap()
}

fn draw(sink: &mut dyn EffectSink, epoch: u32) -> Result<(), Refused> {
    send_ink(sink, epoch, "pen", "ink")
}

fn send_ink(sink: &mut dyn EffectSink, epoch: u32, tool: &str, id: &str) -> Result<(), Refused> {
    send_colored_ink(sink, epoch, tool, id, None)
}

fn send_colored_ink(sink: &mut dyn EffectSink, epoch: u32, tool: &str, id: &str, color: Option<&str>) -> Result<(), Refused> {
    let mut arena = BumpArena::<128>::new();
    let raw: Vec<_> = [[20.0_f32, 20.0], [40.0, 40.0]].iter().flat_map(|p| p.iter().copied().flat_map(f32::to_le_bytes)).collect();
    let cmd = Command::Ink(Ink {
        tool: Some(arena.alloc_str(tool).unwrap()),
        points: Points(arena.alloc(&raw).unwrap()),
        gesture: None,
        color: color.map(|c| arena.alloc_str(c).unwrap()),
        style: portos_skydive_core::wire::types::InkStyle::default(),
        text: Some(arena.alloc_str("ink").unwrap()),
    });
    let effect = Effect::Execute { id: IdStr::new(id).unwrap(), cmd, epoch: Epoch(epoch) };
    let result = sink.send(Emitted::Effect { effect, arena: arena.read() });
    arena.reset();
    result
}

fn clock() -> Arc<dyn LoopClock> {
    Arc::new(ManualClock::new(MonoTime(0), ClockMap { mono0: MonoTime(0), ntp0: NtpMs(0) }))
}

fn wait_for(events: &Receiver<Event>, expected: Event) {
    let deadline = Instant::now() + WAIT;
    loop {
        let event = events.recv_timeout(deadline.saturating_duration_since(Instant::now())).unwrap();
        if event == expected {
            return;
        }
    }
}

#[test]
fn transparent_pen_strokes_are_presented_but_do_not_count_as_ink() {
    let (window, _, seen) = window(None);
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane = OverlayThread::spawn(maps, |rect| rect == RECT, move || Overlay::new(window, BitmapFont, RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    for (color, expected) in [(Some("#ff000000"), 0), (None, 0), (Some("red"), 1), (Some("#f000"), 1)] {
        send_colored_ink(sink.as_mut(), 0, "pen", "ink", color).unwrap();
        assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Succeeded));
        let last = seen.try_iter().filter(|e| matches!(e, Event::Update(..))).last();
        assert_eq!(last, Some(Event::Update(RECT, expected > 0)));
        assert_eq!(lane.ink_drawn.load(Ordering::Relaxed), expected);
    }
}

#[test]
fn invalidation_without_a_mapper_hides_then_waits_for_granted_geometry() {
    let (window, _, seen) = window(None);
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane =
        OverlayThread::spawn(maps.clone(), |rect| rect == RECT || rect == NEXT, move || Overlay::new(window, BitmapFont, RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    draw(sink.as_mut(), 0).unwrap();
    wait_for(&seen, Event::Visible(true));
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Succeeded));
    assert_eq!(lane.ink_drawn.load(Ordering::Relaxed), 1);

    maps.retire_before(CoordEpoch(1));
    assert!(matches!(maps.current(), Some((CoordEpoch(1), None))));
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), Event::Visible(false));

    maps.set(mapper(RECT, 0)); // A late old transform cannot revive the retired epoch.
    assert!(matches!(maps.current(), Some((CoordEpoch(1), None))));
    draw(sink.as_mut(), 0).unwrap();
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Failed && r.code == Some(FAIL)));
    let wrong = Rect { left: 240, ..NEXT };
    maps.set(mapper(wrong, 1));
    draw(sink.as_mut(), 1).unwrap();
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Failed && r.code == Some(FAIL)));
    assert!(seen.try_recv().is_err());
    assert_eq!(lane.ink_drawn.load(Ordering::Relaxed), 1, "failed draws leave the count alone");
    maps.set(mapper(NEXT, 1));
    // The new display stays empty until a command for its epoch arrives.
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), Event::Visible(false));
    assert_eq!(seen.recv_timeout(WAIT).unwrap(), Event::Update(NEXT, false));
}

#[test]
fn invalidation_clears_the_scene_before_a_replacement_mapper_arrives() {
    let (window, _, _seen) = window(None);
    let overlay = Overlay::new(window, BitmapFont, RECT).unwrap();
    let mut presenter = paint::Presenter::new(overlay);
    let maps = EpochMaps::new();
    maps.set(mapper(RECT, 0));
    let (producer, queue) = queue::channel().unwrap();
    let (reports, _rx) = InRing::new(4, 1, Policy::Fail, clock());
    let mut sink = producer.sink(reports, clock());
    draw(sink.as_mut(), 0).unwrap();
    let work = queue.take().unwrap();
    presenter.paint(&maps, &|_| true, &work, Duration::ZERO, || true).unwrap();
    assert!(!presenter.overlay().scene().is_empty());

    maps.retire_before(CoordEpoch(1));
    presenter.poll(&maps, &|_| true, Duration::ZERO, || true);
    assert!(matches!(maps.current(), Some((CoordEpoch(1), None))));
    assert!(presenter.overlay().scene().is_empty());
}

#[test]
fn lock_and_suspend_publish_all_failures_before_acknowledging() {
    for notice in [DesktopNotice::Lock, DesktopNotice::Suspend] {
        revoke_with_queued_draws(notice, false);
    }
}

#[test]
fn suspend_destroys_visible_ink_when_the_presenter_misses_the_deadline() {
    revoke_with_queued_draws(DesktopNotice::Suspend, true);
}

struct StopProbe(SyncSender<()>);

impl MediaStart for StopProbe {
    fn sizes(&self) -> (portos_skydive_transport::profile::Size, portos_skydive_transport::profile::Size) {
        let size = portos_skydive_transport::profile::Size { width: RECT.width, height: RECT.height };
        (size, size)
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> io::Result<std::thread::JoinHandle<()>> {
        std::thread::Builder::new().spawn(move || {
            let deadline = Instant::now() + WAIT;
            while !ctx.stop.load(Ordering::Acquire) {
                assert!(Instant::now() < deadline);
                std::thread::yield_now();
            }
            self.0.try_send(()).unwrap();
        })
    }
}

#[test]
fn suspend_stops_media_and_publishes_final_status_while_upload_is_blocked() {
    let (gate, blocked, resume_upload) = gate();
    let (window, _, seen) = window(Some((2, gate)));
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane = OverlayThread::spawn(maps, |_| true, move || Overlay::new(window, BitmapFont, RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    let revocation = lane.revocation();
    let (desktop, feed) = ScriptedDesktop::new();
    let (stopped, media_stopped) = sync_channel(1);
    let (session, _link_input) = crate::session::session_tests::start_with_overlay(lane, Box::new(StopProbe(stopped)), Box::new(desktop));
    // Drop the sender before the session handle on unwind, so a failed assertion releases the upload.
    let resume = resume_upload;
    draw(sink.as_mut(), 0).unwrap();
    wait_for(&seen, Event::Visible(true));
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Succeeded));
    draw(sink.as_mut(), 0).unwrap();
    blocked.recv_timeout(WAIT).unwrap();

    feed.send(DesktopNotice::Suspend);
    wait_for(&seen, Event::Destroyed);
    media_stopped.recv_timeout(WAIT).unwrap();
    let deadline = Instant::now() + WAIT;
    while !session.status().ended {
        assert!(Instant::now() < deadline, "the final status waited for the stalled upload");
        std::thread::yield_now();
    }
    let status = session.status();
    assert_eq!(status.end_reason, Some(SUSPENDED_END));
    assert_eq!(status.phase, portos_skydive_core::input::views::Phase::Closed);
    resume.try_send(()).unwrap();
    revocation.join_stalled_presenter();
    let _ = session.join();
}

fn revoke_with_queued_draws(notice: DesktopNotice, stall: bool) {
    let (gate, blocked, resume) = gate();
    let (window, surface, seen) = window(Some((2, gate)));
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let (ui, mut ui_rx) = InRing::new(4, 0, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane = OverlayThread::spawn(maps, |_| true, move || Overlay::new(window, BitmapFont, RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    draw(sink.as_mut(), 0).unwrap();
    wait_for(&seen, Event::Visible(true));
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Succeeded));

    send_ink(sink.as_mut(), 0, "pen", "painting").unwrap();
    blocked.recv_timeout(WAIT).unwrap();
    send_ink(sink.as_mut(), 0, "pen", "queued-1").unwrap();
    send_ink(sink.as_mut(), 0, "pen", "queued-2").unwrap();
    assert!(surface.visible.load(Ordering::Acquire));
    let overlay = lane.revocation();
    let ctx = DesktopCtx { release: ReleaseHandle::default(), ui, overlay: Some(overlay.clone()) };
    let mut guard = DesktopGuard::new(ctx, Arc::new(CallFlags::default()), None);
    std::thread::scope(|scope| {
        let resume = &resume;
        if !stall {
            scope.spawn(move || {
                let deadline = Instant::now() + WAIT;
                while !overlay.revoked() {
                    assert!(Instant::now() < deadline);
                    std::thread::yield_now();
                }
                resume.try_send(()).unwrap();
            });
        }
        guard.on(notice);
        assert!(!surface.visible.load(Ordering::Acquire));
        assert_eq!(surface.destroyed.load(Ordering::Acquire), stall);
        assert!(ui_rx.try_next().is_some());
        for id in ["painting", "queued-1", "queued-2"] {
            assert_eq!(assert_failed(rx.try_next().unwrap().item).as_str(), id);
        }
        assert!(draw(sink.as_mut(), 0).is_err());
        if stall {
            assert_eq!(seen.try_recv().unwrap(), Event::Destroyed);
            resume.try_send(()).unwrap();
        }
    });
    drop(lane);
    assert!(rx.try_next().is_none());
}

struct GatedGlyphs(Option<Gate>);

impl Glyphs for GatedGlyphs {
    fn render(&mut self, text: &str, size: f32) -> Mask {
        if let Some(gate) = self.0.take() {
            gate.block();
        }
        BitmapFont.render(text, size)
    }
}

#[test]
fn retiring_the_epoch_during_rendering_prevents_the_window_update() {
    let (gate, blocked, resume) = gate();
    let (window, surface, seen) = window(None);
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane = OverlayThread::spawn(maps.clone(), |_| true, move || Overlay::new(window, GatedGlyphs(Some(gate)), RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    send_ink(sink.as_mut(), 0, "text1", "text").unwrap();
    blocked.recv_timeout(WAIT).unwrap();
    drain_blank_events(&seen);
    maps.retire_before(CoordEpoch(1));
    resume.try_send(()).unwrap();
    assert_failed(report(&mut rx));
    drain_blank_events(&seen);
    assert!(!surface.visible.load(Ordering::Acquire));
}

#[test]
fn retiring_the_epoch_during_window_update_clears_ink_and_rejects_the_draw() {
    let (gate, blocked, resume) = gate();
    let (window, surface, seen) = window(Some((2, gate)));
    let (reports, mut rx) = InRing::new(4, 1, Policy::Fail, clock());
    let maps = Arc::new(EpochMaps::new());
    maps.set(mapper(RECT, 0));
    let mut lane = OverlayThread::spawn(maps.clone(), |_| true, move || Overlay::new(window, BitmapFont, RECT)).unwrap();
    let mut sink = lane.take_sink(reports, clock());
    draw(sink.as_mut(), 0).unwrap();
    wait_for(&seen, Event::Visible(true));
    assert!(matches!(report(&mut rx), InputKind::OverlayReport(r) if r.status == ResultStatus::Succeeded));
    draw(sink.as_mut(), 0).unwrap();
    blocked.recv_timeout(WAIT).unwrap();
    maps.retire_before(CoordEpoch(1));
    resume.try_send(()).unwrap();
    assert_failed(report(&mut rx));
    assert_eq!(seen.try_recv().unwrap(), Event::Update(RECT, true));
    drain_blank_events(&seen);
    assert!(!surface.visible.load(Ordering::Acquire));
}

fn drain_blank_events(seen: &Receiver<Event>) {
    for event in seen.try_iter() {
        assert!(matches!(event, Event::Visible(false) | Event::Update(_, false)));
    }
}

fn assert_failed(item: InputKind) -> IdStr {
    let InputKind::OverlayReport(report) = item else { unreachable!("expected an overlay report") };
    assert_eq!(report.status, ResultStatus::Failed);
    assert_eq!(report.code, Some(FAIL));
    report.id
}

fn report(rx: &mut RingRx<InputKind>) -> InputKind {
    let deadline = Instant::now() + WAIT;
    loop {
        if let Some(event) = rx.try_next() {
            return event.item;
        }
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
}

pub(super) fn verify_barriers(queue: &queue::Consumer) {
    let maps = EpochMaps::new();
    maps.set(mapper(RECT, 0));
    let surface = FakeOverlay::default();
    let overlay = Overlay::new(surface.clone(), BitmapFont, RECT).unwrap();
    let mut presenter = paint::Presenter::new(overlay);
    let mut taken = 0;
    while let Some(work) = queue.take() {
        presenter.cleanup(queue.control.barriers(), &maps, Duration::ZERO, || true);
        presenter.paint(&maps, &|_| true, &work, Duration::ZERO, || true).unwrap();
        queue.report(Ok(()));
        queue.recycle(work);
        taken += 1;
    }
    assert_eq!(taken, 65, "64 ordinary slots and the acknowledged clear");
    assert_eq!(queue.control.barriers(), (66, 67));
    assert!(presenter.overlay().scene().is_empty());
    assert_eq!(presenter.overlay().painted_review().load(Ordering::Acquire), 0);
    assert!(surface.messages().iter().all(|m| matches!(m, Recorded::Clear { empty: true })));
}

#[test]
fn spotlight_overflow_keeps_the_latest_edit_and_hide() {
    let queue = super::BoxQueue::new();
    let epoch = CoordEpoch(1);
    for _ in 0..super::BOX_CAPACITY {
        queue.publish(Some("a"), epoch);
    }
    queue.publish(Some("ab"), epoch);
    assert_eq!(queue.latest(), Some((Some("ab".into()), epoch)));
    for _ in 0..super::BOX_CAPACITY {
        queue.publish(Some("b"), epoch);
    }
    queue.publish(None, epoch);
    assert_eq!(queue.latest(), Some((None, epoch)));
    assert_eq!(queue.latest(), None);
}
