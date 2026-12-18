//! The loop publishes fixed records. This lane owns the correlation and status snapshot.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use portos_skydive_core::latency::{CommandTrace, Decode};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::MonoTime;
use portos_skydive_transport::timing::{ObservationSender, observations};

use crate::edge::LoopClock;
use crate::session::Worker;

use super::collect::Route;
use super::{Collector, LatencySummary};

const QUEUE: usize = 1024;
const POLL: Duration = Duration::from_millis(5);

#[derive(Clone, Copy)]
enum Observation {
    Marker(Decode, MonoTime),
    Routed(Route, MonoTime),
    Complete(CommandTrace),
}

pub(crate) struct Observer {
    tx: ObservationSender<Observation>,
}

impl Observer {
    pub(crate) fn mark(&self, marker: Decode, at: MonoTime) {
        if !matches!(marker, Decode::Stamp) {
            self.tx.observe(Observation::Marker(marker, at));
        }
    }

    pub(crate) fn routed(&self, effect: Emitted<'_>, at: MonoTime, delivered: bool) {
        if let Some(route) = Route::from_emitted(effect, delivered) {
            self.tx.observe(Observation::Routed(route, at));
        }
    }

    pub(crate) fn command(&self, trace: CommandTrace) {
        self.tx.observe(Observation::Complete(trace));
    }
}

pub(crate) fn start(mut collector: Collector, clock: Arc<dyn LoopClock>) -> std::io::Result<(Observer, Worker<LatencySummary>)> {
    let (tx, rx) = observations(QUEUE);
    let stop = Arc::new(AtomicBool::new(false));
    let stopped = stop.clone();
    let thread = std::thread::Builder::new().name("skydive-latency".into()).spawn(move || {
        let mut published = clock.now();
        loop {
            let closing = stopped.load(Ordering::Acquire);
            collector.requests(clock.now());
            for observation in rx.try_iter().take(QUEUE) {
                match observation {
                    Observation::Marker(marker, at) => collector.mark(marker, at),
                    Observation::Routed(route, at) => collector.route(route, at),
                    Observation::Complete(trace) => collector.command(trace),
                }
            }
            collector.drops(rx.dropped());
            let now = clock.now();
            if closing {
                break collector.finish_call(now);
            }
            collector.poll(now, false);
            if now.saturating_since(published) >= crate::run_loop::STATS_EVERY_NS {
                collector.publish();
                published = now;
            }
            std::thread::park_timeout(POLL);
        }
    })?;
    Ok((Observer { tx }, Worker::new(thread, stop)))
}
