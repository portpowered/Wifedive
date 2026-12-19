//! The Windows media pipeline: capture → GPU scale to NV12 → H.264 with the
//! STIME SEI, driven by the frame scheduler. One thread calls [`MediaPipeline::step`]
//! (when a picture arrives, see [`MediaPipeline::on_arrival`], and when a frame is due);
//! every frame gets its [`CaptureMark`] once, when it is taken, and the same
//! mark comes out with its access unit.
//!
//! The pictures are fitted to the captured display ([`crate::geom`]): the
//! encoders are made at the fitted sizes, each at the lowest level that fits
//! (`Pacing::level`, from `video_max_fps`), and made again when a display change changes them.
//! Keyframes come only from events (the first frame, an inspect, a display
//! change, a new encoder, [`MediaPipeline::request_keyframe`] for PLI/FIR),
//! never periodically; an asked-for IDR is asked again until one comes out.
//!
//! Steady state allocates nothing on the Rust heap: the NV12 surfaces, the
//! encoder's input samples and the output buffer are made once; `WinRT` and
//! Media Foundation objects are reference counted by the system.

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::Media::MediaFoundation::IMFDXGIDeviceManager;

use crate::capture::{DisplayCapture, Gpu, Scaler, describe, resolve};
use crate::change::AvatarCell;
use crate::clock::{self, ClockMap, MonoTime};
use crate::encode::{EncodeParams, EncoderInfo, H264Encoder, MfRuntime, device_manager};
use crate::flow::{Full, StreamGate, SurfaceRing};
use crate::geom::Letterbox;
use crate::pace::{InputHint, PacedFrame, Prediction, SendReason};
use crate::schedule::{FrameJob, FrameScheduler, InflightMarks, KeyframeLatch};
use crate::setup::{CaptureSetup, MediaSetup};
use crate::{
    CONTEXT_BITRATE, CaptureMark, Epoch, Fatal, FrameKind, INSPECT_BITRATE, MediaError, MediaWarnings, MonitorChoice, MonitorRect, Size,
    display_changed,
};

use recovery::EncoderDevice;

/// The GOP size the encoders are given: the largest there is, so they never
/// put in an IDR of their own. Keyframes are asked for only on events.
const NO_PERIODIC_IDR: u32 = u32::MAX;

/// A lane whose new encoder failed to open. Not reached through `step`: the
/// failed reopen's own error is kept and returned instead (see `step`).
const NO_ENCODER: &str = "the lane's encoder could not be reopened";

/// How long one step waits for the encoder by default.
pub const ENCODE_WAIT_MS: u32 = 500;
/// The encoded-output buffer kept across steps: room for an inspect IDR without growing.
const OUT_CAPACITY: usize = 4 << 20;
/// Change readings kept between the lane's drains: a few pictures per step at a high refresh rate.
const CHANGES_CAPACITY: usize = 16;

mod config;
pub use config::MediaConfig;

/// What runs.
#[derive(Debug, Clone)]
pub struct PipelineInfo {
    pub adapter: String,
    pub display: Size,
    pub context: EncoderInfo,
    pub inspect: EncoderInfo,
}

/// One encoded frame, as it goes to the RTP packetizer.
#[derive(Debug, Clone, Copy)]
pub struct EncodedFrame<'a> {
    pub mark: CaptureMark,
    pub kind: FrameKind,
    pub idr: bool,
    pub size: Size,
    /// How the display maps onto this picture (for W9's coordinate mapping).
    pub letterbox: Letterbox,
    /// Annex-B: STIME SEI first, SPS normalised to 4200 + the lane's level. Valid during the callback.
    pub annex_b: &'a [u8],
    /// When the encoder gave it back.
    pub encoded_at: MonoTime,
    pub submitted_at: MonoTime,
    pub accepted_at: Option<MonoTime>,
    pub inspect_selected_at: Option<MonoTime>,
    /// The source picture's own time (earlier than `mark.mono` if repeated).
    pub source: MonoTime,
    /// When the pipeline took the source picture from capture (for a resent picture, when it
    /// first did).
    pub arrived_at: MonoTime,
    /// The picture arrived from capture for this frame (else it was resent).
    pub source_fresh: bool,
    /// Why the pacer sent a context frame (`None` for an inspect).
    pub reason: Option<SendReason>,
    /// A steady slot moved for a predicted change.
    pub postponed: bool,
}

#[derive(Debug, Clone, Copy)]
struct Pending {
    mark: CaptureMark,
    source: MonoTime,
    arrived_at: MonoTime,
    fresh: bool,
    submitted_at: MonoTime,
    accepted_at: Option<MonoTime>,
    inspect_selected_at: Option<MonoTime>,
    letterbox: Letterbox,
    send: Option<PacedFrame>,
}

/// The held capture picture a job encodes.
struct Picture {
    texture: ID3D11Texture2D,
    /// Its composition time.
    source: MonoTime,
    /// When it was taken from capture.
    arrived: MonoTime,
}

const INFLIGHT: usize = 16;
const SURFACES: usize = 4;

/// What a lane needs to make its encoder.
struct Encoding<'a> {
    gpu: &'a Gpu,
    manager: &'a IMFDXGIDeviceManager,
    config: &'a MediaConfig,
}

struct Lane<D: EncoderDevice> {
    kind: FrameKind,
    params: EncodeParams,
    // Drop order: the encoder (it holds samples of the scaler's surfaces) first.
    // `None` only while it is being replaced (the old one goes before the new
    // one opens), or if opening the new one failed.
    encoder: Option<D::Encoder>,
    info: EncoderInfo,
    scaler: D::Scaler,
    letterbox: Letterbox,
    inflight: InflightMarks<Pending, INFLIGHT>,
    /// Which surfaces are still inside the encoder.
    ring: SurfaceRing<SURFACES>,
    /// The SPS level written into this lane's stream.
    level: u8,
    keyframe: KeyframeLatch,
}

impl Lane<WindowsCapture> {
    /// An encoder at `kind`'s picture size for `display`, and its scaler.
    fn open(with: &Encoding<'_>, display: Size, dpi_scale: f64, epoch: Epoch, kind: FrameKind) -> Result<Self, MediaError> {
        let config = with.config;
        let letterbox = Letterbox::new(display, kind, dpi_scale, epoch);
        let size = letterbox.picture;
        // The most frames a second the pacer sends (`video_max_fps`), and the lowest level that
        // fits the picture at that rate; the SPS is rewritten to the same level.
        let fps = config.pacing.encoder_fps();
        let level = config.pacing.level(size);
        let bitrate = match kind {
            FrameKind::Context => config.context_bitrate,
            FrameKind::Inspect => config.inspect_bitrate,
        };
        let params = EncodeParams {
            size,
            fps,
            bitrate,
            gop: NO_PERIODIC_IDR,
            level: Some(u32::from(level)),
            wait_ms: config.encode_wait_ms,
            quality_vs_speed: Some(config.quality_vs_speed),
        };
        let mut encoder = H264Encoder::new(with.gpu, with.manager, params, config.hardware)?;
        let scaler = Scaler::new(with.gpu, display, size, SURFACES)?;
        encoder.bind(with.gpu, scaler.surfaces())?;
        Ok(Self {
            kind,
            params,
            info: encoder.info,
            encoder: Some(encoder),
            scaler,
            letterbox,
            inflight: InflightMarks::default(),
            ring: SurfaceRing::default(),
            level,
            keyframe: KeyframeLatch::default(),
        })
    }

    /// The display changed: a new scaler, and a new encoder (reconfigure) if
    /// the picture size changed with it. Returns whether the encoder is new.
    fn rescale(&mut self, with: &Encoding<'_>, display: Size, dpi_scale: f64, epoch: Epoch) -> Result<bool, MediaError> {
        let letterbox = Letterbox::new(display, self.kind, dpi_scale, epoch);
        if letterbox.picture != self.letterbox.picture {
            // The old encoder goes first: GeForce cards allow only a few
            // NVENC sessions at once, and the other lane holds one too.
            self.encoder = None;
            *self = Self::open(with, display, dpi_scale, epoch, self.kind)?;
            return Ok(true);
        }
        self.scaler = Scaler::new(with.gpu, display, letterbox.picture, SURFACES)?;
        self.letterbox = letterbox;
        // Frames still inside the encoder hold the old surfaces and samples.
        self.ring.release_all();
        let surfaces = self.scaler.surfaces();
        self.encoder.as_mut().ok_or(MediaError::Unsupported(NO_ENCODER))?.bind(with.gpu, surfaces)?;
        Ok(false)
    }
}

mod recovery;

pub struct WindowsCapture {
    reduction: Option<crate::capture::change::Reduction>,
    changes: std::collections::VecDeque<crate::change::Change>,
    capture: DisplayCapture,
    /// The capture method asked for and the one running.
    capture_setup: CaptureSetup,
    manager: IMFDXGIDeviceManager,
    gpu: Gpu,
    monitor: HMONITOR,
    _mf: MfRuntime,
}

/// Capture of one display and the two encoders (context, inspect).
pub struct MediaPipeline<D: EncoderDevice> {
    // Field order is drop order: encoders, then capture, then the device,
    // then Media Foundation.
    context: Lane<D>,
    inspect: Lane<D>,
    device: D,
    scheduler: FrameScheduler,
    gate: StreamGate,
    config: MediaConfig,
    rect: MonitorRect,
    epoch: Epoch,
    last_mono: MonoTime,
    /// The captured size was not the monitor's: not per-monitor DPI aware.
    dpi_unaware: bool,
    /// Which encode job failed, if it can be retried on a replacement encoder.
    stalled: Option<FrameJob>,
    /// The first step error, kept until encoder recovery or replacement of the pipeline.
    fatal: Fatal,
    out: Vec<u8>,
    /// The composition time of the newest picture encoded: a later one is fresh.
    last_source: MonoTime,
    /// Capture rebuilt its pool at a new display size since the last frame.
    resized: bool,
    /// Clicks and key presses the executor injected.
    input: Option<std::sync::Arc<InputHint>>,
    /// Where our own avatar's windows are: their tiles are left out of change detection.
    avatar: Option<std::sync::Arc<AvatarCell>>,
}

impl MediaPipeline<WindowsCapture> {
    /// Starts capture of `config.monitor` and opens both encoders at the
    /// pictures fitted to it. Waits up to `first_frame_ms` for the first
    /// picture. Marks are stamped with `config.clock`, never a clock of
    /// the pipeline's own.
    pub fn new(config: MediaConfig, first_frame_ms: u32) -> Result<Self, MediaError> {
        let mf = MfRuntime::start()?;
        let (monitor, rect) = resolve(config.monitor)?;
        let gpu = Gpu::for_monitor(monitor, config.gpu_priority)?;
        let (capture, capture_setup, first) = DisplayCapture::start(&gpu, monitor, config.capture, first_frame_ms)?;
        let mut scheduler = FrameScheduler::new(config.pacing);
        scheduler.nominal_refresh(crate::capture::refresh_ns(monitor));
        scheduler.arrived(first, clock::now());
        let display = capture.size();
        let manager = device_manager(&gpu)?;
        let epoch = Epoch(1);
        let with = Encoding { gpu: &gpu, manager: &manager, config: &config };
        // A per-monitor DPI-aware (V2) process sees the monitor in the
        // physical pixels capture delivers; otherwise rect and DPI are logical.
        let dpi_unaware = (display.width, display.height) != (rect.width, rect.height);
        let context = Lane::open(&with, display, rect.scale(), epoch, FrameKind::Context)?;
        let inspect = Lane::open(&with, display, rect.scale(), epoch, FrameKind::Inspect)?;
        Ok(Self {
            context,
            inspect,
            device: WindowsCapture {
                reduction: crate::capture::change::Reduction::new(&gpu, display),
                changes: std::collections::VecDeque::with_capacity(CHANGES_CAPACITY),
                capture,
                capture_setup,
                manager,
                gpu,
                monitor,
                _mf: mf,
            },
            scheduler,
            gate: StreamGate::default(),
            config,
            rect,
            epoch,
            last_mono: MonoTime(0),
            dpi_unaware,
            stalled: None,
            fatal: Fatal::default(),
            out: Vec::with_capacity(OUT_CAPACITY),
            last_source: MonoTime(0),
            resized: false,
            input: None,
            avatar: None,
        })
    }

    /// Calls `wake` from a system thread whenever capture delivers a picture, so the caller can
    /// step at once instead of at its next due time.
    ///
    /// # Errors
    /// Windows refused the handler.
    pub fn on_arrival(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Result<(), MediaError> {
        self.device.capture.on_arrival(wake)
    }

    /// Where the executor notes the input it injects (the pacer predicts the change of a click or
    /// a key press, holds steady frames after any input so its change finds the slot free, and
    /// sends the first picture after it without waiting for its reading).
    pub fn set_input_hint(&mut self, hint: std::sync::Arc<InputHint>) {
        self.input = Some(hint);
    }

    /// Where the edge keeps our own avatar's windows. Their tiles are left out of every change
    /// reading, and a picture with no changed tile outside them is not a change for the pacer (it
    /// goes out as a steady frame; nothing is left out of the pictures sent).
    pub fn set_avatar(&mut self, avatar: std::sync::Arc<AvatarCell>) {
        self.avatar = Some(avatar);
    }

    /// The outcome of the latest input's prediction, once.
    pub fn take_prediction(&mut self) -> Option<Prediction> {
        self.scheduler.take_prediction()
    }

    /// The display's refresh period, once the composition times showed it.
    #[must_use]
    pub fn refresh_ns(&self) -> Option<u64> {
        self.scheduler.refresh_ns()
    }

    #[must_use]
    pub fn take_change(&mut self) -> Option<crate::change::Change> {
        self.device.changes.pop_front()
    }

    /// Retire outstanding diagnostics once, without waiting for a GPU fence.
    pub fn finish_changes(&mut self) {
        if let Some(mut reduction) = self.device.reduction.take() {
            reduction.drain(&self.device.gpu, &mut self.device.changes);
        }
    }

    #[must_use]
    pub fn info(&self) -> PipelineInfo {
        PipelineInfo {
            adapter: self.device.gpu.adapter.clone(),
            display: self.device.capture.size(),
            context: self.context.info,
            inspect: self.inspect.info,
        }
    }

    /// What took effect: both encoders (name, settings accepted and refused, MMCSS), the device's
    /// GPU priority and the capture method. Fixed-size: the lane reads it every step without
    /// allocating.
    #[must_use]
    pub fn setup(&self) -> MediaSetup {
        MediaSetup {
            context: self.context.info,
            inspect: self.inspect.info,
            gpu_priority: self.device.gpu.priority,
            capture: self.device.capture_setup,
        }
    }

    /// What the worker should log once when it changes.
    #[must_use]
    pub fn warnings(&self) -> MediaWarnings {
        MediaWarnings { dpi_unaware: self.dpi_unaware, keyframe_give_ups: self.context.keyframe.gave_up() }
    }

    /// The session clock the marks' NTP times come from (the one given in
    /// the config).
    #[must_use]
    pub fn clock(&self) -> ClockMap {
        self.config.clock
    }

    /// Stamps the marks of later frames with `clock`: the worker builds the
    /// pipeline before the call, to learn its picture sizes, and hands it
    /// the session's clock once the call samples it, before the first step.
    pub fn set_clock(&mut self, clock: ClockMap) {
        self.config.clock = clock;
    }

    /// Where the captured display is on the virtual desktop, and its DPI
    /// (for the coordinate mapper and the display grant). Refreshed when the
    /// display changes.
    #[must_use]
    pub fn monitor_rect(&self) -> MonitorRect {
        self.rect
    }

    /// The transform of the next frame of `kind`.
    #[must_use]
    pub fn letterbox(&self, kind: FrameKind) -> Letterbox {
        match kind {
            FrameKind::Context => self.context.letterbox,
            FrameKind::Inspect => self.inspect.letterbox,
        }
    }

    /// Asks for one inspect frame (an IDR still) at the next step.
    pub fn request_inspect(&mut self) {
        self.scheduler.request_inspect();
    }

    /// True if the scheduler deferred the still before it reached the encoder.
    #[must_use]
    pub fn inspect_pending(&self) -> bool {
        self.scheduler.inspect_pending()
    }

    /// Withdraw a deferred still when the requesting command times out.
    pub fn cancel_inspect(&mut self) {
        self.scheduler.cancel_inspect();
    }

    /// Asks for a context IDR (the receiver sent PLI or FIR).
    pub fn request_keyframe(&mut self) {
        self.scheduler.force_idr();
    }

    /// When the next step has work.
    #[must_use]
    pub fn next_due(&self) -> MonoTime {
        self.scheduler.next_due()
    }

    /// The display changed (its size, origin or DPI; now at `rect`): a new
    /// epoch, new scalers (and encoders, if the picture sizes changed), and an IDR.
    fn display_changed(&mut self, rect: MonitorRect) -> Result<(), MediaError> {
        self.finish_changes();
        self.epoch = Epoch(self.epoch.0 + 1);
        self.rect = rect;
        let (size, scale, epoch) = (self.device.capture.size(), self.rect.scale(), self.epoch);
        let with = Encoding { gpu: &self.device.gpu, manager: &self.device.manager, config: &self.config };
        self.device.reduction = crate::capture::change::Reduction::new(&self.device.gpu, size);
        for lane in [&mut self.context, &mut self.inspect] {
            if lane.rescale(&with, size, scale, epoch)? {
                self.gate.replace_lane(lane.kind);
            }
        }
        self.scheduler.nominal_refresh(crate::capture::refresh_ns(self.device.monitor));
        self.scheduler.force_idr();
        Ok(())
    }

    /// Takes every picture capture delivered since the last step: each tells the pacer its
    /// composition time and goes to change detection, so a change is stamped with the composite
    /// that first showed it. Readings the GPU finished go to the lane.
    fn take_pictures(&mut self, now: MonoTime) -> Result<(), MediaError> {
        // A copy of a few rects under an uncontended lock: no system call on this thread.
        let exclude = self.avatar.as_ref().map_or(0, |a| a.get().tiles(self.rect));
        let WindowsCapture { reduction, changes, capture, gpu, .. } = &mut self.device;
        let (epoch, scheduler) = (self.epoch.0, &mut self.scheduler);
        // Without readings nothing is classified: every picture is a change.
        scheduler.classify(exclude != 0 && reduction.is_some());
        if let Some(r) = reduction.as_mut() {
            r.exclude(exclude);
        }
        let latest = capture.latest_each(&mut |texture, time, pointer_only| {
            if pointer_only {
                scheduler.pointer_arrived(time, now);
            } else {
                scheduler.arrived(time, now);
            }
            match reduction {
                Some(r) => r.sample(gpu, texture, time.0, epoch, changes),
                None => changes.push_back(crate::change::Change { source_ns: time.0, epoch, dropped: 1, ..Default::default() }),
            }
        })?;
        // `None` once a picture is held: the pool was rebuilt at a new display size.
        self.resized |= latest.is_none();
        if let Some(r) = reduction {
            r.poll(gpu, changes);
        }
        // `step` cleared the readings: these are this step's, oldest first.
        for c in changes.iter() {
            scheduler.classified(MonoTime(c.source_ns), c.still);
        }
        Ok(())
    }

    /// The newest picture for `job`, or `None` if there is none yet or the
    /// display just changed; the job is then put back (its forced IDR or
    /// inspect moves to the next frame).
    fn picture(&mut self, job: FrameJob) -> Result<Option<Picture>, MediaError> {
        let display = self.device.capture.size();
        // The texture is a reference-counted COM pointer: cloning it does not allocate.
        let latest = self.device.capture.latest()?.map(|l| Picture { texture: l.texture.clone(), source: l.time, arrived: l.arrived });
        // Two system calls, no allocation. A monitor that is gone keeps its
        // last rect: capture of it ends on its own.
        let rect = describe(self.device.monitor).map_or(self.rect, |(r, _)| r);
        let made_for = (self.context.letterbox.display, self.rect);
        let resized = std::mem::take(&mut self.resized) || latest.is_none();
        let changed = resized || self.device.capture.size() != display || display_changed(made_for, (display, rect));
        if changed {
            self.display_changed(rect)?;
        }
        let picture = latest.filter(|_| !changed);
        if picture.is_none() {
            self.scheduler.put_back(job);
        }
        Ok(picture)
    }

    /// Takes and encodes the frame that is due, if any, and hands every
    /// access unit that comes out to `on_frame`. Returns how many came out.
    ///
    /// An error is fatal for this pipeline: a step can fail half-way (an
    /// encoder reopen on a display change, a lost device), so every later
    /// step returns the same error at once and does nothing. The caller drops
    /// the pipeline and builds a new one unless it can reopen a stalled encoder.
    pub fn step(&mut self, on_frame: &mut dyn FnMut(EncodedFrame<'_>)) -> Result<u32, MediaError> {
        self.device.changes.clear();
        let mut fatal = std::mem::take(&mut self.fatal);
        let result = fatal.run(|| self.step_once(on_frame));
        self.fatal = fatal;
        result
    }

    fn step_once(&mut self, on_frame: &mut dyn FnMut(EncodedFrame<'_>)) -> Result<u32, MediaError> {
        let now = clock::now();
        // The input first: a slot due now may be the one its prediction moves, and a picture that
        // arrived after it skips its reading's wait.
        if let Some(hint) = &self.input {
            // A move first: the server moves the pointer onto its target just before it clicks.
            if let Some(at) = hint.take_move() {
                self.scheduler.input_move(at);
            }
            if let Some(at) = hint.take() {
                self.scheduler.input(at);
            }
            if let Some(at) = hint.take_step() {
                self.scheduler.input_step(at);
            }
        }
        self.take_pictures(now)?;
        let Some(job) = self.scheduler.poll(now) else { return Ok(0) };
        let Some(picture) = self.picture(job)? else { return Ok(0) };
        let fresh = picture.source > self.last_source;
        self.stalled = Some(job);
        let result = self.encode_job(job, picture, fresh, now, on_frame);
        if !matches!(result, Err(MediaError::EncoderStalled(_))) {
            self.stalled = None;
        }
        result
    }

    fn encode_job(
        &mut self,
        job: FrameJob,
        Picture { texture, source, arrived }: Picture,
        fresh: bool,
        now: MonoTime,
        on_frame: &mut dyn FnMut(EncodedFrame<'_>),
    ) -> Result<u32, MediaError> {
        let inspect_selected_at = (job.kind == FrameKind::Inspect).then(clock::now);
        let lane = match job.kind {
            FrameKind::Context => &mut self.context,
            FrameKind::Inspect => &mut self.inspect,
        };
        let encoder = lane.encoder.as_mut().ok_or(MediaError::Unsupported(NO_ENCODER))?;
        let Lane { kind, scaler, letterbox, inflight, ring, level, keyframe, .. } = lane;
        let mut sink = Sink {
            kind: *kind,
            level: *level,
            ring,
            inflight,
            keyframe,
            gate: &mut self.gate,
            scheduler: &mut self.scheduler,
            out: &mut self.out,
            on_frame,
            own: None,
            own_out: false,
            error: None,
        };
        let mut produced = 0;
        let Some((index, drained)) = take_surface(encoder, &mut sink, job, &mut produced)? else {
            return sink.finish(produced);
        };
        let force_idr = job.force_idr || drained;
        // Stamped once: a new picture at its composition time, a resent one
        // now. Capture's composition time is never after the picture arrived,
        // so a mark is never later than its taking, except that marks are at
        // least 1 ms apart, so the encoder's sample times (100 ns) and the
        // marks' NTP milliseconds both strictly rise.
        let mono = if fresh { source.min(now) } else { now }.mark_after(self.last_mono);
        self.last_mono = mono;
        let mark = CaptureMark::new(&self.config.clock, job.seq, mono, self.epoch, job.kind == FrameKind::Inspect);
        scaler.scale(&self.device.gpu, &texture, index)?;
        let surface = scaler.surfaces().nth(index).cloned().ok_or(MediaError::Unsupported("no scaled surface"))?;
        let time = mono.as_100ns();
        let pending = Pending {
            mark,
            source,
            arrived_at: arrived,
            fresh,
            submitted_at: clock::now(),
            accepted_at: None,
            inspect_selected_at,
            letterbox: *letterbox,
            send: job.send,
        };
        sink.submitted(index, time, pending, force_idr);
        self.last_source = self.last_source.max(source);
        // An inspect frame is drained out at once: nothing of it may come out
        // later, across the context IDR that follows it.
        let drain = job.kind == FrameKind::Inspect;
        produced += sink.encode(encoder, &self.device.gpu, index, &surface, time, force_idr)?;
        if drain {
            // Drained: the encoder holds nothing of this lane any more.
            sink.forget_lane();
            if sink.error.is_none() && !sink.own_out {
                return Err(MediaError::EncoderStalled("the inspect frame did not come out of the drained encoder"));
            }
        }
        sink.finish(produced)
    }
}

/// A surface the encoder does not hold, and whether the encoder was drained
/// to get it; `None` if the frame is skipped.
///
/// If all are held, first take the output the encoder already has (it may
/// have come after its step). If still all are held, skip the frame (what it
/// carried, an IDR or an inspect, moves on to the next), until `MAX_SKIPS`
/// in a row: then the encoder is stuck or deeper than the ring, and is
/// drained (a Timeout if it cannot be), which restarts its stream.
fn take_surface(
    encoder: &mut H264Encoder,
    sink: &mut Sink<'_>,
    job: FrameJob,
    produced: &mut u32,
) -> Result<Option<(usize, bool)>, MediaError> {
    if let Some(index) = sink.ring.acquire() {
        return Ok(Some((index, false)));
    }
    *produced += encoder.collect(&mut |data, t| {
        sink.accept(data, t);
        Ok(())
    })?;
    if let Some(index) = sink.ring.acquire() {
        return Ok(Some((index, false)));
    }
    match sink.ring.full() {
        Full::Skip => {
            sink.scheduler.put_back(job);
            Ok(None)
        }
        Full::Drain => {
            *produced += encoder.drain(&mut |data, t| {
                sink.accept(data, t);
                Ok(())
            })?;
            sink.forget_lane();
            let index = sink.ring.acquire().ok_or(MediaError::Unsupported("no surface after draining the encoder"))?;
            Ok(Some((index, true)))
        }
    }
}

mod sink;
use sink::Sink;

#[cfg(test)]
mod tests;
