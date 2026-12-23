//! The video lane (`skydive-media`): the synthetic lane, one still picture at 30 fps with a capture
//! mark per frame (wire Task 8), which calls to a test server use; the real capture lane is
//! [`super::capture`] (wire Task 18).
//!
//! Each frame is captured at one instant `mono` on the session's monotonic clock (`MediaCtx::time`,
//! the loop's own clock: it paces and stamps on it, core spec 5.4 rule 4). Its STIME SEI
//! carries `ntp_at(mono)` from the session's one clock map, and once the link has taken the frame
//! the loop gets `CaptureMark { seq, ntp, mono }` with that same `ntp` (I8): what the model sees and
//! what the core believes it saw cannot disagree. `seq` is the frame's slot on the 30 fps grid, so
//! its RTP time is `seq * 3000` (90 kHz).
//!
//! The lane never blocks on the link: a full link drops the frame (`frames_dropped`), sends no mark
//! for it, and makes the next frame an IDR. An inspect request (`Effect::InspectCapture`, through
//! [`InspectSink`] and the one-slot [`InspectCell`]) makes the next frame an IDR; once that frame
//! has left, the loop gets its mark. Only the transport can report `InspectSent`.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portos_skydive_core::effects::Effect;
use portos_skydive_core::ids::{Epoch, FrameSeq};
use portos_skydive_core::input::{CaptureMark, FullRing, InputKind};
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::time::{MonoTime, NS_PER_S, NS_PER_US};
use portos_skydive_media::{CodecSettings, EncoderInfo, MediaSetup};
use portos_skydive_transport::profile::Size;
use portos_skydive_transport::synthetic::{FRAME_RATE, StillPicture};
use portos_skydive_transport::timing::ObservationSender;
use portos_skydive_transport::transport::{Outbound, VideoMark};
use serde_json::{Value, json};

use super::{EffectSink, LoopClock, MediaCtx, MediaSignals, MediaStart, Refused};
use crate::clock::SessionClock;
use crate::rings::{InRing, SendError};

/// The media thread's name.
pub const THREAD_NAME: &str = "skydive-media";
/// The display epoch of every synthetic mark: the picture never changes (the session's epoch).
pub const SYNTHETIC_EPOCH: Epoch = Epoch(0);
/// The RTP video clock (90 kHz).
const RTP_HZ: u64 = 90_000;

/// How often the lane looks at the stop flag while it waits for the transport.
const IDLE: Duration = Duration::from_millis(2);
/// "No request" in [`InspectCell`]: request serials start at one.
const NO_INSPECT: u64 = 0;

/// The loop's inspect request for the media lane: one slot, the latest wins (wire plan "Rings and
/// channels": capacity 1, coalesce). Lock-free, so the loop never waits on the media thread (I16).
#[derive(Debug)]
pub struct InspectCell {
    request: AtomicU64,
    deadline: AtomicU64,
    coalesced: AtomicU64,
}

impl Default for InspectCell {
    fn default() -> Self {
        Self { request: AtomicU64::new(NO_INSPECT), deadline: AtomicU64::new(0), coalesced: AtomicU64::new(0) }
    }
}

impl InspectCell {
    /// Asks for one inspect frame for this serial; replaces a request not yet taken.
    pub fn request(&self, request: u64, deadline: MonoTime) {
        // The sole producer unpublishes the old serial before replacing its deadline.
        if self.request.swap(NO_INSPECT, Ordering::AcqRel) != NO_INSPECT {
            self.coalesced.fetch_add(1, Ordering::Relaxed);
        }
        self.deadline.store(deadline.0, Ordering::Release);
        self.request.store(request, Ordering::Release);
    }

    /// Claim the serial only if it still identifies the deadline we read. A concurrent
    /// replacement stays in the slot for the next poll. Serials are unique within a call.
    pub fn take(&self) -> Option<(u64, MonoTime)> {
        let serial = self.request.load(Ordering::Acquire);
        if serial == NO_INSPECT {
            return None;
        }
        let deadline = MonoTime(self.deadline.load(Ordering::Acquire));
        self.request.compare_exchange(serial, NO_INSPECT, Ordering::AcqRel, Ordering::Acquire).ok()?;
        Some((serial, deadline))
    }

    /// Requests a newer one replaced before the lane took them.
    #[must_use]
    pub fn coalesced(&self) -> u64 {
        self.coalesced.load(Ordering::Relaxed)
    }
}

/// The loop's capture sink: `InspectCapture` into the [`InspectCell`]. It never refuses: a second
/// request before the lane took the first replaces it (the core keeps one inspect open, I5).
pub struct InspectSink {
    cell: Arc<InspectCell>,
}

impl InspectSink {
    #[must_use]
    pub const fn new(cell: Arc<InspectCell>) -> Self {
        Self { cell }
    }
}

impl EffectSink for InspectSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        // Only `InspectCapture` comes this way (`route::lane`).
        if let Emitted::Effect { effect: Effect::InspectCapture { id, request, deadline, .. }, .. } = e {
            #[cfg(any(test, feature = "test-util"))]
            super::transport::tap::observe(|| serde_json::json!({"type": "inspect_armed", "command_id": id.as_str(), "request": request}));
            #[cfg(not(any(test, feature = "test-util")))]
            let _ = id;
            self.cell.request(request, deadline);
        }
        Ok(())
    }
}

/// Where a video lane sends its change readings of the screen (each frame's `Change`, the
/// reaction measure's markers); the latency lane records them. Empty: no reader.
#[derive(Default)]
pub(crate) struct Changes(pub Option<ObservationSender<(u64, portos_skydive_media::change::Change)>>);

impl std::fmt::Debug for Changes {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Changes")
    }
}

/// Where the lane sends each input's prediction outcome (the latency lane records them).
#[derive(Default)]
pub(crate) struct Predictions(pub Option<ObservationSender<portos_skydive_media::pace::Prediction>>);

impl std::fmt::Debug for Predictions {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Predictions")
    }
}

/// What the media lane counted (shared with the session; every field only rises).
#[derive(Debug, Default)]
pub struct MediaCounts {
    pub(crate) changes: Changes,
    pub(crate) predictions: Predictions,
    pub(super) frames_sent: AtomicU64,
    pub(super) frames_dropped: AtomicU64,
    late_frames: AtomicU64,
    early_frames: AtomicU64,
    pub(super) inspects_sent: AtomicU64,
    pub(super) inspects_coalesced: AtomicU64,
    pub(super) display_epochs: AtomicU64,
    pub(super) restarts: AtomicU64,
    pub(super) encoder_restarts: AtomicU64,
    pub(super) stale_frames: AtomicU64,
    pub(crate) stalls: crate::latency::Stalls,
    /// What the real lane's pipeline set up, written by the lane's thread when it changes (a new
    /// pipeline or encoder), never by the loop.
    setup: Mutex<Option<MediaSetup>>,
    thread_raised: AtomicBool,
    thread_unthrottled: AtomicBool,
}

/// A copy of [`MediaCounts`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct MediaStats {
    /// Frames the link took.
    pub frames_sent: u64,
    /// Frames dropped because the link was full (each makes the next frame an IDR).
    pub frames_dropped: u64,
    /// Frame slots skipped because the lane woke more than a frame late.
    pub late_frames: u64,
    /// Frames sent before their slot was due because the host pushed a picture showing a newer
    /// input ([`Pictures::wait_for_fresh`]).
    pub early_frames: u64,
    /// Inspect frames handed to the link queue (the writer reports acceptance separately).
    pub inspects_sent: u64,
    /// Inspect requests a newer one replaced before the lane took them ([`InspectCell`]).
    pub inspects_coalesced: u64,
    /// Display changes the real lane told the loop of (`DisplayEpoch`): each released held input.
    pub display_epochs: u64,
    /// Times the real lane rebuilt its capture pipeline after it failed.
    pub restarts: u64,
    /// Stalled encoders successfully reopened while capture stayed active.
    pub encoder_restarts: u64,
    /// Frames the real lane sent of a display already replaced: they have no capture mark.
    pub stale_frames: u64,
    /// What the real lane's pipeline set up: its encoders and their settings, the GPU priority, the
    /// capture method.
    /// `None` for the synthetic lane, or before the real one has built its pipeline.
    pub setup: Option<MediaSetup>,
    /// The lane's thread runs above normal priority.
    pub thread_raised: bool,
    /// The lane's thread opted out of power throttling.
    pub thread_unthrottled: bool,
}

impl MediaStats {
    /// `get-status`'s and the call history's `media.setup`: what took effect.
    #[must_use]
    pub fn setup_json(&self) -> Value {
        let encoder = |e: &EncoderInfo| {
            let names = |s: CodecSettings| s.iter().map(portos_skydive_media::CodecSetting::label).collect::<Vec<_>>();
            json!({
                "name": e.name.as_str(), "hardware": e.hardware, "accepted": names(e.accepted), "refused": names(e.refused),
                "mmcssEvents": e.mmcss_events, "mmcssThreads": e.mmcss_threads,
            })
        };
        let s = self.setup.as_ref();
        json!({
            "context": s.map(|s| encoder(&s.context)),
            "inspect": s.map(|s| encoder(&s.inspect)),
            "gpuPriority": s.map(|s| json!({
                "asked": s.gpu_priority.asked, "effective": s.gpu_priority.effective, "refused": s.gpu_priority.refused,
            })),
            "capture": s.map(|s| json!({
                "asked": s.capture.asked.label(), "used": s.capture.used.label(), "fallback": s.capture.fallback_reason(),
            })),
            "thread": {"aboveNormal": self.thread_raised, "unthrottled": self.thread_unthrottled},
        })
    }
}

/// The log line for a new setup: `NVIDIA H.264 Encoder MFT (hardware), refused none; ...`.
pub(crate) fn setup_line(s: &MediaSetup) -> String {
    let encoder = |e: &EncoderInfo| {
        let refused = e.refused.iter().map(portos_skydive_media::CodecSetting::label).collect::<Vec<_>>();
        format!(
            "{} ({}), refused {}, MMCSS events {} threads {}",
            e.name,
            if e.hardware { "hardware" } else { "software" },
            if refused.is_empty() { "none".to_owned() } else { refused.join(", ") },
            e.mmcss_events,
            e.mmcss_threads,
        )
    };
    let g = s.gpu_priority;
    let c = s.capture;
    format!(
        "context encoder {}; inspect encoder {}; GPU priority asked {}, {}; capture {}{}",
        encoder(&s.context),
        encoder(&s.inspect),
        g.asked,
        match (g.refused, g.effective) {
            (true, _) => "refused".to_owned(),
            (false, Some(p)) => format!("in effect {p}"),
            (false, None) => "unknown".to_owned(),
        },
        c.used.label(),
        match c.fallback_reason() {
            Some(why) => format!(" ({} fell back: {why})", c.asked.label()),
            None => String::new(),
        }
    )
}

pub(super) fn bump(c: &AtomicU64) {
    c.fetch_add(1, Ordering::Relaxed);
}

impl MediaCounts {
    /// The real lane's pipeline set up `setup` (a new pipeline or encoder).
    pub(super) fn set_setup(&self, setup: Option<MediaSetup>) {
        *self.setup.lock().unwrap_or_else(PoisonError::into_inner) = setup;
    }

    /// Whether the lane's thread was raised above normal priority and out of power throttling.
    pub(super) fn set_thread(&self, raised: bool, unthrottled: bool) {
        self.thread_raised.store(raised, Ordering::Relaxed);
        self.thread_unthrottled.store(unthrottled, Ordering::Relaxed);
    }

    #[must_use]
    pub fn snapshot(&self) -> MediaStats {
        let get = |c: &AtomicU64| c.load(Ordering::Relaxed);
        MediaStats {
            frames_sent: get(&self.frames_sent),
            frames_dropped: get(&self.frames_dropped),
            late_frames: get(&self.late_frames),
            early_frames: get(&self.early_frames),
            inspects_sent: get(&self.inspects_sent),
            inspects_coalesced: get(&self.inspects_coalesced),
            display_epochs: get(&self.display_epochs),
            restarts: get(&self.restarts),
            encoder_restarts: get(&self.encoder_restarts),
            stale_frames: get(&self.stale_frames),
            setup: *self.setup.lock().unwrap_or_else(PoisonError::into_inner),
            thread_raised: self.thread_raised.load(Ordering::Relaxed),
            thread_unthrottled: self.thread_unthrottled.load(Ordering::Relaxed),
        }
    }
}

/// The video lane a session starts (`SessionDeps::media`).
#[derive(Debug, Clone, Copy)]
pub struct MediaLane {
    screen: Size,
}

impl MediaLane {
    /// The M2 lane: a still picture of `screen`'s size at [`FRAME_RATE`], STIME from the session
    /// clock, a capture mark per frame. Inspect pictures are the same picture, so both sizes are
    /// `screen`. When started it runs on the session's clock, link sender and capture ring.
    #[must_use]
    pub const fn synthetic(screen: Size) -> Self {
        Self { screen }
    }
}

impl MediaStart for MediaLane {
    fn sizes(&self) -> (Size, Size) {
        (self.screen, self.screen)
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        let lane = Synthetic::new(Box::new(StillPicture::new(self.screen.width, self.screen.height)), ctx, FRAME_RATE);
        thread::Builder::new().name(THREAD_NAME.into()).spawn(move || lane.run())
    }
}

/// Where a paced lane's pictures come from: one encoded access unit per 30 fps slot. The still
/// picture of [`MediaLane::synthetic`] is one; a host that draws its own pictures (the `skydive`
/// crate's surfaces) is another. The lane keeps the pacing, the STIME and the capture marks.
pub trait Pictures: Send + 'static {
    /// The next access unit, Annex B, its first NAL unit the STIME SEI for `capture_ntp_ms` with the
    /// capture clock at `clock_us`; and whether it is a keyframe.
    fn next_access_unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool);
    /// Makes the next access unit a keyframe.
    fn request_keyframe(&mut self);
    /// The coded picture's size, for an inspect keyframe's report.
    fn coded_size(&self) -> Option<[u32; 2]>;
    /// What the host knows about the access unit just made, for the reaction measure: `None`
    /// when it knows nothing (the default), so no change readings are sent at all.
    fn change(&mut self) -> Option<PictureChange> {
        None
    }
    /// Waits up to `timeout` for a picture that shows a newer input than the last one taken, so
    /// the lane sends the next slot at once instead of when it is due (a change waits half a slot
    /// less, on average). True when one is waiting. The default knows of none and returns false at once:
    /// the lane keeps to its slots.
    fn wait_for_fresh(&mut self, timeout: Duration) -> bool {
        let _ = timeout;
        false
    }
}

/// A host's reading of one picture, sent to the latency lane as a change reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct PictureChange {
    /// The first picture that shows the effect of a newer input: the engine takes it as the
    /// visible response to the clicks before it, as it does an exact fixture transition.
    pub marker: bool,
}

impl Pictures for StillPicture {
    fn next_access_unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool) {
        StillPicture::next_access_unit(self, capture_ntp_ms, clock_us)
    }

    fn request_keyframe(&mut self) {
        StillPicture::request_keyframe(self);
    }

    fn coded_size(&self) -> Option<[u32; 2]> {
        portos_skydive_media::nal::parse_sps(self.sps()).map(|s| [s.width, s.height])
    }
}

/// A paced lane on a host's [`Pictures`]: as [`MediaLane::synthetic`], with the host's pictures in
/// place of the still one. Both sizes are `screen`.
pub struct PicturesLane {
    screen: Size,
    pictures: Box<dyn Pictures>,
    rate: u32,
}

impl PicturesLane {
    #[must_use]
    pub fn new(screen: Size, pictures: Box<dyn Pictures>) -> Self {
        Self { screen, pictures, rate: FRAME_RATE }
    }

    /// Paces at `rate` frames a second (at least 1) in place of [`FRAME_RATE`]: the slots, their
    /// RTP times and the early sending all follow it.
    #[must_use]
    pub fn with_frame_rate(mut self, rate: u32) -> Self {
        self.rate = rate.max(1);
        self
    }
}

impl MediaStart for PicturesLane {
    fn sizes(&self) -> (Size, Size) {
        (self.screen, self.screen)
    }

    fn start(self: Box<Self>, ctx: MediaCtx) -> std::io::Result<JoinHandle<()>> {
        let lane = Synthetic::new(self.pictures, ctx, self.rate);
        thread::Builder::new().name(THREAD_NAME.into()).spawn(move || lane.run())
    }
}

/// The slot to capture after `slot` at `rate` frames a second, given `elapsed` ns since slot 0, and
/// how many slots are skipped: a lane that woke more than a frame late captures now, once, and never
/// catches up in a burst (as the loop's ticks).
#[must_use]
pub(crate) fn next_slot(slot: u64, elapsed: u64, rate: u32) -> (u64, u64) {
    let next = slot.saturating_add(1);
    let now_slot = elapsed.saturating_mul(u64::from(rate)) / NS_PER_S;
    if now_slot > next { (now_slot, now_slot - next) } else { (next, 0) }
}

/// When slot `slot` is due at `rate` frames a second, in ns after slot 0.
fn slot_due(slot: u64, rate: u32) -> u64 {
    slot.saturating_mul(NS_PER_S) / u64::from(rate)
}

/// Slot `slot`'s RTP time at `rate` frames a second: `seq * 3000` at 30 fps.
#[must_use]
pub(crate) fn rtp_time(slot: u64, rate: u32) -> u64 {
    slot.saturating_mul(RTP_HZ) / u64::from(rate)
}

/// The RTP time `elapsed` ns after slot 0, to the nearest tick.
fn rtp_at(elapsed: u64) -> u64 {
    let ns = u128::from(NS_PER_S);
    u64::try_from((u128::from(elapsed) * u128::from(RTP_HZ) + ns / 2) / ns).unwrap_or(u64::MAX)
}

/// The synthetic lane's thread state.
struct Synthetic {
    picture: Box<dyn Pictures>,
    clock: SessionClock,
    time: Arc<dyn LoopClock>,
    link: SyncSender<Outbound>,
    marks: InRing<InputKind>,
    signals: MediaSignals,
    stop: Arc<AtomicBool>,
    inspect: Arc<InspectCell>,
    counts: Arc<MediaCounts>,
    /// Frames a second: the slot grid.
    rate: u32,
    /// An inspect taken from the cell whose frame has not left yet.
    pending: Option<(u64, MonoTime)>,
    start: MonoTime,
    /// The last change reading's sequence number (consecutive from 1, as the bridge expects).
    change_seq: u64,
}

impl Synthetic {
    fn new(picture: Box<dyn Pictures>, ctx: MediaCtx, rate: u32) -> Self {
        Self {
            picture,
            clock: ctx.clock,
            time: ctx.time,
            link: ctx.link,
            marks: ctx.marks,
            signals: ctx.signals,
            stop: ctx.stop,
            inspect: ctx.inspect,
            counts: ctx.counts,
            rate,
            pending: None,
            start: MonoTime(0),
            change_seq: 0,
        }
    }

    fn stopped(&self) -> bool {
        self.stop.load(Ordering::Acquire)
    }

    fn run(mut self) {
        // Frames before DTLS is up would only fill the link (and the first keyframe would be lost).
        while !self.signals.connected.load(Ordering::Acquire) {
            if self.stopped() {
                return;
            }
            thread::sleep(IDLE); // pacing while the transport comes up, not a wait in a test
        }
        self.start = self.time.now();
        let (mut slot, mut rtp) = (0, 0);
        while !self.stopped() {
            if !self.frame(slot, rtp) {
                return; // the link or the loop is gone
            }
            let (next, skipped) = next_slot(slot, self.time.now().saturating_since(self.start), self.rate);
            self.counts.late_frames.fetch_add(skipped, Ordering::Relaxed);
            self.counts.inspects_coalesced.store(self.inspect.coalesced(), Ordering::Relaxed);
            slot = next;
            rtp = if self.wait_for_slot(slot) {
                // Stamped when it leaves, as a receiver's jitter buffer expects: a frame stamped
                // with its slot's (later) time would be held until then.
                let (from, to) = (rtp_time(slot - 1, self.rate) + 1, rtp_time(slot, self.rate));
                rtp_at(self.time.now().saturating_since(self.start)).clamp(from, to.max(from))
            } else {
                rtp_time(slot, self.rate)
            };
        }
    }

    /// Waits until slot `slot` is due, or less when the host has a picture showing a newer input:
    /// then the slot goes out at once, early (true). Early by less than a slot only.
    fn wait_for_slot(&mut self, slot: u64) -> bool {
        let (due, frame) = (self.start.saturating_add_ns(slot_due(slot, self.rate)), slot_due(1, self.rate));
        let mut wait = due.saturating_since(self.time.now());
        if wait > frame {
            self.time.sleep_until(due.saturating_sub_ns(frame));
            wait = due.saturating_since(self.time.now());
        }
        if wait > 0 && self.picture.wait_for_fresh(Duration::from_nanos(wait)) {
            bump(&self.counts.early_frames);
            return true;
        }
        self.time.sleep_until(due);
        false
    }

    /// Captures, encodes and sends slot `slot`'s frame at RTP time `rtp_time` (the slot's own, or
    /// between the last slot's and its own for a frame sent early), then marks it. False when the
    /// link or the loop has gone.
    fn frame(&mut self, slot: u64, rtp_time: u64) -> bool {
        if self.signals.keyframe.swap(false, Ordering::AcqRel) {
            self.picture.request_keyframe();
        }
        let mono = self.time.now();
        self.pending = self.inspect.take().or(self.pending).filter(|(_, deadline)| mono < *deadline);
        if self.pending.is_some() {
            self.picture.request_keyframe(); // the inspect frame is an IDR
        }
        // One instant: the SEI's STIME and the mark's `ntp` are the same value (I8).
        let ntp = self.clock.core.ntp_at(mono);
        let clock_us = mono.saturating_since(self.start) / NS_PER_US;
        let (annex_b, keyframe) = self.picture.next_access_unit(ntp.0, clock_us);
        let timing = portos_skydive_transport::timing::VideoTiming {
            captured: mono.0,
            marked: mono.0,
            arrived: mono.0,
            submitted: mono.0,
            accepted: Some(mono.0),
            inspect_selected: self.pending.map(|_| mono.0),
            encoded: self.time.now().0,
            inspect_for: self.pending.map(|(request, _)| request),
            inspect_size: self.inspect_size(keyframe),
            fresh: true,
            seq: slot,
            reason: None,
            postponed: false,
        };
        #[cfg(any(test, feature = "test-util"))]
        if let Some((t, _)) = self.pending {
            super::transport::tap::inspect_frame(t, rtp_time, &annex_b);
        }
        let wire_mark = VideoMark {
            seq: slot,
            epoch: SYNTHETIC_EPOCH.0,
            ntp_ms: ntp.0,
            mono_ns: mono.0,
            inspect: self.pending.is_some(),
            display: None,
        };
        match self.link.try_send(Outbound::ObservedVideo { annex_b, rtp_time, timing, mark: Some(wire_mark) }) {
            Ok(()) => bump(&self.counts.frames_sent),
            Err(TrySendError::Full(_)) => {
                // Dropped: no mark, and the next frame must be a keyframe. An inspect waits for it.
                bump(&self.counts.frames_dropped);
                self.picture.request_keyframe();
                return true;
            }
            Err(TrySendError::Disconnected(_)) => return false,
        }
        self.observe_change(mono);
        let inspect = self.pending.take();
        let mark = CaptureMark { seq: FrameSeq(slot), ntp, mono, epoch: SYNTHETIC_EPOCH, inspect: inspect.is_some() };
        if !self.tell(mono, InputKind::CaptureMark(mark)) {
            return false;
        }
        if inspect.is_some() {
            bump(&self.counts.inspects_sent);
        }
        true
    }

    /// Sends the host's reading of the frame that just left, if it gives one.
    fn observe_change(&mut self, mono: MonoTime) {
        let Some(tx) = &self.counts.changes.0 else { return };
        let Some(c) = self.picture.change() else { return };
        self.change_seq += 1;
        let reading = portos_skydive_media::change::Change {
            source_ns: mono.0,
            epoch: SYNTHETIC_EPOCH.0,
            fresh: true,
            baseline: true,
            marker: c.marker,
            ..Default::default()
        };
        tx.observe((self.change_seq, reading));
    }

    /// An inspect keyframe's encoded size, from its SPS.
    fn inspect_size(&self, keyframe: bool) -> Option<[u32; 2]> {
        self.pending.filter(|_| keyframe).and_then(|_| self.picture.coded_size())
    }

    /// Hands the loop a mark.
    fn tell(&self, at: MonoTime, kind: InputKind) -> bool {
        tell_capture(&self.marks, at, kind)
    }
}

/// A mark can be dropped for freshness. Losing a display report is a hard failure.
pub(super) fn tell_capture(marks: &InRing<InputKind>, at: MonoTime, kind: InputKind) -> bool {
    match marks.send_at(at, kind) {
        Ok(()) => true,
        Err(SendError::Disconnected(_)) => false,
        Err(SendError::Full(_)) => {
            let overflow = Overflow::full(OverflowSource::CaptureReports, marks.capacity());
            let _ = marks.send_last(InputKind::RingFull(FullRing::Capture, overflow));
            false
        }
    }
}

#[cfg(test)]
mod tests {
    use portos_skydive_core::bounded::BumpArena;
    use portos_skydive_core::ids::IdStr;
    use portos_skydive_core::time::NtpMs;
    use portos_skydive_core::wire::types::Out;

    use super::*;

    #[test]
    fn a_full_capture_ring_of_required_reports_uses_its_overflow_reserve() {
        use portos_skydive_core::time::ClockMap;

        let now = MonoTime(0);
        let clock: Arc<dyn LoopClock> = Arc::new(crate::edge::ManualClock::new(now, ClockMap { mono0: now, ntp0: NtpMs(0) }));
        let (ring, mut rx) = InRing::new(1, 1, crate::rings::Policy::DropOldest { spare: crate::rings::capture_spared }, clock);
        let report = InputKind::DisplayEpoch(portos_skydive_core::input::DisplayEpoch(Epoch(1)));
        assert!(tell_capture(&ring, now, report));
        assert!(!tell_capture(&ring, now, report));
        let overflow = Overflow::full(OverflowSource::CaptureReports, 1);
        assert_eq!(rx.try_next().map(|s| s.item), Some(report));
        assert_eq!(rx.try_next().map(|s| s.item), Some(InputKind::RingFull(FullRing::Capture, overflow)));
    }

    #[test]
    fn the_inspect_cell_keeps_the_latest_request() {
        let cell = InspectCell::default();
        assert_eq!(cell.take(), None);
        cell.request(10, MonoTime(100));
        cell.request(20, MonoTime(200));
        assert_eq!((cell.take(), cell.take(), cell.coalesced()), (Some((20, MonoTime(200))), None, 1));
    }

    #[test]
    fn the_capture_sink_takes_inspect_requests_and_never_refuses() {
        let cell = Arc::new(InspectCell::default());
        let mut sink = InspectSink::new(Arc::clone(&cell));
        let store = BumpArena::<16>::new();
        let id = IdStr::new("c").unwrap();
        let inspect = Emitted::Effect {
            effect: Effect::InspectCapture { id, request: 9, t: NtpMs(7), deadline: MonoTime(100) },
            arena: store.read(),
        };
        assert_eq!(sink.send(inspect), Ok(()));
        assert_eq!(sink.send(Emitted::Effect { effect: Effect::Wire(Out::SessionClose), arena: store.read() }), Ok(()));
        assert_eq!(cell.take(), Some((9, MonoTime(100))));
    }

    #[test]
    fn a_late_lane_skips_to_the_current_slot_once() {
        let (r, frame) = (FRAME_RATE, slot_due(1, FRAME_RATE));
        assert_eq!(next_slot(0, 0, r), (1, 0), "early: the next slot");
        assert_eq!(next_slot(0, frame + 1, r), (1, 0), "inside the next slot: no skip");
        assert_eq!(next_slot(0, slot_due(5, r) + 1, r), (5, 4), "four slots late: capture slot 5 now");
        assert_eq!(next_slot(9, slot_due(5, r), r), (10, 0), "a clock behind the slot never goes back");
    }

    #[test]
    fn slots_are_on_the_30_fps_grid_without_drift() {
        let r = FRAME_RATE;
        assert_eq!(slot_due(30, r), NS_PER_S);
        assert_eq!(slot_due(3, r), 100_000_000);
        assert_eq!((rtp_time(1, r), rtp_time(30, r)), (3_000, 90_000));
        assert_eq!((rtp_at(0), rtp_at(slot_due(1, r)), rtp_at(NS_PER_S / 2)), (0, 3_000, 45_000));
    }

    #[test]
    fn another_frame_rate_moves_the_grid_with_it() {
        assert_eq!((slot_due(60, 60), slot_due(15, 15)), (NS_PER_S, NS_PER_S));
        assert_eq!((rtp_time(1, 60), rtp_time(1, 15)), (1_500, 6_000));
        assert_eq!(next_slot(0, slot_due(3, 60) + 1, 60), (3, 2));
    }
}
