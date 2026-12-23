//! The real video lane (wire Task 18): the screen, captured and encoded by the media crate's
//! `MediaPipeline`, sent as H.264 with a capture mark per frame. Calls to a test server keep the
//! synthetic lane ([`super::MediaLane::synthetic`]); `deps` chooses.
//!
//! The pipeline is built before the call, on the lane's own thread (it is not `Send`: COM and
//! Media Foundation objects stay on the thread that made them), so the request body can name its
//! picture sizes; the thread then waits for the session to start it ([`CaptureLane`]). Started, it
//! steps the pipeline at its own pace and, for each frame that comes out:
//!
//! - a frame of a display epoch the loop has not heard of first registers the epoch's transforms
//!   in [`EpochMaps`], releases whatever the executor holds, and only then sends
//!   `DisplayEpoch`, stamped with the frame's capture time and ahead of its mark, so no command can
//!   map against a display that has gone (I4), and the core's next `input.text.append` carries
//!   the reference's "display changed" sentence (core `text_input`);
//! - the access unit goes to the link (`try_send`: a full link drops it, and the next frame is an
//!   IDR), then its mark: the pipeline wrote the mark's NTP time into the frame's STIME SEI, and
//!   the loop gets that same value (I8);
//! - an inspect frame carries its request serial to the transport writer.
//!
//! The core's epochs are the lane's own numbering: the call's first display is the session's
//! epoch ([`FIRST_EPOCH`]), and every later pipeline epoch whose display differs (its rect, DPI or
//! pictures) is the next one. A pipeline epoch with the same display (a pipeline rebuilt after a
//! failure, whose epochs and frame numbers start again, or a bump that changed nothing) keeps the
//! core's epoch: nothing is released and the model is not told. A mark of an epoch already
//! replaced is not sent: the core would drop it. The transforms are registered under the same
//! numbers, so `Execute`'s epoch names them, and a new display retires the older ones, so a
//! command the loop sent before it heard of the change fails (`UnknownEpoch`) instead of landing
//! on the new display (I4).
//!
//! The lane logs the pipeline's warnings (not DPI aware, keyframe give-ups) once whenever they
//! change, and nothing else but counts and error kinds: no id, token or header ever reaches it.

pub mod avatar;
pub(crate) mod change;
mod delivery;
mod epochs;
#[cfg(windows)]
mod pipeline;
mod progress;
mod recovery;
pub(crate) use epochs::{Epochs, Place, Shape};
#[cfg(windows)]
pub use pipeline::VideoRates;
use progress::CaptureProgress;
use recovery::Recovery;

use std::fmt::Write as _;
use std::io;
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portos_skydive_core::ids::Epoch;
use portos_skydive_core::time::{MonoTime, NS_PER_S};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_media::clock as media;
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::pace::{Prediction, SendReason};
use portos_skydive_media::{FrameKind, MediaError, MediaSetup, MediaWarnings, MonitorRect};
use portos_skydive_transport::profile::Size;

use super::clock::Waker;
use super::media::{THREAD_NAME, bump, tell_capture};
use super::{MediaCtx, MediaStart};

/// The core's display epoch for the call's first display: the session's own (`Session::start`'s
/// `SessionConfig`), so the first frames need no `DisplayEpoch`.
pub const FIRST_EPOCH: Epoch = Epoch(0);
/// How long building the pipeline waits for the first picture.
pub const FIRST_FRAME_MS: u32 = 3_000;
/// How long [`CaptureLane::spawn`] waits for the pipeline: its first picture, and the devices
/// before it.
pub const BUILD_LIMIT: Duration = Duration::from_secs(10);
/// How long the lane waits before it builds a failed pipeline again.
const REBUILD_PAUSE: Duration = Duration::from_secs(1);
/// The longest the lane sleeps before it looks at the stop flag and the inspect request again.
const SLICE_NS: u64 = 5_000_000;
/// How often the lane looks at the stop flag while it waits for the transport.
const IDLE: Duration = Duration::from_millis(2);
/// The RTP video clock (90 kHz).
const RTP_HZ: u128 = 90_000;

/// One encoded frame, as a [`FrameSource`] hands it over.
#[derive(Debug, Clone, Copy)]
pub struct Frame<'a> {
    /// Stamped once, when the frame was taken; its NTP time is the one in `annex_b`'s STIME SEI.
    pub mark: portos_skydive_media::CaptureMark,
    pub kind: FrameKind,
    pub source: media::MonoTime,
    /// When the pipeline took `source` from capture (for a resent picture, when it first did).
    pub arrived: media::MonoTime,
    pub source_fresh: bool,
    /// Why the pacer sent a context frame; `None` for an inspect.
    pub reason: Option<SendReason>,
    /// A steady slot moved onto a predicted composite.
    pub postponed: bool,
    pub submitted: media::MonoTime,
    pub encoded: media::MonoTime,
    pub accepted: Option<media::MonoTime>,
    pub inspect_selected: Option<media::MonoTime>,
    /// How the display maps onto this picture, in the mark's display epoch.
    pub letterbox: Letterbox,
    /// Annex-B, STIME SEI first. Valid during the callback.
    pub annex_b: &'a [u8],
}

/// What the real lane needs of a capture pipeline: `MediaPipeline` on Windows, a fake in tests.
/// It lives on the lane's thread only.
pub trait FrameSource {
    fn take_change(&mut self) -> Option<portos_skydive_media::change::Change> {
        None
    }
    fn drain_changes(&mut self, closing: bool, emit: &mut dyn FnMut(portos_skydive_media::change::Change)) {
        if !closing && let Some(sample) = self.take_change() {
            emit(sample);
        }
    }
    /// Stamps later marks (and their STIME) with the session's clock.
    fn set_clock(&mut self, clock: media::ClockMap);
    /// Takes and encodes the frame that is due, if any; every access unit that comes out goes to
    /// `on_frame`. An error is fatal for this source: the lane builds a new one.
    ///
    /// # Errors
    /// The pipeline's first error, kept.
    fn step(&mut self, on_frame: &mut dyn FnMut(Frame<'_>)) -> Result<u32, MediaError>;
    /// When the next step has work, on the session's monotonic clock.
    fn next_due(&self) -> media::MonoTime;
    /// Has `wake` called whenever a picture arrives, so the lane steps at once. False when the
    /// source cannot: the lane then wakes only when a frame is due.
    fn arm_wake(&mut self, _wake: Arc<dyn Fn() + Send + Sync>) -> bool {
        false
    }
    /// The outcome of an input's prediction, once each.
    fn take_prediction(&mut self) -> Option<Prediction> {
        None
    }
    /// The encoder that stalled during the last step, if this source supports recovery.
    fn stalled_encoder(&self) -> Option<FrameKind> {
        None
    }
    /// Replaces the stalled encoder, using software directly after a repeat stall.
    ///
    /// # Errors
    /// The replacement encoder failed to open or bind.
    fn restart_encoder(&mut self, _prefer_software: bool) -> Result<(), MediaError> {
        Err(MediaError::Unsupported("encoder recovery"))
    }
    fn request_inspect(&mut self);
    /// A deferred job still belongs to the source. A drained but refused still does not.
    fn inspect_pending(&self) -> bool;
    fn cancel_inspect(&mut self);
    fn request_keyframe(&mut self);
    /// The transform of the next frame of `kind`: its epoch is the source's current one.
    fn letterbox(&self, kind: FrameKind) -> Letterbox;
    /// Where the captured display is on the virtual desktop, and its DPI.
    fn monitor_rect(&self) -> MonitorRect;
    fn warnings(&self) -> MediaWarnings;
    /// What the source set up (its encoders, their settings, the GPU priority); `None` for a
    /// source that has no encoder of its own. Fixed-size: read every step.
    fn setup(&self) -> Option<MediaSetup> {
        None
    }
}

/// The real video lane, its pipeline built and waiting on its own thread for the session to start
/// it. Dropped unstarted (the call failed before its media lane started), it ends that thread,
/// which drops the pipeline, and joins it.
pub struct CaptureLane {
    sizes: (Size, Size),
    start: Option<SyncSender<MediaCtx>>,
    thread: Option<JoinHandle<()>>,
}

/// What the lane's thread reports once it has built its first source: the picture sizes.
type Ready = Result<(Size, Size), MediaError>;

impl CaptureLane {
    /// Starts the lane's thread, which builds its source with `build` (and again with it after the
    /// source fails), and waits until it has: the picture sizes are known when this returns.
    /// `maps` gets each display epoch's transforms; the executor maps commands with it.
    ///
    /// # Errors
    /// `build`'s error (`MediaError::Unsupported`: no capture or encoder on this computer), or an
    /// OS refusal of the thread.
    pub fn spawn<S, B>(build: B, maps: Arc<EpochMaps>) -> Result<Self, MediaError>
    where
        S: FrameSource + 'static,
        B: FnMut() -> Result<S, MediaError> + Send + 'static,
    {
        Self::spawn_within(build, maps, BUILD_LIMIT)
    }

    /// [`Self::spawn`], waiting at most `limit` for the build. Past it the call is refused and the
    /// thread is left to end by itself: its build returns, it finds its start channel closed, and
    /// drops the pipeline on its own thread.
    pub(crate) fn spawn_within<S, B>(build: B, maps: Arc<EpochMaps>, limit: Duration) -> Result<Self, MediaError>
    where
        S: FrameSource + 'static,
        B: FnMut() -> Result<S, MediaError> + Send + 'static,
    {
        let (ready_tx, ready) = sync_channel::<Ready>(1);
        let (start, start_rx) = sync_channel::<MediaCtx>(1);
        // The lane logs where its creator logs (the process's subscriber, or a test's own).
        let log = tracing::dispatcher::get_default(Clone::clone);
        let thread = thread::Builder::new()
            .name(THREAD_NAME.into())
            .spawn(move || tracing::dispatcher::with_default(&log, || lane_thread(build, maps, &ready_tx, &start_rx)))
            .map_err(|e| MediaError::Os { what: "the media thread", message: e.to_string(), code: None })?;
        let ready = ready.recv_timeout(limit);
        let mut lane =
            Self { sizes: (Size { width: 0, height: 0 }, Size { width: 0, height: 0 }), start: Some(start), thread: Some(thread) };
        match ready {
            Ok(Ok(sizes)) => {
                lane.sizes = sizes;
                Ok(lane)
            }
            Ok(Err(e)) => Err(e), // `lane`'s drop joins the thread, which has ended
            Err(RecvTimeoutError::Timeout) => {
                lane.thread = None; // not joined: it ends once its build returns (see above)
                Err(MediaError::Unsupported("the capture pipeline did not start in time"))
            }
            Err(RecvTimeoutError::Disconnected) => {
                Err(MediaError::Unsupported("the media thread failed while it built the capture pipeline"))
            }
        }
    }
}

impl Drop for CaptureLane {
    fn drop(&mut self) {
        drop(self.start.take()); // an unstarted thread ends when its start channel closes
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

impl MediaStart for CaptureLane {
    fn sizes(&self) -> (Size, Size) {
        self.sizes
    }

    fn start(mut self: Box<Self>, ctx: MediaCtx) -> io::Result<JoinHandle<()>> {
        let (Some(start), Some(thread)) = (self.start.take(), self.thread.take()) else {
            return Err(io::Error::other("the capture lane has already started"));
        };
        if start.send(ctx).is_err() {
            let _ = thread.join();
            return Err(io::Error::other("the capture lane's thread ended before the call started it"));
        }
        Ok(thread)
    }
}

fn picture(l: &Letterbox) -> Size {
    Size { width: l.picture.width, height: l.picture.height }
}

/// The lane's thread: builds the source, reports its sizes, waits to be started, then runs.
fn lane_thread<S, B>(mut build: B, maps: Arc<EpochMaps>, ready: &SyncSender<Ready>, start: &Receiver<MediaCtx>)
where
    S: FrameSource,
    B: FnMut() -> Result<S, MediaError>,
{
    // The lane waits on the encoder for every frame: it should wake as soon as a frame is out.
    // Held for the thread's life and reverted on it.
    let raised = crate::edge::platform::TimeCritical::above_normal();
    let source = match build() {
        Ok(s) => s,
        Err(e) => {
            let _ = ready.send(Err(e));
            return;
        }
    };
    let sizes = (picture(&source.letterbox(FrameKind::Context)), picture(&source.letterbox(FrameKind::Inspect)));
    let _ = ready.send(Ok(sizes));
    let Ok(ctx) = start.recv() else { return }; // dropped unstarted
    ctx.counts.set_thread(raised.raised(), raised.unthrottled());
    Real::new(source, build, maps, ctx).run();
    // `raised` drops here, at the end of the thread, which reverts the priority.
}

/// Where a frame's display epoch stands for the core.
/// What to log of the pipeline's warnings: a line once whenever they change. Keyframe give-ups
/// are counted over the call: a new encoder (a display change) or a new pipeline counts from 0.
#[derive(Debug, Default)]
pub(crate) struct WarningLog {
    logged: MediaWarnings,
    /// Give-ups of earlier encoders and pipelines.
    base: u32,
    /// The current encoder's, as last read.
    raw: u32,
}

impl WarningLog {
    /// The line to log for `w`, if the warnings changed since the last line.
    pub(crate) fn observe(&mut self, w: MediaWarnings) -> Option<String> {
        if w.keyframe_give_ups < self.raw {
            self.base = self.base.saturating_add(self.raw);
        }
        self.raw = w.keyframe_give_ups;
        let now = MediaWarnings { dpi_unaware: w.dpi_unaware, keyframe_give_ups: self.base.saturating_add(self.raw) };
        let before = std::mem::replace(&mut self.logged, now);
        if before == now {
            return None;
        }
        let mut line = String::new();
        if now.dpi_unaware != before.dpi_unaware {
            line.push_str(if now.dpi_unaware {
                "the worker is not per-monitor DPI aware: the display's size and DPI are logical, so pictures and coordinates may be off"
            } else {
                "the display is captured at its physical size again"
            });
        }
        if now.keyframe_give_ups != before.keyframe_give_ups {
            if !line.is_empty() {
                line.push_str("; ");
            }
            let _ = write!(line, "the encoder ignored forced keyframes and stopped asking ({} times this call)", now.keyframe_give_ups);
        }
        Some(line)
    }

    /// A new pipeline: its encoder counts from 0.
    pub(crate) fn new_source(&mut self) {
        self.base = self.base.saturating_add(self.raw);
        self.raw = 0;
    }
}

/// A frame copied out of the source's callback, delivered once the step has returned (the source
/// is borrowed during it, and a new epoch's transforms are read from it).
struct Taken {
    timing: portos_skydive_transport::timing::VideoTiming,
    mark: portos_skydive_media::CaptureMark,
    kind: FrameKind,
    letterbox: Letterbox,
    annex_b: Vec<u8>,
}

impl Taken {
    fn of(f: &Frame<'_>) -> Self {
        let timing = portos_skydive_transport::timing::VideoTiming {
            captured: f.source.0,
            marked: f.mark.mono.0,
            arrived: f.arrived.0,
            submitted: f.submitted.0,
            accepted: f.accepted.map(|at| at.0),
            encoded: f.encoded.0,
            inspect_selected: f.inspect_selected.map(|at| at.0),
            inspect_for: None,
            inspect_size: None,
            fresh: f.source_fresh,
            seq: f.mark.seq.0,
            reason: f.reason.map(SendReason::as_str),
            postponed: f.postponed,
        };
        Self { mark: f.mark, kind: f.kind, letterbox: f.letterbox, annex_b: f.annex_b.to_vec(), timing }
    }
}

/// A frame's RTP time: its capture time on the 90 kHz clock, from the session clock's origin.
pub(crate) fn rtp_time(origin: media::MonoTime, mono: media::MonoTime) -> u64 {
    u64::try_from(u128::from(mono.since(origin)) * RTP_HZ / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
}

/// Frames one step takes at most before it hands them on (a context frame, an inspect, and room).
const FRAMES_PER_STEP: usize = 4;

/// Owned by the worker, so replacing either encoder or the whole pipeline cannot reset the budget.
#[derive(Clone, Copy)]
struct PendingInspect {
    request: u64,
    deadline: MonoTime,
    retried: bool,
}

/// The running lane's state, on its thread.
struct Real<S, B> {
    source: Option<S>,
    build: B,
    maps: Arc<EpochMaps>,
    ctx: MediaCtx,
    epochs: Epochs,
    warnings: WarningLog,
    frames: Vec<Taken>,
    /// An inspect taken from the cell whose frame has not left yet.
    pending: Option<PendingInspect>,
    /// Added to a source's frame numbers: a rebuilt source counts from 1 again.
    seq_base: u64,
    last_seq: u64,
    change_seq: u64,
    /// The last rebuild failed (its error is logged once a streak).
    failing: bool,
    progress: CaptureProgress,
    recovery: Recovery,
    /// Ends the lane's wait when a picture arrives, once a source took it.
    waker: Option<Arc<Waker>>,
    armed: bool,
    /// The source's setup as last handed to the counts.
    setup: Option<MediaSetup>,
}

impl<S: FrameSource, B: FnMut() -> Result<S, MediaError>> Real<S, B> {
    fn new(mut source: S, build: B, maps: Arc<EpochMaps>, ctx: MediaCtx) -> Self {
        source.set_clock(ctx.clock.media);
        let frames = Vec::with_capacity(FRAMES_PER_STEP);
        let mut real = Self {
            source: Some(source),
            build,
            maps,
            ctx,
            epochs: Epochs::default(),
            warnings: WarningLog::default(),
            frames,
            pending: None,
            seq_base: 0,
            last_seq: 0,
            change_seq: 0,
            failing: false,
            progress: CaptureProgress::default(),
            recovery: Recovery::default(),
            waker: Waker::new().ok().map(Arc::new),
            armed: false,
            setup: None,
        };
        if let Some(source) = &mut real.source {
            real.armed = Self::arm(real.waker.as_ref(), source);
        }
        real
    }

    /// Lets `source` end the lane's wait when a picture arrives.
    fn arm(waker: Option<&Arc<Waker>>, source: &mut S) -> bool {
        let Some(waker) = waker else { return false };
        let waker = Arc::clone(waker);
        source.arm_wake(Arc::new(move || waker.wake()))
    }

    fn stopped(&self) -> bool {
        self.ctx.stop.load(Ordering::Acquire)
    }

    fn run(mut self) {
        // Frames before DTLS is up would only fill the link (and the first keyframe would be lost).
        while !self.ctx.signals.connected.load(Ordering::Acquire) {
            if self.stopped() {
                return;
            }
            thread::sleep(IDLE); // pacing while the transport comes up, not a wait in a test
        }
        while !self.stopped() {
            match self.source.take() {
                Some(source) => {
                    if !self.turn(source) {
                        break; // the link or the loop is gone
                    }
                }
                None => self.rebuild(),
            }
        }
        if let Some(mut source) = self.source.take() {
            self.observe_changes(&mut source, true);
        }
        self.finish_stall();
    }

    fn finish_stall(&mut self) {
        if let Some(stalled) = self.progress.stalled.take() {
            self.ctx.counts.stalls.observe(self.ctx.time.now().saturating_since(stalled));
        }
    }

    /// One step of `source` and the delivery of what came out. False when the link or the loop
    /// has gone.
    fn turn(&mut self, mut source: S) -> bool {
        if self.ctx.signals.keyframe.swap(false, Ordering::AcqRel) {
            source.request_keyframe();
        }
        self.take_inspect(&mut source);
        let mut frames = std::mem::take(&mut self.frames);
        let began = self.ctx.time.now();
        // The media scheduler uses zero to make an inspect due immediately.
        let due = match source.next_due().0 {
            0 => began,
            due => MonoTime(due),
        };
        let stepped = source.step(&mut |f| frames.push(Taken::of(&f)));
        self.expire_inspect(&mut source);
        let alive = frames.drain(..).all(|f| self.deliver(&mut source, f));
        self.observe_changes(&mut source, false);
        self.observe_predictions(&mut source);
        self.frames = frames;
        self.progress.stepped(due, began, stepped.is_err());
        if let Some(line) = self.warnings.observe(source.warnings()) {
            tracing::warn!("skydive media: {line}");
        }
        self.observe_setup(&source);
        self.ctx.counts.inspects_coalesced.store(self.ctx.inspect.coalesced(), Ordering::Relaxed);
        match stepped {
            Ok(_) if alive => {
                // A consumed job without a delivered still (e.g. no SPS/PPS) needs a retry.
                if self.pending.is_some() && !source.inspect_pending() {
                    self.retry_inspect(&mut source);
                }
                self.wait(source.next_due(), &mut source);
                self.source = Some(source);
            }
            Err(e @ MediaError::EncoderStalled(_)) if alive && self.recover_encoder(&mut source, &e) => {
                self.source = Some(source);
            }
            other => {
                self.observe_changes(&mut source, true);
                if alive && let Err(e) = other {
                    tracing::warn!("skydive media: screen capture failed ({e}); restarting it");
                }
            }
        }
        alive
    }

    /// Hands a changed setup (a new pipeline or encoder) to the counts, and logs it once.
    fn observe_setup(&mut self, source: &S) {
        let setup = source.setup();
        if setup == self.setup {
            return;
        }
        self.setup = setup;
        self.ctx.counts.set_setup(setup);
        if let Some(s) = &setup {
            tracing::info!("skydive media: {}", super::media::setup_line(s));
        }
    }

    /// Takes the loop's inspect request, if there is one and none is pending.
    fn take_inspect(&mut self, source: &mut S) -> bool {
        self.expire_inspect(source);
        if self.pending.is_some() {
            return false;
        }
        let Some((request, deadline)) = self.ctx.inspect.take() else { return false };
        if self.ctx.time.now() >= deadline {
            return false;
        }
        self.pending = Some(PendingInspect { request, deadline, retried: false });
        source.request_inspect();
        true
    }

    fn expire_inspect(&mut self, source: &mut S) {
        if self.pending.is_some_and(|p| self.ctx.time.now() >= p.deadline) {
            self.pending = None;
            source.cancel_inspect();
        }
    }

    /// Sleeps until `due`, in slices: a stop, an inspect request or (once armed) an arriving
    /// picture ends it early.
    fn wait(&mut self, due: media::MonoTime, source: &mut S) {
        while !self.stopped() && !self.take_inspect(source) {
            let now = self.ctx.time.now();
            if now.0 >= due.0 {
                return;
            }
            let until = due.0.min(now.0.saturating_add(SLICE_NS));
            match &self.waker {
                Some(waker) if self.armed => {
                    if waker.wait(until - now.0) {
                        return;
                    }
                }
                _ => self.ctx.time.sleep_until(MonoTime(until)),
            }
        }
    }

    /// Builds a new source after the last one failed; after a failed build, waits
    /// [`REBUILD_PAUSE`] (or until stopped). Only an unexpired still with a retry left is reissued.
    fn rebuild(&mut self) {
        match (self.build)() {
            Ok(mut source) => {
                source.set_clock(self.ctx.clock.media);
                self.retry_inspect(&mut source);
                self.epochs.new_source();
                self.recovery.require_idr(FrameKind::Context);
                self.recovery.require_idr(FrameKind::Inspect);
                self.warnings.new_source();
                self.armed = Self::arm(self.waker.as_ref(), &mut source);
                self.seq_base = self.last_seq;
                self.failing = false;
                bump(&self.ctx.counts.restarts);
                tracing::info!("skydive media: screen capture restarted");
                self.source = Some(source);
            }
            Err(e) => {
                if !std::mem::replace(&mut self.failing, true) {
                    tracing::warn!("skydive media: screen capture could not restart ({e}); trying again every second");
                }
                let until = self.ctx.time.now().saturating_add_ns(u64::try_from(REBUILD_PAUSE.as_nanos()).unwrap_or(u64::MAX));
                while !self.stopped() && self.ctx.time.now() < until {
                    self.ctx.time.sleep_until(MonoTime(until.0.min(self.ctx.time.now().0.saturating_add(SLICE_NS))));
                }
            }
        }
    }
}

#[cfg(any(test, feature = "test-util"))]
pub mod fake;
#[cfg(test)]
mod tests;
