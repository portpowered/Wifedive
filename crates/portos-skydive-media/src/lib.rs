//! Skydive's video uplink on Windows (Skydive Windows plan §5.2): W5 display
//! capture and the frame scheduler, W6 the H.264 encoder that puts the STIME
//! SEI in every access unit, W18 the session clock, and C17's SEI payload.
//!
//! What goes on the wire (plan §2.1, §2.3): H.264 constrained baseline, the
//! SPS normalised to `4200` + the lowest level that fits the picture at 30 fps
//! (`nal::level_for`: 3.1 for context pictures, up to 4.0 for large inspect
//! stills). Context frames at 30 fps and one-shot inspect IDRs, both sized
//! from the captured display ([`geom::picture_size`]: aspect kept, no bars;
//! 1024×660 and 1376×890 on the recorded Mac). Every access unit starts with
//! a STIME SEI that carries the frame's capture time.
//!
//! The pure parts build and test on every system: [`stime`] (the SEI),
//! [`nal`] (Annex-B splitting, the SPS rewrite, assembling an access unit),
//! [`clock`] (time types and the mono ↔ NTP mapping), [`schedule`] (which
//! frame to take when) and [`geom`] (the picture size and its transform). Windows does the work
//! in `capture` (DXGI Desktop Duplication, or Windows Graphics Capture, and the
//! Direct3D 11 video processor: frames stay on the GPU), `encode` (Media Foundation, hardware first) and
//! `pipeline`, which ties them together on one thread.
//!
//! The edge types the session core consumes ([`CaptureMark`], [`clock::MonoTime`],
//! [`clock::NtpMs`], [`FrameSeq`], [`Epoch`]) are defined here, named after the
//! core spec, until they are wired to `portos-skydive-core`.
//!
//! `unsafe` is allowed only in `clock::os`, `capture` and `encode`, where each
//! block makes one call or pointer access and says why it is sound.

pub mod change;
pub mod clock;
#[cfg(all(windows, feature = "test-util"))]
mod video;
#[cfg(all(windows, feature = "test-util"))]
pub use video::LegacyDecoder;
pub mod flow;
pub mod geom;
pub mod nal;
pub mod pace;
pub mod schedule;
pub mod setup;
pub mod stime;

#[cfg(windows)]
#[allow(unsafe_code)]
mod capture;
#[cfg(windows)]
#[allow(unsafe_code)]
mod encode;
#[cfg(windows)]
mod pipeline;

#[cfg(windows)]
pub use capture::monitors;
#[cfg(all(windows, feature = "test-util"))]
pub use capture::probe::DesktopPixelProbe;
#[cfg(windows)]
pub use pipeline::{EncodedFrame, MediaConfig, PipelineInfo};
pub use setup::{CaptureMethod, CaptureSetup, CodecSetting, CodecSettings, EncoderInfo, GpuPriority, MediaSetup};
/// The video pipeline for Windows desktop capture.
#[cfg(windows)]
pub type MediaPipeline = pipeline::MediaPipeline<pipeline::WindowsCapture>;

use clock::{ClockMap, MonoTime, NtpMs};

/// Which display the pipeline captures: the primary one, or the granted
/// monitor by its `HMONITOR` handle.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum MonitorChoice {
    #[default]
    Primary,
    Handle(isize),
}

/// A display on the virtual desktop, in physical pixels (in a process that
/// is per-monitor DPI aware, as the worker is), and its effective DPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct MonitorRect {
    pub left: i32,
    pub top: i32,
    pub width: u32,
    pub height: u32,
    /// Effective DPI (96 is 100 %, 144 is 150 %).
    pub dpi: u32,
}

impl MonitorRect {
    /// Physical pixels per point (DIP).
    #[must_use]
    pub fn scale(&self) -> f64 {
        f64::from(self.dpi.max(1)) / f64::from(BASE_DPI)
    }
}

/// Whether the display changed since its pictures were fitted (plan §2.3):
/// the captured size, or the monitor's size, origin or DPI. `made_for` is the
/// captured size and monitor the current transforms were made for. (A change
/// of the granted display is a new pipeline: capture is bound to one monitor.)
#[must_use]
pub fn display_changed(made_for: (Size, MonitorRect), now: (Size, MonitorRect)) -> bool {
    made_for != now
}

/// What the worker should log once when it changes (the media crate has no
/// logger of its own).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct MediaWarnings {
    /// The captured size is not the monitor's size: the process is not per-monitor
    /// DPI aware (V2), so the monitor rect and DPI are logical, not physical.
    pub dpi_unaware: bool,
    /// Times the context lane stopped asking again for an IDR after
    /// [`schedule::KEYFRAME_MISSES`] (30) forced keyframes in a row came out as delta frames.
    pub keyframe_give_ups: u32,
}

/// One connected display.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MonitorInfo {
    pub handle: isize,
    pub rect: MonitorRect,
    pub primary: bool,
}

/// A frame's number in capture order, counting context and inspect frames
/// together. Starts at 1.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct FrameSeq(pub u64);

/// The display configuration a frame was captured in. It changes when the
/// captured display changes size, origin or DPI ([`display_changed`]), and
/// coordinates map only within one epoch.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash, Default)]
pub struct Epoch(pub u32);

/// Width and height in pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Size {
    pub width: u32,
    pub height: u32,
}

impl Size {
    #[must_use]
    pub const fn new(width: u32, height: u32) -> Self {
        Self { width, height }
    }
}

/// The recorded Mac's context picture (a 16-inch Mac laptop, 1728×1117 points
/// at 2×). The pipeline fits each picture to the captured display
/// ([`geom::picture_size`]); this is that size for the recorded display.
pub const CONTEXT_SIZE: Size = Size::new(1024, 660);
/// The recorded Mac's inspect still: one IDR, on request, for detail.
pub const INSPECT_SIZE: Size = Size::new(1376, 890);
/// Context frames a second: the reference's 30 fps context stream (`docs/skydive-windows-plan.md`
/// §8.4, video row; spec 5.1's 64 marks are 2.1 s at this rate).
pub const CONTEXT_FPS: u32 = 30;
/// The context lane's bit rate by default (bits a second; the instance's `context_bitrate_kbps`).
pub const CONTEXT_BITRATE: u32 = 2_000_000;
/// The inspect lane's bit rate by default: ten times the context's, for the detail an inspect
/// still is for (the instance's `inspect_bitrate_kbps`).
pub const INSPECT_BITRATE: u32 = 20_000_000;
/// The DPI of 100 % scaling (`USER_DEFAULT_SCREEN_DPI`, `WinUser.h`).
pub const BASE_DPI: u32 = 96;

/// Which picture a frame is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FrameKind {
    Context,
    Inspect,
}

/// The capture time of one frame, stamped once when it is taken. The same
/// value goes to the core (context freshness, inspect matching) and into the
/// frame's STIME SEI (invariant I8): `ntp_ms` is what the server reads back
/// as `input_video_capture_ntp_ms`, `mono` is on the model-visible clock.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CaptureMark {
    pub seq: FrameSeq,
    pub ntp_ms: NtpMs,
    pub mono: MonoTime,
    pub display_epoch: Epoch,
    pub inspect: bool,
}

impl CaptureMark {
    /// The mark of a frame taken at `mono`: its NTP time comes from the
    /// session's `clock` (W18), the one map the core converts with too, so
    /// the STIME and the core's view of the mark agree (I8).
    #[must_use]
    pub fn new(clock: &ClockMap, seq: FrameSeq, mono: MonoTime, display_epoch: Epoch, inspect: bool) -> Self {
        Self { seq, ntp_ms: clock.ntp_ms(mono), mono, display_epoch, inspect }
    }

    /// The STIME payload for this mark: the NTP time, the capture time in
    /// microseconds, and `source` (the source picture's own time, the same
    /// as `mono` unless the picture was repeated), in microseconds.
    #[must_use]
    pub fn stime(&self, source: MonoTime) -> stime::Stime {
        stime::Stime { ntp64: stime::ntp64_from_ms(self.ntp_ms), capture_us: self.mono.as_us(), source_us: source.as_us() }
    }
}

/// Why the media pipeline stopped or could not start.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum MediaError {
    /// A Windows call failed: which one, and the system's message.
    #[error("{what}: {message}")]
    Os {
        what: &'static str,
        message: String,
        /// The call's `HRESULT`, where it was one.
        code: Option<i32>,
    },
    /// No encoder or capture path is available on this computer.
    #[error("{0}")]
    Unsupported(&'static str),
    /// The encoder did not give a frame (or its drain) back in time.
    #[error("{0}")]
    Timeout(&'static str),
    /// A stalled MFT can be replaced without rebuilding the capture source.
    #[error("{0}")]
    EncoderStalled(&'static str),
    /// The encoder produced a malformed access unit.
    #[error("bad access unit: {0}")]
    Bitstream(#[from] nal::NalError),
}

/// The pipeline's first error, kept. A step can fail half-way (an encoder
/// reopen on a display change fails after the epoch was bumped, or the device
/// is lost), leaving lanes the pipeline cannot use; so once a step failed,
/// every later step returns the same error at once and does nothing, and the
/// caller rebuilds the pipeline.
#[derive(Debug, Default)]
#[cfg_attr(not(windows), allow(dead_code))]
pub(crate) struct Fatal(Option<MediaError>);

#[cfg_attr(not(windows), allow(dead_code))]
impl Fatal {
    /// Runs `body` unless an earlier run failed; keeps its error if it fails.
    pub(crate) fn run<T>(&mut self, body: impl FnOnce() -> Result<T, MediaError>) -> Result<T, MediaError> {
        if let Some(e) = &self.0 {
            return Err(e.clone());
        }
        let result = body();
        if let Err(e) = &result {
            self.0 = Some(e.clone());
        }
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A fake pipeline whose display change bumps the epoch and then fails to
    /// reopen an encoder, as `Lane::open` can.
    struct ReopenFails {
        epoch: u32,
        bodies: u32,
    }

    impl ReopenFails {
        fn step(&mut self, display_changed: bool) -> Result<u32, MediaError> {
            self.bodies += 1;
            if display_changed {
                self.epoch += 1;
                return Err(MediaError::Os { what: "ActivateObject", message: "no NVENC session left".into(), code: None });
            }
            Ok(1)
        }
    }

    #[test]
    fn after_a_failed_reopen_every_step_returns_the_same_error_and_does_nothing() {
        let mut fatal = Fatal::default();
        let mut p = ReopenFails { epoch: 1, bodies: 0 };
        assert_eq!(fatal.run(|| p.step(false)), Ok(1));
        let first = fatal.run(|| p.step(true)).unwrap_err();
        assert_eq!((p.epoch, p.bodies), (2, 2));
        for changed in [true, false, true] {
            assert_eq!(fatal.run(|| p.step(changed)), Err(first.clone()), "the same typed error");
        }
        assert_eq!((p.epoch, p.bodies), (2, 2), "no more epoch bumps: the body does not run");
    }

    #[test]
    fn a_mark_takes_its_ntp_time_from_the_injected_session_clock() {
        // Not a sampled clock: the session's, as the worker hands it over (W18).
        let clock = ClockMap { mono0: MonoTime(7_000_000_000), ntp0: NtpMs(3_990_000_000_123) };
        for mono in [MonoTime(7_000_000_000), MonoTime(7_033_333_333), MonoTime(6_999_999_999), MonoTime(9_876_543_210)] {
            let mark = CaptureMark::new(&clock, FrameSeq(4), mono, Epoch(2), false);
            assert_eq!(mark.ntp_ms, clock.ntp_ms(mono));
            let stime = mark.stime(mono);
            assert_eq!(stime.ntp_ms(), clock.ntp_ms(mark.mono), "the STIME carries the session clock's NTP time");
            assert_eq!(stime.capture_us, mono.as_us());
            assert_eq!((mark.seq, mark.display_epoch, mark.inspect), (FrameSeq(4), Epoch(2), false));
        }
        // A different session clock gives a different stamp for the same instant.
        let other = ClockMap { mono0: MonoTime(0), ntp0: NtpMs(3_990_000_000_000) };
        let mono = MonoTime(7_000_000_000);
        assert_ne!(
            CaptureMark::new(&other, FrameSeq(1), mono, Epoch(1), true).ntp_ms,
            CaptureMark::new(&clock, FrameSeq(1), mono, Epoch(1), true).ntp_ms
        );
    }

    #[test]
    fn a_move_or_a_dpi_change_alone_is_a_display_change() {
        let size = Size::new(2560, 1440);
        let rect = MonitorRect { left: 0, top: 0, width: 2560, height: 1440, dpi: 144 };
        let made_for = (size, rect);
        assert!(!display_changed(made_for, (size, rect)), "nothing changed");
        // Origin only: the same display moved on the virtual desktop.
        assert!(display_changed(made_for, (size, MonitorRect { left: -2560, ..rect })));
        assert!(display_changed(made_for, (size, MonitorRect { top: 200, ..rect })));
        // DPI only: same pixels, another scale (and so maybe another picture size).
        assert!(display_changed(made_for, (size, MonitorRect { dpi: 96, ..rect })));
        // Size: the captured size or the monitor's.
        assert!(display_changed(made_for, (Size::new(1920, 1080), rect)));
        assert!(display_changed(made_for, (size, MonitorRect { width: 1920, height: 1080, ..rect })));
        // The DPI-only change gives a different context picture here.
        let before = geom::picture_size(size, FrameKind::Context, rect.scale());
        let after = geom::picture_size(size, FrameKind::Context, MonitorRect { dpi: 96, ..rect }.scale());
        assert_ne!(before, after, "{before:?} at 150 % vs {after:?} at 100 %");
    }
}
