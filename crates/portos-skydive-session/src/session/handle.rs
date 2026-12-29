//! A running session: what the caller says into it, reads of its status, and its end.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_jsonrpc::RpcError;
use portos_skydive_core::effects::UiState;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_transport::SkydiveError;
use portos_skydive_transport::connect::ConnectTimings;
use portos_skydive_transport::credentials::Secret;
use portos_skydive_transport::transport::LinkStats;

use super::release::Armed;
use super::{BUSY, CALL_ENDED, Counted, RETRY, STOP_GRACE};
use crate::edge::audio::{AudioStats, AudioView};
use crate::edge::desktop::{CallFlags, DesktopLane};
use crate::edge::hooks::{HookLane, SourceStats, StatsReader};
use crate::edge::input::{InputLane, ReleaseHandle};
use crate::edge::store::StoreNotice;
use crate::edge::transport::{Counts, Timeline, TransportCounts};
use crate::edge::ui::UiCell;
use crate::edge::{MediaCounts, MediaStats, UiIn};
use crate::rings::{InRing, SendError};
use crate::run_loop::{LoopReport, LoopStats, StatsCell};
use crate::trace::{RecordingStatus, View};

/// A running session.
pub struct SessionHandle {
    pub(super) ui: InRing<UiIn>,
    pub(super) stop: Arc<AtomicBool>,
    /// Disconnected when the loop has ended.
    pub(super) done: Receiver<()>,
    pub(super) thread: Option<Counted<JoinHandle<SessionReport>>>,
    /// The source of real input, stopped and joined (after the session thread) before the input lane.
    pub(super) hooks: Option<Counted<HookLane>>,
    /// Dropped (it releases what is held and joins) after the session thread is joined, never on it.
    pub(super) input: Option<Counted<InputLane>>,
    /// The session watch (lock, logoff, secure desktop), stopped and joined after the session thread.
    pub(super) desktop: Option<Counted<DesktopLane>>,
    /// Listed with the panic hook until the session thread has been joined.
    pub(super) armed: Option<Armed>,
    pub(super) release: ReleaseHandle,
    pub(super) watch: Watch,
}

/// Reads a session's status from any thread, during the call and after it: it outlives the handle.
#[derive(Clone)]
pub struct Watch {
    pub(super) cell: Arc<UiCell>,
    pub(super) timeline: Arc<Timeline>,
    pub(super) stats: StatsCell,
    pub(super) counts: Arc<Counts>,
    pub(super) link_counts: Arc<std::sync::Mutex<LinkStats>>,
    /// The session watch's pause and end reason.
    pub(super) flags: Arc<CallFlags>,
    pub(super) audio: Option<Arc<AudioView>>,
    pub(super) latency: crate::latency::Cell,
    /// The performance panel's numbers (`crate::perf`).
    pub(super) perf: crate::perf::Perf,
    pub(super) output: Option<View>,
    pub(super) media: Arc<MediaCounts>,
    /// What the source of real input counted.
    pub(super) hooks: StatsReader,
    pub(super) ink_drawn: Option<Arc<AtomicU64>>,
    /// What the call found at its start and goes on despite (`SKYDIVE_STORE_UNREADABLE`).
    pub(super) notice: Option<StoreNotice>,
}

/// What [`Watch::status`] reads.
#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools, reason = "independent flags the route reports as they are")]
pub struct SessionStatus {
    pub phase: Phase,
    pub reason: Option<CloseReason>,
    /// The reference's text for the close, once the session has ended.
    pub detail: Option<&'static str>,
    /// The core's pause, or a secure desktop's (wire Task 19).
    pub paused: bool,
    pub busy: bool,
    pub thinking: bool,
    /// How many steps were refused because the target was elevated.
    pub elevated_refusals: u64,
    /// Pen and highlighter strokes presented, including strokes since cleared.
    pub ink_drawn: u64,
    /// Why the session watch ended the call, when it did for a reason of its own
    /// (`SECURE_DESKTOP`): it stands before the close reason.
    pub end_reason: Option<&'static str>,
    /// What the call found at its start and went on despite: `SKYDIVE_STORE_UNREADABLE` when its
    /// saved tasks could not be read, so it started fresh (CX C11).
    pub notice: Option<StoreNotice>,
    /// The session has completed shutdown, including the bounded wait for the store.
    pub ended: bool,
    /// The session was open at some point (`session.created`), however briefly.
    pub opened: bool,
    /// How many times the UI state changed: a reader that saw fewer missed some.
    pub changes: u64,
    /// Where the connect time went (Task 4).
    pub timings: ConnectTimings,
    /// The `STAGE_TIMEOUT` of a connect that ran out of time: the transport's stage first.
    pub timeout: Option<SkydiveError>,
    pub stats: LoopStats,
    pub latency: crate::latency::LatencySummary,
    /// Clicks, actions, their rates and the reaction time (`perf`).
    pub perf: crate::perf::Snapshot,
    pub transport: TransportCounts,
    pub media: MediaStats,
    /// What the source of real input counted: real events, injected ones, motion the dead zone
    /// ignored.
    pub hooks: SourceStats,
    /// The audio lanes' devices, counters and levels; `None`: a call without audio.
    pub audio: Option<AudioStats>,
    pub recording: Option<RecordingStatus>,
    pub trace_dropped: Option<u64>,
}

/// What a session did, once it has ended.
#[derive(Debug, Default)]
pub struct SessionReport {
    pub close_reason: Option<CloseReason>,
    pub timings: ConnectTimings,
    pub timeout: Option<SkydiveError>,
    pub link: LinkStats,
    pub transport: TransportCounts,
    /// What the media lane counted (frames sent and dropped, inspects).
    pub media: MediaStats,
    /// What the audio lanes did; `None`: a call without audio.
    pub audio: Option<AudioStats>,
    /// The session id the server's answer gave (`Debug` prints `<redacted>`): for a test's leak
    /// scan, never for a log.
    pub session_id: Option<Secret>,
    /// `None` if the loop panicked.
    pub loop_report: Option<LoopReport>,
    pub latency: crate::latency::LatencySummary,
    pub recording: Option<RecordingStatus>,
}

impl SessionStatus {
    /// Capacity diagnostics for an overload or transport closure.
    #[must_use]
    pub fn overflow(&self) -> Option<portos_skydive_core::overflow::Overflow> {
        self.reason.and_then(CloseReason::overflow)
    }

    /// The connect's `STAGE_TIMEOUT`, typed, if it ran out of time.
    #[must_use]
    pub fn timeout_error(&self) -> Option<RpcError> {
        self.timeout.as_ref().map(SkydiveError::to_rpc_error)
    }
}

impl Watch {
    /// The transport link's counts so far.
    #[must_use]
    pub fn link_stats(&self) -> LinkStats {
        self.link_counts.lock().map_or_else(|_| LinkStats::default(), |stats| stats.clone())
    }

    /// The phase, the close reason, the connect timings and the counters.
    #[must_use]
    pub fn status(&self) -> SessionStatus {
        let changes = self.cell.changes();
        // Before the state: once it says that the session has ended, the state read next is the final one, whose reason
        // is the server's own.
        let ended = self.cell.ended();
        let last = self.cell.get();
        let state =
            last.map_or(UiState { phase: Phase::Connecting, reason: None, paused: false, busy: false, thinking: false }, |l| l.state);
        let mut latency = self.latency.summary();
        let stalls = self.media.stalls.summary();
        if stalls.count > 0 {
            latency.stages.insert(crate::latency::Stage::CaptureStall, stalls);
        }
        SessionStatus {
            phase: state.phase,
            reason: state.reason,
            detail: last.and_then(|l| l.detail),
            paused: state.paused || self.flags.paused(),
            busy: state.busy,
            thinking: state.thinking,
            elevated_refusals: self.flags.elevated_refusals(),
            ink_drawn: self.ink_drawn.as_ref().map_or(0, |count| count.load(Ordering::Relaxed)),
            end_reason: self.flags.end_reason(),
            notice: self.notice,
            ended,
            opened: self.cell.reached(Phase::Open),
            changes,
            timings: self.timeline.timings(),
            timeout: self.timeline.timeout(state.reason),
            stats: self.stats.snapshot(),
            latency,
            perf: self.perf.snapshot(),
            transport: self.counts.snapshot(),
            media: self.media.snapshot(),
            hooks: (self.hooks)(),
            audio: self.audio.as_ref().map(|a| a.snapshot()),
            recording: self.output.as_ref().and_then(View::recording),
            trace_dropped: self.output.as_ref().and_then(View::trace_dropped),
        }
    }

    /// Waits until the status has changed since it said `seen` changes, at most `timeout`; returns
    /// the count now. Blocks: not for an async thread.
    #[must_use]
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        self.cell.wait_change(seen, timeout)
    }
}

impl SessionHandle {
    /// Says `text` in the call (`input.text.append`). The core takes it only once the session is
    /// open: text said before that is dropped.
    ///
    /// # Errors
    /// `SKYDIVE_BUSY` (`OVERLOADED`) when the loop is behind, `SKYDIVE_CALL_ENDED` (`UNAVAILABLE`)
    /// when the call has ended. Nothing was sent either way.
    pub fn say(&self, text: String, source: TextSource) -> Result<(), RpcError> {
        match self.ui.send(UiIn::Say { text, source }) {
            Ok(()) => Ok(()),
            Err(SendError::Full(_)) => Err(BUSY.to_rpc_error()),
            Err(SendError::Disconnected(_)) => Err(CALL_ENDED.to_rpc_error()),
        }
    }

    /// The phase, the close reason, the connect timings and the loop's stats.
    #[must_use]
    pub fn status(&self) -> SessionStatus {
        self.watch.status()
    }

    /// Injects a partial index write on the next recorded microphone packet (a recording's
    /// failure path, for tests).
    #[cfg(feature = "test-util")]
    pub fn fail_next_mic_write(&self) {
        if let Some(view) = &self.watch.output {
            view.fail_next_mic_write();
        }
    }

    /// A reader of the status that outlives this handle.
    #[must_use]
    pub fn watch(&self) -> Watch {
        self.watch.clone()
    }

    /// Releases every key and button the executor holds, from any thread (a panic hook, a screen
    /// lock); a no-op once the session has ended.
    #[must_use]
    pub fn release_handle(&self) -> ReleaseHandle {
        self.release.clone()
    }

    /// Whether the session has ended by itself (the server closed it, the transport went).
    #[must_use]
    pub fn is_finished(&self) -> bool {
        self.thread.as_ref().is_none_or(|t| t.is_finished())
    }

    /// Ends the call gracefully: `UserStop` through the UI ring, then up to [`STOP_GRACE`] for the
    /// core to close (`session.close`, `session.closed`), then the stop flag. Stops call resources
    /// before waiting for the store. A writer past the join deadline keeps its lock until it exits.
    #[must_use]
    pub fn stop(mut self) -> SessionReport {
        self.end(true)
    }

    /// Waits for the session to end by itself.
    #[must_use]
    pub fn join(mut self) -> SessionReport {
        self.end(false)
    }

    fn end(&mut self, graceful: bool) -> SessionReport {
        let Some(thread) = self.thread.take() else { return SessionReport::default() };
        if graceful {
            self.ask(UiIn::Stop);
            self.stop.store(true, Ordering::Release);
        }
        let report = thread.finish(JoinHandle::join).unwrap_or_default();
        // The loop has ended and its thread is joined: the lanes may block on their joins now.
        drop(self.armed.take());
        drop(self.desktop.take());
        drop(self.hooks.take());
        drop(self.input.take());
        report
    }

    /// Sends `ask` (retrying while the ring is full) and waits for the loop to end, up to
    /// [`STOP_GRACE`] in all.
    fn ask(&self, ask: UiIn) {
        let deadline = Instant::now() + STOP_GRACE;
        let mut pending = Some(ask);
        loop {
            if let Some(a) = pending.take()
                && let Err(SendError::Full(a)) = self.ui.send(a)
            {
                pending = Some(a);
            }
            let left = deadline.saturating_duration_since(Instant::now());
            let wait = if pending.is_some() { left.min(RETRY) } else { left };
            match self.done.recv_timeout(wait) {
                Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => {}
                _ => return,
            }
        }
    }
}

impl Drop for SessionHandle {
    /// A dropped handle ends the call as [`SessionHandle::stop`] does.
    fn drop(&mut self) {
        let _ = self.end(true);
    }
}
