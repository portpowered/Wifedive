//! Checks the stamps sampled by the loop while the real scheduler decodes and admits a command.
#![allow(clippy::unwrap_used)]

use std::sync::atomic::AtomicUsize;
use std::time::Instant;

use portos_skydive_core::ids::{Epoch, Revision};
use portos_skydive_core::schedule::SessionConfig;
use portos_skydive_core::systems::guard::QuietPeriods;
use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
use portos_skydive_core::time::{ClockMap, NS_PER_MS, NS_PER_US, Now, NtpMs};
use portos_skydive_transport::transport::Inbound;

use super::*;
use crate::edge::ManualClock;
use crate::latency::{Collector, Stage};

const ADMISSION_DELAY_MS: u64 = 4;
const TICK: MonoTime = MonoTime::from_ms(100);
const MAP: ClockMap = ClockMap { mono0: TICK, ntp0: NtpMs(4_006_385_000_000) };

struct AdmissionClock {
    reads: AtomicUsize,
    delay_ms: u64,
}

impl LoopClock for AdmissionClock {
    fn now(&self) -> MonoTime {
        // The first two observations in the command tick bracket decode. The next
        // observation is admission after the decoded command is copied into the queue.
        let reads = self.reads.fetch_add(1, Ordering::Relaxed);
        TICK.saturating_add_ns(if reads >= 2 { self.delay_ms * NS_PER_MS } else { 0 })
    }

    fn sample(&self) -> Now {
        Now { mono: TICK, ntp: MAP.ntp0 }
    }

    fn map(&self) -> ClockMap {
        MAP
    }

    fn sleep_until(&self, _: MonoTime) {}
}

#[test]
fn an_admission_delay_grows_decode_to_staged_without_growing_decode() {
    use crate::latency::{LatencySummary, start};

    let run = |delay_ms| -> LatencySummary {
        let clock = Arc::new(AdmissionClock { reads: AtomicUsize::new(0), delay_ms });
        let loop_clock: Arc<dyn LoopClock> = clock.clone();
        let (senders, rings) = Rings::new(&loop_clock);
        let native = Instant::now();
        let origin = InstantMap::new(native, TICK);
        let collector = Collector::new(origin, None, None, None, 0);
        let (observer, diagnostics) = start(collector, Arc::new(ManualClock::new(TICK, MAP))).unwrap();
        let lifecycle = LifecycleConfig {
            t_offer: TICK,
            t_answer: TICK,
            expect: SessionExpect { ids: None, revision: Some(Revision(1)), window_index: 0, history_number: Some(1), history: None },
        };
        let config = SessionConfig { seed: 1, epoch: Epoch(1), lifecycle, quiet: QuietPeriods::default() };
        let mut driver = Loop::new(Schedule::new(config), loop_clock, rings, Sinks::discard()).with_latency(observer, origin);
        let text = |text: &str| {
            assert!(senders.transport.send_at(TICK, Inbound::ReceivedText { text: text.into(), at: native }).is_ok());
        };
        senders.transport.send_at(TICK, Inbound::ChannelOpen { at: native }).unwrap();
        text(
            r#"{"type":"session.created","event_id":"created","session":{"id":"fake-session","state_revision":1,"window_index":0,"history":{"number":1,"id":"hist:1"},"tools":[]}}"#,
        );
        driver.cycle();
        text(
            r#"{"type":"computer.commands","event_id":"commands","batch_seq":1,"updates":[{"op":"ready","command_id":"test-action","command":{"type":"computer.click"}}]}"#,
        );
        clock.reads.store(0, Ordering::Relaxed);
        driver.cycle();
        drop(driver);
        diagnostics.finish().unwrap()
    };

    let baseline = run(0);
    let delayed = run(ADMISSION_DELAY_MS);
    for stage in [Stage::ReceiveToTick, Stage::TickToDecode, Stage::Decode, Stage::StagedToSelected] {
        assert_eq!(baseline.stages.get(&stage), delayed.stages.get(&stage), "{stage:?}");
        assert!(delayed.stages.contains_key(&stage), "{stage:?}");
    }
    assert_eq!(baseline.stages.get(&Stage::DecodeToStaged).unwrap().max_us, 0);
    assert_eq!(delayed.stages.get(&Stage::DecodeToStaged).unwrap().max_us, ADMISSION_DELAY_MS * NS_PER_MS / NS_PER_US);
}
