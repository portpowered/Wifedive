//! The media crate's `MediaPipeline` as the real lane's [`FrameSource`], and the lane on it.

use std::sync::Arc;

use portos_skydive_input::executor::EpochMaps;
use portos_skydive_media::clock::{ClockMap, MonoTime};
use portos_skydive_media::geom::Letterbox;
use portos_skydive_media::pace::{InputHint, Pacing};
use portos_skydive_media::{
    EncodedFrame, FrameKind, MediaConfig, MediaError, MediaPipeline, MediaSetup, MediaWarnings, MonitorChoice, MonitorRect,
};

use super::avatar::AvatarWatch;
use super::{CaptureLane, FIRST_FRAME_MS, Frame, FrameSource};
use crate::clock::SessionClock;
use crate::edge::MediaLane;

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

impl FrameSource for MediaPipeline {
    fn drain_changes(&mut self, closing: bool, emit: &mut dyn FnMut(portos_skydive_media::change::Change)) {
        if closing {
            self.finish_changes();
        }
        while let Some(sample) = self.take_change() {
            emit(sample);
        }
    }
    fn set_clock(&mut self, clock: ClockMap) {
        Self::set_clock(self, clock);
    }

    fn step(&mut self, on_frame: &mut dyn FnMut(Frame<'_>)) -> Result<u32, MediaError> {
        Self::step(self, &mut |f: EncodedFrame<'_>| {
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
        Self::next_due(self)
    }

    fn arm_wake(&mut self, wake: Arc<dyn Fn() + Send + Sync>) -> bool {
        match self.on_arrival(wake) {
            Ok(()) => true,
            Err(e) => {
                tracing::warn!("skydive media: capture cannot wake the lane ({e}); stepping on the frame clock only");
                false
            }
        }
    }

    fn take_prediction(&mut self) -> Option<portos_skydive_media::pace::Prediction> {
        Self::take_prediction(self)
    }

    fn stalled_encoder(&self) -> Option<FrameKind> {
        Self::stalled_encoder(self)
    }

    fn restart_encoder(&mut self, prefer_software: bool) -> Result<(), MediaError> {
        Self::restart_encoder(self, prefer_software)
    }

    fn request_inspect(&mut self) {
        Self::request_inspect(self);
    }

    fn inspect_pending(&self) -> bool {
        Self::inspect_pending(self)
    }

    fn cancel_inspect(&mut self) {
        Self::cancel_inspect(self);
    }

    fn request_keyframe(&mut self) {
        Self::request_keyframe(self);
    }

    fn letterbox(&self, kind: FrameKind) -> Letterbox {
        Self::letterbox(self, kind)
    }

    fn monitor_rect(&self) -> MonitorRect {
        Self::monitor_rect(self)
    }

    fn warnings(&self) -> MediaWarnings {
        Self::warnings(self)
    }

    fn setup(&self) -> Option<MediaSetup> {
        Some(Self::setup(self))
    }
}

impl MediaLane {
    /// The real lane: `monitor` captured and encoded at `rates` by a `MediaPipeline` built on the lane's own
    /// thread before this returns (it waits up to [`FIRST_FRAME_MS`] for the first picture). Its
    /// marks are stamped with the session's clock once the call starts the lane. The process must
    /// be per-monitor DPI aware (V2) before this, or the monitor's rect and DPI are logical.
    /// `avatar`, when given, says where the droid's avatar window is: its tiles are left out of
    /// change detection. It lives as long as the lane's thread.
    ///
    /// # Errors
    /// `MediaError::Unsupported` when this computer has no display capture or H.264 encoder, or
    /// the system's error.
    pub fn real(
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
                Ok(pipeline)
            },
            maps,
        )
    }
}
