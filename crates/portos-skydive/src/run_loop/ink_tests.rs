//! Ink through the real loop, overlay lane and presenter (fake window) on a manual clock: how long
//! from the command's tick to its result.
#![allow(clippy::unwrap_used)]

use std::sync::Mutex;
use std::sync::atomic::AtomicU64;
use std::time::{Duration, Instant};

use portos_skydive_core::ids::{Epoch, FrameSeq, Revision};
use portos_skydive_core::input::{CaptureMark, InputKind};
use portos_skydive_core::schedule::{Emitted, SessionConfig};
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{ClockMap, NS_PER_MS, NtpMs};
use portos_skydive_input::coords::{DisplayRect, Mapper};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::Rect;
use portos_skydive_transport::transport::Inbound;

use super::*;
use crate::edge::overlay::{self, FakeOverlay, OverlayThread};
use crate::edge::{EffectSink, ManualClock, Refused};

const T0: MonoTime = MonoTime::from_ms(1_000);
const MAP: ClockMap = ClockMap { mono0: T0, ntp0: NtpMs(4_006_385_000_000) };
const RECT: Rect = Rect { left: 0, top: 0, width: 320, height: 200 };
const WAIT: Duration = Duration::from_secs(5);

/// The results the loop sent, with the manual time of the tick that sent them.
#[derive(Clone, Default)]
struct Results(Arc<Mutex<Vec<(String, MonoTime)>>>, Arc<ManualClockRef>);

#[derive(Default)]
struct ManualClockRef(Mutex<Option<Arc<ManualClock>>>);

impl EffectSink for Results {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        if let Emitted::Wire { text, .. } = e
            && text.contains("computer.command.results")
        {
            let at = self.1.0.lock().unwrap().as_ref().unwrap().now();
            for id in text.split(r#""command_id":""#).skip(1).filter_map(|r| r.split('"').next()) {
                self.0.lock().unwrap().push((id.to_owned(), at));
            }
        }
        Ok(())
    }
}

/// The overlay sink, counting the drawings handed to it.
struct Handed(Box<dyn EffectSink>, Arc<AtomicU64>);

impl EffectSink for Handed {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        let draw = matches!(e, Emitted::Effect { effect: portos_skydive_core::effects::Effect::Execute { .. }, .. });
        let sent = self.0.send(e);
        if draw && sent.is_ok() {
            self.1.fetch_add(1, Ordering::Relaxed);
        }
        sent
    }
}

fn ink(seq: u32, ids: &[&str]) -> String {
    let updates: Vec<_> = ids
        .iter()
        .map(|id| {
            format!(
                r#"{{"op":"ready","command_id":"{id}","input_video_capture_ntp_ms":1,"command":{{"type":"computer.ink","tool":"pen","color":"red","points":["30,40","55,47"]}}}}"#
            )
        })
        .collect();
    format!(r#"{{"type":"computer.commands","event_id":"c{seq}","batch_seq":{seq},"updates":[{}]}}"#, updates.join(","))
}

/// Ticks every 5 ms of manual time until each id has a result. A drawing is answered when it is
/// handed over, so this never waits for the presenter thread.
fn run_until_answered(driver: &mut Loop, clock: &ManualClock, results: &Results, ids: &[&str]) {
    for _ in 0..20 {
        driver.cycle();
        if results.0.lock().unwrap().len() >= ids.len() {
            return;
        }
        clock.set(clock.now().saturating_add_ns(TICK_NS));
    }
    panic!("no result within 20 ticks");
}

/// Waits (in real time, with a deadline) until the overlay has reported every drawing handed to it.
fn wait_presented(driver: &Loop, handed: &AtomicU64) {
    let deadline = Instant::now() + WAIT;
    while driver.rings.executor.stats().sent < handed.load(Ordering::Relaxed) {
        assert!(Instant::now() < deadline, "the overlay did not present in time");
        std::thread::yield_now();
    }
}

#[test]
fn ink_is_answered_within_a_tick_of_arriving_even_in_a_burst_and_presented_after() {
    let clock = Arc::new(ManualClock::new(T0, MAP));
    let loop_clock: Arc<dyn LoopClock> = clock.clone();
    let (senders, rings) = Rings::new(&loop_clock);
    let maps = Arc::new(EpochMaps::new());
    maps.set(Mapper::new(DisplayRect::new(RECT.left, RECT.top, RECT.width, RECT.height, 96)).unwrap());
    let surface = FakeOverlay::default();
    let mut lane = OverlayThread::start_fake(RECT, maps, surface.clone()).unwrap();
    let results = Results::default();
    *results.1.0.lock().unwrap() = Some(clock.clone());
    let mut sinks = Sinks::discard();
    sinks.transport = Box::new(results.clone());
    let handed = Arc::new(AtomicU64::new(0));
    sinks.overlay = Box::new(Handed(overlay::sink(Some(&mut lane), senders.executor.clone(), loop_clock.clone()), handed.clone()));
    let lifecycle = LifecycleConfig {
        t_offer: T0,
        t_answer: T0,
        expect: SessionExpect { ids: None, revision: Some(Revision(1)), window_index: 0, history_number: Some(1), history: None },
    };
    let mut schedule = Schedule::new(SessionConfig { seed: 1, epoch: Epoch(0), lifecycle, quiet: QuietPeriods::default() });
    schedule.require_overlay_ack();
    let mut driver = Loop::new(schedule, loop_clock, rings, sinks);
    let native = Instant::now();
    let text = |text: String| senders.transport.send_at(clock.now(), Inbound::ReceivedText { text, at: native }).unwrap();
    senders.transport.send_at(T0, Inbound::ChannelOpen { at: native }).unwrap();
    text(
        r#"{"type":"session.created","event_id":"created","session":{"id":"s","state_revision":1,"window_index":0,"history":{"number":1,"id":"hist:1"},"tools":[]}}"#
            .into(),
    );
    let mark = CaptureMark { seq: FrameSeq(1), ntp: NtpMs(1), mono: T0, epoch: Epoch(0), inspect: false };
    senders.capture.send_at(T0, InputKind::CaptureMark(mark)).unwrap();
    driver.cycle();

    let mut answered_after = Vec::new();
    for (seq, ids) in [(1, &["one"][..]), (2, &["a", "b", "c", "d"][..])] {
        results.0.lock().unwrap().clear();
        let arrived = clock.now();
        text(ink(seq, ids));
        run_until_answered(&mut driver, &clock, &results, ids);
        let got = results.0.lock().unwrap().clone();
        assert_eq!(got.iter().map(|(id, _)| id.as_str()).collect::<Vec<_>>(), ids, "every ink answered, in command order");
        answered_after.extend(got.iter().map(|(_, at)| at.0.saturating_sub(arrived.0) / NS_PER_MS));
        // The overlay draws them afterwards; its reports are measured and answer nothing again.
        wait_presented(&driver, &handed);
        clock.set(clock.now().saturating_add_ns(TICK_NS));
        driver.cycle();
        assert_eq!(results.0.lock().unwrap().len(), ids.len());
    }
    let drawn = surface.messages().iter().filter(|m| matches!(m, crate::edge::overlay::Recorded::Draw { .. })).count();
    assert_eq!(drawn, 5, "every ink presented");
    println!("ink command to result (manual ms), one then a burst of four: {answered_after:?}");
    assert!(answered_after.iter().all(|&ms| ms <= 5), "ink command to result over 5 ms: {answered_after:?}");
    drop(driver);
    drop(lane);
}
