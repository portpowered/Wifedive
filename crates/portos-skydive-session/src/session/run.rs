use std::panic::{self, AssertUnwindSafe};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use std::sync::mpsc::SyncSender;
use std::thread;

use portos_jsonrpc::RpcError;
use portos_skydive_core::effects::UiState;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_transport::transport::LinkStats;

use super::{AudioRun, Counted, Lanes, SessionHandle, SessionReport, Watch, Worker, not_started, reason_label, release};
use crate::edge::UiIn;
use crate::edge::desktop::DesktopLane;
use crate::edge::hooks::HookLane;
use crate::edge::input::{InputLane, ReleaseHandle};
use crate::edge::overlay::OverlayThread;
use crate::edge::ui::UiFinal;
use crate::rings::InRing;
use crate::run_loop::{Loop, LoopEnd, THREAD_NAME};
use crate::trace::Output;

/// The session thread (`skydive-loop`): the loop, then stop steps 3 to 5. The input lane is not
/// here: its drop joins, so the handle drops it once this thread has been joined.
pub(super) struct Run {
    /// Dropped first so the job and store sinks disconnect even if the loop fails to start.
    pub(super) lp: Loop,
    pub(super) stop: Arc<AtomicBool>,
    /// Dropped when the loop has ended: a graceful stop waits on it.
    pub(super) done: SyncSender<()>,
    pub(super) overlay: Option<OverlayThread>,
    // Field order also stops call resources before waiting on the store if the spawn fails.
    pub(super) media: Worker<()>,
    pub(super) audio: Option<AudioRun>,
    pub(super) pump: Worker<LinkStats>,
    pub(super) lanes: Lanes,
    pub(super) watch: Watch,
    pub(super) latency: Worker<crate::latency::LatencySummary>,
    pub(super) output: Option<Output>,
}

impl Run {
    pub(super) fn start(
        self,
        ui: InRing<UiIn>,
        done: std::sync::mpsc::Receiver<()>,
        input: Counted<InputLane>,
        hooks: Counted<HookLane>,
        desktop: Counted<DesktopLane>,
    ) -> Result<SessionHandle, RpcError> {
        let (stop, watch) = (self.stop.clone(), self.watch.clone());
        let release = input.release_handle();
        let armed = release::arm(release.clone(), stop.clone());
        let on_loop = release.clone();
        let thread =
            thread::Builder::new().name(THREAD_NAME.into()).spawn(move || self.run(on_loop)).map_err(|e| not_started("loop", &e))?;
        Ok(SessionHandle {
            ui,
            stop,
            done,
            thread: Some(Counted::new(thread)),
            hooks: Some(hooks),
            input: Some(input),
            desktop: Some(desktop),
            armed: Some(armed),
            release,
            watch,
        })
    }

    fn run(self, release: ReleaseHandle) -> SessionReport {
        let Self { lp, lanes, stop, done, overlay, media, audio, pump, watch, output, latency } = self;
        // The loop's sinks go with it, so the job and store threads end once their queues are empty.
        let report = panic::catch_unwind(AssertUnwindSafe(|| lp.run(&stop))).ok();
        // The graceful path already issues ReleaseAll before session.close. Also release after
        // a forced stop or unwind, without depending on the store finishing.
        release.release_all();
        drop(done);
        drop(overlay);
        media.finish();
        let audio = audio.map(|(lane, view)| {
            lane.finish();
            view.snapshot()
        });
        let link = pump.finish().unwrap_or_default();
        let mut latency = latency.finish().unwrap_or_default();
        let stalls = watch.media.stalls.summary();
        if stalls.count > 0 {
            latency.stages.insert(crate::latency::Stage::CaptureStall, stalls);
        }
        drop(output);
        lanes.finish();
        let close_reason = report.as_ref().and_then(|r| r.close_reason);
        let last = watch.cell.get().map(|f| f.state);
        let reason = close_reason.or_else(|| last.and_then(|s| s.reason));
        let state = UiState { phase: Phase::Closed, reason, paused: false, busy: false, thinking: false };
        watch.cell.finish(UiFinal { state, detail: report.as_ref().and_then(|r| r.close_detail) });
        let transport = watch.counts.snapshot();
        let media = watch.media.snapshot();
        let end = report.as_ref().map_or("panicked", |r| if r.end == LoopEnd::Closed { "closed" } else { "stopped" });
        let ticks = report.as_ref().map_or(0, |r| r.stats.ticks);
        if let Some(overflow) = reason.and_then(CloseReason::overflow) {
            tracing::warn!(queue = overflow.source.label(), capacity = overflow.capacity, fill = overflow.fill, "skydive queue overflow");
        }
        tracing::info!(
            "skydive session ended: {end}, reason {}{}, {ticks} ticks, {} texts sent, {} frames sent, {} dropped",
            reason.map_or("none", reason_label),
            server_code(reason),
            transport.texts_sent,
            link.video_frames_sent,
            media.frames_dropped,
        );
        if let Some(r) = &report {
            log_loop(r);
        }
        log_media_setup(&media);
        if !latency.stages.is_empty() {
            tracing::info!("skydive latency stages in us (p50/p90/p99/max, count): {}", stages_line(&latency));
        }
        SessionReport {
            timeout: watch.timeline.timeout(reason),
            timings: watch.timeline.timings(),
            session_id: watch.timeline.session_id(),
            close_reason: reason,
            link,
            transport,
            media,
            audio,
            loop_report: report,
            latency,
            recording: watch.output.as_ref().and_then(crate::trace::View::recording),
        }
    }
}

/// Nanoseconds in a microsecond, and microseconds in a millisecond, for the log's timings.
const NS_PER_US: u64 = 1_000;
const US_PER_MS: u64 = 1_000;

/// The call-end log lines from the loop: its own counts and timings, and the core's latencies.
fn log_media_setup(media: &crate::edge::media::MediaStats) {
    if let Some(setup) = &media.setup {
        tracing::info!(
            "skydive media setup: {}; lane thread above normal {}, unthrottled {}",
            crate::edge::media::setup_line(setup),
            media.thread_raised,
            media.thread_unthrottled,
        );
    }
}

fn log_loop(r: &crate::run_loop::LoopReport) {
    let m = r.schedule.metrics();
    tracing::info!("skydive loop: {}", loop_line(&r.stats, m.overruns));
    tracing::info!(
        "skydive latency: memory ack {}, command result {}, inspect {}",
        spread(&m.ack_latency),
        spread(&m.command_latency),
        spread(&m.inspect_latency)
    );
}

/// The loop's counts and timings for the call-end log line, as in `get-status`'s `loop`.
fn loop_line(s: &crate::run_loop::LoopStats, overruns: u32) -> String {
    let us = |ns: u64| ns / NS_PER_US;
    format!(
        "{} ticks, {} late, {} missed boundaries, {} woken; tick p50 {} us, p99 {} us, max {} us, {} over 2 ms, {} over 5 ms ({} overruns); \
         wake late p99 {} us, max {} us, {} over 1 ms; {} timer fallbacks",
        s.ticks,
        s.late_ticks,
        s.missed_boundaries,
        s.woken_ticks,
        us(s.tick_times.p50_ns()),
        us(s.tick_times.p99_ns()),
        us(s.tick_times.max_ns()),
        s.slow_ticks,
        s.over_budget,
        overruns,
        us(s.wake_lateness.p99_ns()),
        us(s.wake_lateness.max_ns()),
        s.late_wakes,
        s.timer_fallbacks,
    )
}

/// Every stage the call measured, for the call-end log: `ice_rtt 4000/5000/6000/7000 (3)`.
fn stages_line(latency: &crate::latency::LatencySummary) -> String {
    let stage = |(stage, p): (&crate::latency::Stage, &crate::latency::Percentiles)| {
        let name = serde_json::to_value(stage).ok().and_then(|v| v.as_str().map(str::to_owned)).unwrap_or_default();
        format!("{name} {}/{}/{}/{} ({})", p.p50_us, p.p90_us, p.p99_us, p.max_us, p.count)
    };
    latency.stages.iter().filter(|(_, p)| p.count > 0).map(stage).collect::<Vec<_>>().join(", ")
}

/// A histogram for the log: how many, their mean, and the upper edge of the slowest bucket.
fn spread(h: &portos_skydive_core::metrics::Histogram) -> String {
    let n = h.count();
    if n == 0 {
        return "none".into();
    }
    let edges = portos_skydive_core::metrics::EDGES_MS;
    let slowest = h.buckets.iter().rposition(|b| *b > 0).unwrap_or(0);
    let max = edges.get(slowest).map_or_else(|| format!("> {} ms", edges.last().copied().unwrap_or_default()), |e| format!("<= {e} ms"));
    let mean_us = h.sum_ns / n / NS_PER_US;
    format!("n {n}, mean {}.{:03} ms, max {max}", mean_us / US_PER_MS, mean_us % US_PER_MS)
}

/// The server's own close code, for this computer's log only (it never leaves the worker in a
/// status, card or statistic): ` (server said idle_timeout)`. Only a plain code is shown; anything
/// else, such as free text, is `(server said something else)`.
/// Close codes the log may name: the ones the UI knows plus the protocol's own. Anything else the
/// server says stays out of the log, like its free-form words.
const LOGGED_CODES: [&str; 6] = ["protocol_error", "server_closed", "expired", "internal_error", "rate_limited", "server_error"];

fn server_code(reason: Option<CloseReason>) -> String {
    let Some(CloseReason::Server(said)) = reason else { return String::new() };
    match said {
        None => " (server gave no code)".into(),
        Some(id) if LOGGED_CODES.contains(&id.as_str()) || crate::edge::ui::SERVER_ENDS.iter().any(|(code, _)| *code == id.as_str()) => {
            format!(" (server said {})", id.as_str())
        }
        Some(_) => " (server said something else)".into(),
    }
}

#[cfg(test)]
mod server_code_tests {
    use portos_skydive_core::ids::IdStr;
    use portos_skydive_core::input::bus::CloseReason;

    #[test]
    fn only_a_plain_server_code_reaches_the_log() {
        assert_eq!(super::server_code(Some(CloseReason::Server(IdStr::new("rate_limited").ok()))), " (server said rate_limited)");
        assert_eq!(super::server_code(Some(CloseReason::Server(None))), " (server gave no code)");
        assert_eq!(super::server_code(Some(CloseReason::Server(IdStr::new("protocol_error").ok()))), " (server said protocol_error)");
        assert_eq!(super::server_code(Some(CloseReason::Server(IdStr::new("idle_timeout").ok()))), " (server said idle_timeout)");
        assert_eq!(
            super::server_code(Some(CloseReason::Server(IdStr::new("words_the_server_chose").ok()))),
            " (server said something else)"
        );
        assert_eq!(super::server_code(Some(CloseReason::Server(IdStr::new("you said: hello").ok()))), " (server said something else)");
        assert_eq!(super::server_code(Some(CloseReason::UserStop)), "");
        assert_eq!(super::server_code(None), "");
    }
}

#[cfg(test)]
mod stages_line_tests {
    use crate::latency::{LatencySummary, Percentiles, Stage};

    #[test]
    fn the_call_end_log_gives_each_measured_stage_its_p50_p90_p99_and_max() {
        let mut latency = LatencySummary::default();
        let rtt = Percentiles { count: 3, p50_us: 4_000, p90_us: 5_000, p95_us: 5_000, p99_us: 6_000, max_us: 7_000 };
        latency.stages.insert(Stage::IceRtt, rtt);
        latency.stages.insert(Stage::FrameEncode, Percentiles::default());
        assert_eq!(super::stages_line(&latency), "ice_rtt 4000/5000/6000/7000 (3)");
    }
}
