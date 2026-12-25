//! A fake capture pipeline for the real lane's tests (feature `test-util`; the crate's own tests
//! enable it), and the rig that starts a lane on it as a session would. The fake writes a real
//! STIME SEI from each mark, as `MediaPipeline` does; the test steers it through its [`Script`].
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::missing_panics_doc, clippy::must_use_candidate, missing_docs)]

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portos_skydive_core::input::{CaptureMark, InputKind};
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_media::clock as media;
use portos_skydive_media::flow::reopen_encoder as media_reopen;
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::stime::Stime;
use portos_skydive_media::{
    Epoch as MediaEpoch, FrameKind, FrameSeq as MediaSeq, MediaError, MediaWarnings, MonitorRect, Size as MediaSize,
};
use portos_skydive_transport::transport::Outbound;

use super::{CaptureLane, Frame, FrameSource};
use crate::clock::SessionClock;
use crate::edge::input::ReleaseHandle;
use crate::edge::{InspectCell, LoopClock, ManualClock, MediaCounts, MediaCtx, MediaSignals, MediaStart, MediaStats, OsClock};
use crate::rings::{RingRx, Rings, Senders, Stamped};

/// How long a rig waits for what it expects.
pub const LIMIT: Duration = Duration::from_secs(15);

/// A slice NAL (non-IDR) after the SEI, so the access unit looks like one.
const SLICE: [u8; 6] = [0, 0, 0, 1, 0x41, 0x9a];
// Baseline SPS and PPS from the recorded stream, plus a fake slice.
pub(super) const IDR: &[u8] =
    &[0, 0, 0, 1, 0x27, 0x42, 0x00, 0x1e, 0xab, 0x40, 0x50, 0x17, 0xfc, 0xa8, 0, 0, 0, 1, 0x28, 0xce, 0x3c, 0x80, 0, 0, 0, 1, 0x65, 0x9a];

/// The fake display: a 1080p monitor at 100 % scaling.
const DISPLAY: (u32, u32) = (1920, 1080);
/// How soon the fake pipeline is due again, unless [`Script::due_ns`] says otherwise.
const DUE_NS: u64 = media::NS_PER_MS;
/// The product's frame interval, for [`Script::due_ns`].
pub const LIVE_DUE_NS: u64 = 1_000_000_000 / portos_skydive_media::CONTEXT_FPS as u64;
/// The fake rig's rings: room for every frame a test makes.
const RING_CAP: usize = 4096;

/// What the test tells the fake pipeline, and what the fake reports back.
#[derive(Debug)]
pub struct Script {
    pub change: Option<portos_skydive_media::change::Change>,
    /// Synthetic deferred observations available only on source retirement.
    pub pending_changes: Vec<portos_skydive_media::change::Change>,
    pub display: (u32, u32),
    pub dpi: u32,
    pub epoch: u32,
    pub seq: u64,
    pub last_mono: media::MonoTime,
    /// A reused source texture, even while the access unit and its wire mark keep changing.
    pub reuse_source: Option<media::MonoTime>,
    pub manual_time: Option<Arc<ManualClock>>,
    /// How soon after a frame the next is due: a frame a millisecond unless a test sets it. A whole
    /// call that goes on for a while wants [`LIVE_DUE_NS`]: at a thousand frames a second, a
    /// transport thread a loaded machine holds up for a quarter of a second has a full link, which
    /// ends the call.
    pub due_ns: u64,
    pub clock: Option<media::ClockMap>,
    pub inspect: bool,
    pub keyframes: u32,
    pub encoder: EncoderScript,
    /// The next step fails (once).
    pub fail: bool,
    /// The step after an inspect is asked for fails (once), before it makes the inspect frame.
    pub fail_on_inspect: bool,
    pub inspect_stamp: Option<u64>,
    pub refused_stills: u32,
    /// The next build fails this many times.
    pub build_failures: u32,
    pub builds: u32,
    /// The next step first lets out a frame of this (older) epoch, as an encoder that still held one.
    pub lagging: Option<u32>,
    /// Overrides the reported display width of the inspect picture.
    pub inspect_width: Option<u32>,
    pub warnings: MediaWarnings,
    /// The threads fakes were dropped on.
    pub dropped_on: Vec<String>,
    pub h264: H264,
}

#[derive(Debug)]
pub enum H264 {
    /// A STIME and short dummy slice for context frames. Inspects always use the fitted SPS.
    Stub,
    /// Include parameter sets and an independently decodable slice in each access unit.
    Decodable,
}

impl Default for Script {
    fn default() -> Self {
        Self {
            change: None,
            pending_changes: Vec::new(),
            display: DISPLAY,
            dpi: portos_skydive_media::BASE_DPI,
            epoch: 1,
            seq: 0,
            last_mono: media::MonoTime(0),
            reuse_source: None,
            manual_time: None,
            due_ns: DUE_NS,
            clock: None,
            inspect: false,
            keyframes: 0,
            encoder: EncoderScript::default(),
            fail: false,
            fail_on_inspect: false,
            inspect_stamp: None,
            refused_stills: 0,
            build_failures: 0,
            builds: 0,
            lagging: None,
            inspect_width: None,
            warnings: MediaWarnings::default(),
            dropped_on: Vec::new(),
            h264: H264::Stub,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Stall {
    None,
    Next,
    Inspect,
}

#[derive(Debug)]
pub struct EncoderScript {
    idr_next: bool,
    stall: Stall,
    hardware: bool,
    /// Repeatedly drain an IDR without parameter sets, consuming the job with no usable output.
    pub omit_inspect_parameters: bool,
    pub hardware_failures: u32,
    pub software_failures: u32,
    pub attempts: Vec<bool>,
}

impl Default for EncoderScript {
    fn default() -> Self {
        Self {
            idr_next: true,
            stall: Stall::None,
            hardware: true,
            omit_inspect_parameters: false,
            hardware_failures: 0,
            software_failures: 0,
            attempts: Vec::new(),
        }
    }
}

impl Script {
    /// The next encode stalls before accepting its input.
    pub fn stall_encoder(&mut self) {
        self.encoder.stall = Stall::Next;
    }

    /// Emit context pictures only, even when the still encoder has work.
    pub fn stall_inspect(&mut self) {
        self.encoder.stall = Stall::Inspect;
    }
}

pub type Shared = Arc<Mutex<Script>>;

pub fn lock(s: &Shared) -> MutexGuard<'_, Script> {
    s.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct Fake(pub Shared);

impl Drop for Fake {
    fn drop(&mut self) {
        let name = thread::current().name().unwrap_or("?").to_owned();
        lock(&self.0).dropped_on.push(name);
    }
}

/// Builds fakes on `script`: each new one starts at epoch 1 and frame 1, as a new pipeline does.
pub fn builder(script: Shared) -> impl FnMut() -> Result<Fake, MediaError> + Send + 'static {
    move || {
        let mut s = lock(&script);
        if s.build_failures > 0 {
            s.build_failures -= 1;
            return Err(MediaError::Unsupported("no capture here"));
        }
        s.builds += 1;
        s.inspect = false; // a new pipeline knows nothing of the old one's requests
        s.encoder.idr_next = true;
        s.encoder.hardware = true;
        (s.epoch, s.seq) = (1, 0);
        s.warnings.keyframe_give_ups = 0; // a new pipeline's encoder counts from 0
        drop(s);
        Ok(Fake(Arc::clone(&script)))
    }
}

pub fn letterbox(s: &Script, kind: FrameKind, epoch: u32) -> Letterbox {
    let width = if kind == FrameKind::Inspect { s.inspect_width.unwrap_or(s.display.0) } else { s.display.0 };
    Letterbox::new(
        MediaSize::new(width, s.display.1),
        kind,
        f64::from(s.dpi) / f64::from(portos_skydive_media::BASE_DPI),
        MediaEpoch(epoch),
    )
}

/// One access unit of `kind` at epoch `epoch`, its STIME from the mark, as the pipeline writes it.
fn emit(s: &mut Script, kind: FrameKind, epoch: u32, on_frame: &mut dyn FnMut(Frame<'_>)) {
    let clock = s.clock.expect("the session clock is set before the first step");
    s.seq += 1;
    let now = s.manual_time.as_ref().map_or_else(crate::clock::now, |clock| media::MonoTime(clock.now().0));
    let mono = now.mark_after(s.last_mono);
    s.last_mono = mono;
    let mark = portos_skydive_media::CaptureMark::new(&clock, MediaSeq(s.seq), mono, MediaEpoch(epoch), kind == FrameKind::Inspect);
    if mark.inspect {
        s.inspect_stamp = Some(mark.ntp_ms.0);
    }
    let mut annex_b = Vec::new();
    let source = s.reuse_source.unwrap_or(mono);
    mark.stime(source).write_nal(&mut annex_b);
    let idr = std::mem::take(&mut s.encoder.idr_next) || kind == FrameKind::Inspect;
    let letterbox = letterbox(s, kind, epoch);
    if kind == FrameKind::Inspect || matches!(s.h264, H264::Decodable) {
        use portos_skydive_media::{CONTEXT_FPS, nal};
        use portos_skydive_transport::synthetic::{StillPicture, annex_b as join_nals};
        let mut picture = StillPicture::new(letterbox.picture.width, letterbox.picture.height);
        let (mut units, _) = picture.next_units(mark.ntp_ms.0, 0);
        if mark.inspect {
            nal::normalise_sps(&mut units[1], nal::level_for(letterbox.picture, CONTEXT_FPS)).unwrap();
            if s.encoder.omit_inspect_parameters {
                units.retain(|unit| !matches!(nal::nal_type(unit), nal::NAL_SPS | nal::NAL_PPS));
            }
        }
        annex_b.extend(join_nals(&units[1..]));
        // A drained but unusable IDR consumes the job without a callback, as in the Windows sink.
        if mark.inspect && nal::inspect_picture(&annex_b) != Some(letterbox.picture) {
            assert!(nal::summarize(&annex_b).idr);
            s.refused_stills += 1;
            return;
        }
    } else {
        annex_b.extend_from_slice(if idr { IDR } else { &SLICE });
    }
    on_frame(Frame {
        mark,
        kind,
        letterbox,
        annex_b: &annex_b,
        source,
        arrived: source,
        source_fresh: s.reuse_source.is_none(),
        // The fake's frames come on its own grid: a fresh picture is a change.
        reason: (kind == FrameKind::Context).then_some(if s.reuse_source.is_none() {
            portos_skydive_media::pace::SendReason::Change
        } else {
            portos_skydive_media::pace::SendReason::Steady
        }),
        postponed: false,
        submitted: mark.mono,
        encoded: mark.mono,
        accepted: Some(mark.mono),
        inspect_selected: (kind == FrameKind::Inspect).then_some(mark.mono),
    });
}

impl FrameSource for Fake {
    fn drain_changes(&mut self, closing: bool, emit: &mut dyn FnMut(portos_skydive_media::change::Change)) {
        if closing {
            for sample in std::mem::take(&mut lock(&self.0).pending_changes) {
                emit(sample);
            }
        } else if let Some(sample) = self.take_change() {
            emit(sample);
        }
    }
    fn take_change(&mut self) -> Option<portos_skydive_media::change::Change> {
        let mut s = lock(&self.0);
        let mut sample = s.change?;
        sample.source_ns = s.last_mono.0;
        sample.epoch = s.epoch;
        sample.fresh = s.reuse_source.is_none();
        if let Some(c) = &mut s.change {
            c.tiles = 0;
            c.marker = false;
            c.baseline = true;
        }
        Some(sample)
    }
    fn set_clock(&mut self, clock: media::ClockMap) {
        lock(&self.0).clock = Some(clock);
    }

    fn step(&mut self, on_frame: &mut dyn FnMut(Frame<'_>)) -> Result<u32, MediaError> {
        let mut s = lock(&self.0);
        if s.encoder.stall == Stall::Next {
            s.encoder.stall = Stall::None;
            return Err(MediaError::EncoderStalled("the encoder did not ask for input in time"));
        }
        let on_inspect = s.inspect && std::mem::take(&mut s.fail_on_inspect);
        if std::mem::take(&mut s.fail) || on_inspect {
            return Err(MediaError::Os { what: "the fake", message: "device lost".into(), code: None });
        }
        if let Some(old) = s.lagging.take() {
            emit(&mut s, FrameKind::Context, old, on_frame);
        }
        let kind =
            if s.encoder.stall != Stall::Inspect && std::mem::take(&mut s.inspect) { FrameKind::Inspect } else { FrameKind::Context };
        let epoch = s.epoch;
        emit(&mut s, kind, epoch, on_frame);
        Ok(1)
    }

    fn stalled_encoder(&self) -> Option<FrameKind> {
        Some(FrameKind::Context)
    }

    fn restart_encoder(&mut self, prefer_software: bool) -> Result<(), MediaError> {
        let mut script = lock(&self.0);
        let e = &mut script.encoder;
        e.hardware = media_reopen(e.hardware && !prefer_software, |hardware| {
            e.attempts.push(hardware);
            let failures = if hardware { &mut e.hardware_failures } else { &mut e.software_failures };
            if *failures == 0 {
                return Ok(hardware);
            }
            *failures -= 1;
            Err(MediaError::Unsupported("fake encoder could not open or bind"))
        })?;
        e.idr_next = true;
        Ok(())
    }

    fn next_due(&self) -> media::MonoTime {
        let script = lock(&self.0);
        if script.inspect && script.encoder.stall != Stall::Inspect {
            return media::MonoTime(0);
        }
        script.manual_time.as_ref().map_or_else(|| crate::clock::now().add_ns(script.due_ns), |clock| media::MonoTime(clock.now().0))
    }

    fn request_inspect(&mut self) {
        lock(&self.0).inspect = true;
    }

    fn inspect_pending(&self) -> bool {
        lock(&self.0).inspect
    }

    fn cancel_inspect(&mut self) {
        lock(&self.0).inspect = false;
    }

    fn request_keyframe(&mut self) {
        let mut s = lock(&self.0);
        s.keyframes += 1;
        s.encoder.idr_next = true;
    }

    fn letterbox(&self, kind: FrameKind) -> Letterbox {
        let s = lock(&self.0);
        letterbox(&s, kind, s.epoch)
    }

    fn monitor_rect(&self) -> MonitorRect {
        let s = lock(&self.0);
        MonitorRect { left: 0, top: 0, width: s.display.0, height: s.display.1, dpi: s.dpi }
    }

    fn warnings(&self) -> MediaWarnings {
        lock(&self.0).warnings
    }
}

/// What the session sees of a started lane: the link, the capture ring and the counts.
pub struct Rig {
    pub script: Shared,
    pub maps: Arc<EpochMaps>,
    pub link: Receiver<Outbound>,
    pub capture: RingRx<InputKind>,
    pub executor: RingRx<InputKind>,
    pub inspect: Arc<InspectCell>,
    pub counts: Arc<MediaCounts>,
    pub stop: Arc<AtomicBool>,
    pub thread: Option<JoinHandle<()>>,
    /// The capture ring's items and the link's frames, as they came.
    pub items: Vec<Stamped<InputKind>>,
    pub frames: Vec<(Stime, u64)>,
    pub idrs: Vec<Stime>,
    pub stills: Vec<(u64, Stime, Vec<u8>)>,
}

/// How a rig's lane is wired: its link's depth, what releases held input, and the maps it fills.
pub struct Wiring {
    pub cap: usize,
    pub release: ReleaseHandle,
    pub maps: Arc<EpochMaps>,
}

impl Default for Wiring {
    fn default() -> Self {
        Self { cap: RING_CAP, release: ReleaseHandle::default(), maps: Arc::new(EpochMaps::new()) }
    }
}

/// A lane on a fake started on a session clock, wired as `wiring` says. `rings` is the
/// session's: the rig keeps the capture ring and the executor's (an input lane may report there).
pub fn rig(script: Shared, rings: (Senders, Rings), loop_clock: Arc<dyn LoopClock>, wiring: Wiring) -> Rig {
    let (senders, rings) = rings;
    let Wiring { cap, release, maps } = wiring;
    let lane = CaptureLane::spawn(builder(Arc::clone(&script)), Arc::clone(&maps)).unwrap();
    let (link, rx) = sync_channel(cap);
    let (inspect, counts, stop) = (Arc::new(InspectCell::default()), Arc::new(MediaCounts::default()), Arc::new(AtomicBool::new(false)));
    let signals = MediaSignals::default();
    signals.connected.store(true, Ordering::Release);
    let ctx = MediaCtx {
        link,
        marks: senders.capture.clone(),
        clock: SessionClock::from(media::ClockMap {
            mono0: media::MonoTime(loop_clock.map().mono0.0),
            ntp0: media::NtpMs(loop_clock.map().ntp0.0),
        }),
        time: loop_clock,
        signals,
        inspect: Arc::clone(&inspect),
        counts: Arc::clone(&counts),
        stop: Arc::clone(&stop),
        release,
    };
    let thread = Box::new(lane).start(ctx).unwrap();
    Rig {
        script,
        maps,
        link: rx,
        capture: rings.capture,
        executor: rings.executor,
        inspect,
        counts,
        stop,
        thread: Some(thread),
        items: Vec::new(),
        frames: Vec::new(),
        idrs: Vec::new(),
        stills: Vec::new(),
    }
}

pub fn session_rings() -> ((Senders, Rings), Arc<dyn LoopClock>) {
    let clock: Arc<dyn LoopClock> = Arc::new(OsClock::new(SessionClock::sample()));
    (Rings::new(&clock), clock)
}

pub fn started(script: Script) -> Rig {
    let (rings, clock) = session_rings();
    rig(Arc::new(Mutex::new(script)), rings, clock, Wiring::default())
}

impl Rig {
    /// Takes what the ring and the link hold until `done` says so (deadline loop).
    pub fn until(&mut self, what: &str, mut done: impl FnMut(&Self) -> bool) {
        let deadline = Instant::now() + LIMIT;
        loop {
            while let Some(item) = self.capture.try_next() {
                self.items.push(item);
            }
            while let Ok(Outbound::ObservedVideo { annex_b, rtp_time, timing, .. }) = self.link.try_recv() {
                let summary = portos_skydive_media::nal::summarize(&annex_b);
                let mark = summary.stime.expect("a STIME SEI");
                if summary.idr {
                    self.idrs.push(mark);
                }
                if let Some(request) = timing.inspect_for {
                    self.stills.push((request, mark, annex_b));
                }
                self.frames.push((mark, rtp_time));
            }
            if done(self) {
                return;
            }
            assert!(Instant::now() < deadline, "timed out waiting for {what}: {:?}", self.counts.snapshot());
            thread::yield_now();
        }
    }

    pub fn marks(&self) -> Vec<CaptureMark> {
        self.items.iter().filter_map(|s| if let InputKind::CaptureMark(m) = s.item { Some(m) } else { None }).collect()
    }

    pub fn position(&self, want: impl Fn(&InputKind) -> bool) -> Option<usize> {
        self.items.iter().position(|s| want(&s.item))
    }

    pub fn script(&self) -> MutexGuard<'_, Script> {
        lock(&self.script)
    }

    pub fn stats(&self) -> MediaStats {
        self.counts.snapshot()
    }

    pub fn finish(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take() {
            t.join().expect("the lane did not panic");
        }
    }
}

impl Drop for Rig {
    fn drop(&mut self) {
        self.finish();
    }
}
