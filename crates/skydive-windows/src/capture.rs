//! The session engine's capture lane on this computer's screen: the media crate's `MediaPipeline`
//! (Desktop Duplication or Windows Graphics Capture, then Media Foundation H.264) as the lane's
//! [`FrameSource`], and where the droid's avatar windows are ([`avatar_windows`]) for the engine's
//! [`AvatarWatch`].

use std::sync::Arc;

use portos_skydive_input::executor::EpochMaps;
use portos_skydive_media::change::{Avatar, WindowRect};
use portos_skydive_media::clock::{ClockMap, MonoTime};
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::pace::{InputHint, Pacing};
use portos_skydive_media::{
    EncodedFrame, FrameKind, MediaConfig, MediaError, MediaPipeline, MediaSetup, MediaWarnings, MonitorChoice, MonitorRect,
};
use portos_skydive_session::clock::SessionClock;
use portos_skydive_session::edge::capture::avatar::AvatarWatch;
use portos_skydive_session::edge::capture::{CaptureLane, FIRST_FRAME_MS, Frame, FrameSource};

/// The encoder's bitrates in bits a second (`context_bitrate_kbps`, `inspect_bitrate_kbps`), the
/// context video's pacing (`video_base_fps`, `video_max_fps`, `video_predict_refreshes`), the
/// encoders' speed (`encoder_quality_vs_speed`), the device's GPU priority
/// (`video_gpu_priority`) and how the display is captured (`video_capture`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VideoRates {
    pub context: u32,
    pub inspect: u32,
    pub pacing: Pacing,
    pub quality_vs_speed: u32,
    pub gpu_priority: u32,
    pub capture: portos_skydive_media::CaptureMethod,
}

impl Default for VideoRates {
    fn default() -> Self {
        Self {
            context: portos_skydive_media::CONTEXT_BITRATE,
            inspect: portos_skydive_media::INSPECT_BITRATE,
            pacing: Pacing::default(),
            quality_vs_speed: portos_skydive_media::setup::QUALITY_VS_SPEED,
            gpu_priority: portos_skydive_media::setup::GPU_PRIORITY,
            capture: portos_skydive_media::CaptureMethod::Duplication,
        }
    }
}

/// The pipeline as the lane's frame source. It lives on the lane's thread only: its COM and Media
/// Foundation objects stay on the thread that made them.
struct Pipeline(MediaPipeline);

impl FrameSource for Pipeline {
    fn drain_changes(&mut self, closing: bool, emit: &mut dyn FnMut(portos_skydive_media::change::Change)) {
        if closing {
            self.0.finish_changes();
        }
        while let Some(sample) = self.0.take_change() {
            emit(sample);
        }
    }
    fn set_clock(&mut self, clock: ClockMap) {
        self.0.set_clock(clock);
    }

    fn step(&mut self, on_frame: &mut dyn FnMut(Frame<'_>)) -> Result<u32, MediaError> {
        self.0.step(&mut |f: EncodedFrame<'_>| {
            on_frame(Frame {
                mark: f.mark,
                kind: f.kind,
                letterbox: f.letterbox,
                annex_b: f.annex_b,
                source: f.source,
                arrived: f.arrived_at,
                source_fresh: f.source_fresh,
                reason: f.reason,
                postponed: f.postponed,
                submitted: f.submitted_at,
                encoded: f.encoded_at,
                accepted: f.accepted_at,
                inspect_selected: f.inspect_selected_at,
            });
        })
    }

    fn next_due(&self) -> MonoTime {
        self.0.next_due()
    }

    fn arm_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) -> bool {
        match self.0.on_arrival(wake) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("skydive media: capture cannot wake the lane ({e}); stepping on the frame clock only");
                false
            }
        }
    }

    fn take_prediction(&mut self) -> Option<portos_skydive_media::pace::Prediction> {
        self.0.take_prediction()
    }

    fn stalled_encoder(&self) -> Option<FrameKind> {
        self.0.stalled_encoder()
    }

    fn restart_encoder(&mut self, prefer_software: bool) -> Result<(), MediaError> {
        self.0.restart_encoder(prefer_software)
    }

    fn request_inspect(&mut self) {
        self.0.request_inspect();
    }

    fn inspect_pending(&self) -> bool {
        self.0.inspect_pending()
    }

    fn cancel_inspect(&mut self) {
        self.0.cancel_inspect();
    }

    fn request_keyframe(&mut self) {
        self.0.request_keyframe();
    }

    fn letterbox(&self, kind: FrameKind) -> Letterbox {
        self.0.letterbox(kind)
    }

    fn monitor_rect(&self) -> MonitorRect {
        self.0.monitor_rect()
    }

    fn warnings(&self) -> MediaWarnings {
        self.0.warnings()
    }

    fn setup(&self) -> Option<MediaSetup> {
        Some(self.0.setup())
    }
}

/// The real lane: `monitor` captured and encoded at `rates` by a `MediaPipeline` built on the lane's
/// own thread before this returns (it waits up to [`FIRST_FRAME_MS`] for the first picture). Its
/// marks are stamped with the session's clock once the call starts the lane. The process must be
/// per-monitor DPI aware (V2) before this, or the monitor's rect and DPI are logical. `avatar`,
/// when given, says where the droid's avatar window is: its tiles are left out of change
/// detection. It lives as long as the lane's thread.
///
/// # Errors
/// `MediaError::Unsupported` when this computer has no display capture or H.264 encoder, or the
/// system's error.
pub fn lane(
    monitor: MonitorChoice,
    rates: VideoRates,
    maps: Arc<EpochMaps>,
    hint: Arc<InputHint>,
    avatar: Option<AvatarWatch>,
) -> Result<CaptureLane, MediaError> {
    // Replaced by the session's own clock when the call starts the lane (`FrameSource::set_clock`).
    let clock = SessionClock::sample().media;
    let config = MediaConfig {
        monitor,
        context_bitrate: rates.context,
        inspect_bitrate: rates.inspect,
        pacing: rates.pacing,
        quality_vs_speed: rates.quality_vs_speed,
        gpu_priority: rates.gpu_priority,
        capture: rates.capture,
        ..MediaConfig::new(clock)
    };
    CaptureLane::spawn(
        move || {
            let mut pipeline = MediaPipeline::new(config, FIRST_FRAME_MS)?;
            pipeline.set_input_hint(Arc::clone(&hint));
            if let Some(watch) = &avatar {
                pipeline.set_avatar(watch.cell());
            }
            Ok(Pipeline(pipeline))
        },
        maps,
    )
}

/// The visible, not minimized or cloaked, top-level windows of `pids`, in physical pixels (the
/// process is per-monitor DPI aware): the `look` the engine's [`AvatarWatch`] polls.
#[must_use]
pub fn avatar_windows(pids: &[u32]) -> Avatar {
    use portos_windows_desktop::{visible_frame, windows_of_process};
    Avatar::new(pids.iter().flat_map(|&pid| windows_of_process(pid)).filter_map(visible_frame).map(|r| WindowRect {
        left: r.left,
        top: r.top,
        right: r.left.saturating_add_unsigned(r.width),
        bottom: r.top.saturating_add_unsigned(r.height),
    }))
}
