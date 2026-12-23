//! The full session worker with a bounded fake link. No sockets, desktop or encoder.

#![allow(clippy::unwrap_used, reason = "fixtures assert successful startup and delivery")]

use std::cell::Cell;
use std::io::Write;
use std::sync::Mutex;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;

use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_input::coords::{DisplayRect, Mapper, ScreenPx};
use portos_skydive_input::edge::InputEpoch;
use portos_skydive_input::executor::{Config, FixedMap};
use portos_skydive_input::fake::FakeSink;
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::str0m_transport::INBOUND_BACKLOG;
use portos_skydive_transport::transport::{CloseReason as LinkClose, Inbound, LINK_CAPACITY, Outbound};
use tracing_subscriber::Layer;
use tracing_subscriber::filter::dynamic_filter_fn;
use tracing_subscriber::layer::SubscriberExt;

use super::*;
use crate::edge::desktop::NoDesktop;
use crate::edge::hooks::NoHooks;
use crate::edge::input::SinkLane;
use crate::rings::{RingRx, cap};

const LIMIT: Duration = Duration::from_secs(10);

struct NoVideo(Option<Arc<AtomicBool>>);

impl MediaStart for NoVideo {
    fn sizes(&self) -> (Size, Size) {
        (Size { width: 640, height: 360 }, Size { width: 640, height: 360 })
    }

    fn start(self: Box<Self>, _: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        // For ingress overflow, let the pump fill the ring before starting Phase A.
        if let Some(stop) = &self.0 {
            let deadline = Instant::now() + LIMIT;
            while !stop.load(Ordering::SeqCst) {
                if Instant::now() >= deadline {
                    return Err(std::io::ErrorKind::TimedOut.into());
                }
                thread::yield_now();
            }
        }
        thread::Builder::new().spawn(|| {})
    }
}

fn start(link: Link, media: NoVideo) -> SessionHandle {
    start_with(link, media, |_| {})
}

fn start_with(link: Link, media: NoVideo, configure: impl FnOnce(&mut Rings)) -> SessionHandle {
    let (launch, mut rings) = fixture(link, Box::new(media));
    configure(&mut rings.1);
    launch_with_rings(launch, rings).unwrap()
}

pub(crate) fn start_with_overlay(
    overlay: OverlayThread,
    media: Box<dyn MediaStart>,
    desktop: Box<dyn DesktopStart>,
) -> (SessionHandle, SyncSender<Inbound>) {
    let (out, _out_rx) = sync_channel(LINK_CAPACITY);
    let (tx, inbound) = sync_channel(1);
    let link = Link::new(out, inbound, Arc::default(), Arc::default(), thread::spawn(|| {}));
    let (mut launch, rings) = fixture(link, media);
    launch.overlay = Some(overlay);
    launch.desktop = desktop;
    (launch_with_rings(launch, rings).unwrap(), tx)
}

fn fixture(link: Link, media: Box<dyn MediaStart>) -> (Launch, (Senders, Rings)) {
    let origin = Instant::now();
    let clock = SessionClock::sample();
    let loop_clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(clock));
    let now = loop_clock.now();
    let profile = Profile::macos_recorded().unwrap();
    let mut init = profile.first_run_init(91);
    init.history.id = "hist:1".into();
    let config =
        SessionConfig { seed: 1, epoch: Epoch(0), lifecycle: lifecycle(now, now, &init, "fake-session"), quiet: QuietPeriods::default() };
    let (sink, _) = FakeSink::new(ScreenPx { x: 0, y: 0 });
    let maps = Arc::new(FixedMap(Mapper::new(DisplayRect::new(0, 0, 640, 360, 96)).unwrap()));
    let rings = Rings::new(&loop_clock);
    (
        Launch {
            link,
            schedule: Schedule::new(config),
            clock,
            loop_clock,
            timeline: Arc::new(Timeline::new(origin, origin, PostStamps::default(), LIMIT)),
            overlay: None,
            media,
            input: Box::new(SinkLane { sink, maps, epoch: InputEpoch::new(), config: Config::default() }),
            hooks: Box::new(NoHooks),
            desktop: Box::new(NoDesktop),
            audio: None,
            slow_action_threshold_ms: 0,
            output: None,
            store: StoreStart::memory(),
            checkpoint: None,
        },
        rings,
    )
}

fn assert_close(handle: SessionHandle, overflow: Overflow) {
    let deadline = Instant::now() + LIMIT;
    let status = loop {
        let status = handle.status();
        if status.ended {
            break status;
        }
        assert!(Instant::now() < deadline, "waiting for the worker to close");
        thread::yield_now();
    };
    let report = handle.join();
    let expected = CloseReason::TransportOverflow(overflow);
    // What a host's status says: `connection_lost`, with the overflow.
    assert_eq!(status.end_reason.or_else(|| status.reason.map(crate::edge::ui::reason_code)), Some("connection_lost"));
    assert_eq!(status.overflow(), Some(overflow));
    assert_eq!(report.close_reason, Some(expected));
    let core = report.loop_report.unwrap();
    assert_eq!(core.close_reason, Some(expected));
    assert_eq!(core.schedule.metrics().close_overflow, Some(overflow));
}

#[test]
fn inbound_saturation_closes_with_transport_occupancy() {
    let (out, _out_rx) = sync_channel(LINK_CAPACITY);
    let (tx, inbound) = sync_channel(cap::TRANSPORT + 1);
    for _ in 0..=cap::TRANSPORT {
        tx.try_send(Inbound::Buffered { free: 0, taken: 0 }).unwrap();
    }
    let stop = Arc::new(AtomicBool::new(false));
    let link = Link::new(out, inbound, stop.clone(), Arc::default(), thread::spawn(|| {}));
    assert_close(start(link, NoVideo(Some(stop))), Overflow::full(OverflowSource::TransportInput, cap::TRANSPORT));
}

#[test]
fn link_backlog_saturation_closes_with_its_original_occupancy() {
    let (out, _out_rx) = sync_channel(LINK_CAPACITY);
    let (tx, inbound) = sync_channel(1);
    tx.try_send(Inbound::Closed(LinkClose::InboundBacklog { capacity: INBOUND_BACKLOG, fill: INBOUND_BACKLOG + 1 })).unwrap();
    let stop = Arc::new(AtomicBool::new(false));
    let link = Link::new(out, inbound, stop.clone(), Arc::default(), thread::spawn(|| {}));
    assert_close(start(link, NoVideo(Some(stop))), Overflow::at(OverflowSource::TransportBacklog, INBOUND_BACKLOG, INBOUND_BACKLOG + 1));
}

#[derive(Clone, Default)]
struct Log(Arc<Mutex<Vec<u8>>>);

thread_local! {
    static CAPTURE_LOG: Cell<bool> = const { Cell::new(false) };
}

impl Write for Log {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Log {
    fn capture_worker() -> Self {
        let log = Self::default();
        let writer = log.clone();
        let only_selected_worker = dynamic_filter_fn(|_, _| CAPTURE_LOG.get());
        let layer = tracing_subscriber::fmt::layer().with_ansi(false).with_writer(move || writer.clone()).with_filter(only_selected_worker);
        tracing::subscriber::set_global_default(tracing_subscriber::registry().with(layer)).unwrap();
        log
    }
}

fn wait_for_disconnect(rx: &mut RingRx<crate::rings::TransportIn>) {
    let deadline = Instant::now() + LIMIT;
    while !rx.is_disconnected() {
        assert!(rx.try_queued().is_none());
        assert!(Instant::now() < deadline, "the pump did not disconnect");
        thread::yield_now();
    }
}

#[test]
fn disconnect_after_the_first_terminal_poll_keeps_the_typed_overflow() {
    let (out, _out_rx) = sync_channel(LINK_CAPACITY);
    let (tx, inbound) = sync_channel(1);
    let link = Link::new(out, inbound, Arc::default(), Arc::default(), thread::spawn(|| {}));
    let log = Log::capture_worker();
    let handle = start_with(link, NoVideo(None), |rings| {
        rings.before_transport = Some(Box::new(move |rx| {
            CAPTURE_LOG.set(true);
            // The terminal channel has already been polled, and the fake link has sent nothing.
            tx.try_send(Inbound::Closed(LinkClose::InboundBacklog { capacity: INBOUND_BACKLOG, fill: INBOUND_BACKLOG + 1 })).unwrap();
            wait_for_disconnect(rx);
        }));
    });
    assert_close(handle, Overflow::at(OverflowSource::TransportBacklog, INBOUND_BACKLOG, INBOUND_BACKLOG + 1));
    let logs = log.0.lock().unwrap();
    let logs = std::str::from_utf8(&logs).unwrap();
    let overflow_lines: Vec<_> = logs.lines().filter(|line| line.contains("skydive queue overflow")).collect();
    assert_eq!(overflow_lines.len(), 1, "expected one overflow line in {} bytes of log output", logs.len());
    let line = overflow_lines.first().unwrap();
    assert!(line.contains("queue=\"transport_backlog\""));
    assert!(line.contains(&format!("capacity={INBOUND_BACKLOG}")));
    assert!(line.contains(&format!("fill={}", INBOUND_BACKLOG + 1)));
    for secret in portos_testkit::skydive::FAKE_SECRETS {
        assert!(!logs.contains(secret), "diagnostics contained a secret");
    }
}

#[test]
fn outbound_saturation_closes_with_transport_occupancy() {
    let (out, _out_rx) = sync_channel(LINK_CAPACITY);
    for _ in 0..LINK_CAPACITY {
        out.try_send(Outbound::Text("queued".into())).unwrap();
    }
    let (tx, inbound) = sync_channel(2);
    tx.try_send(Inbound::ChannelOpen { at: Instant::now() }).unwrap();
    tx.try_send(Inbound::Text(r#"{"type":"session.created","event_id":"evt:1","session":{"id":"fake-session","state_revision":0,"window_index":0,"history":{"number":91,"id":"hist:1","resume":false,"retention_days":30,"remaining_items":0},"tools":[]}}"#.into())).unwrap();
    let link = Link::new(out, inbound, Arc::default(), Arc::default(), thread::spawn(|| {}));
    assert_close(start(link, NoVideo(None)), Overflow::full(OverflowSource::TransportOutput, LINK_CAPACITY));
}
