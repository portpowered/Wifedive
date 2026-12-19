use super::{CONTEXT_BITRATE, ClockMap, ENCODE_WAIT_MS, INSPECT_BITRATE, MonitorChoice};
use crate::pace::Pacing;
/// What the pipeline captures and how it encodes.
#[derive(Debug, Clone, Copy)]
pub struct MediaConfig {
    /// The display to capture (the granted one; primary by default).
    pub monitor: MonitorChoice,
    /// The session's clock pair (W18), sampled once by the worker: every
    /// mark's NTP time comes from it.
    pub clock: ClockMap,
    /// How context frames are paced (`video_base_fps`, `video_max_fps`,
    /// `video_predict_refreshes`, `video_hold_steady_ms`, `video_after_action_ms`). The encoders
    /// are opened at the most frames a second it sends, at the level for that rate
    /// ([`Pacing::encoder_fps`], [`Pacing::level`]).
    pub pacing: Pacing,
    pub context_bitrate: u32,
    pub inspect_bitrate: u32,
    /// Use a hardware encoder when there is one.
    pub hardware: bool,
    /// How long one step waits for the encoder.
    pub encode_wait_ms: u32,
}

impl MediaConfig {
    /// The primary display, the default pacing (a steady 30 fps), hardware first, stamped with `clock`.
    #[must_use]
    pub fn new(clock: ClockMap) -> Self {
        Self {
            monitor: MonitorChoice::Primary,
            clock,
            pacing: Pacing::default(),
            context_bitrate: CONTEXT_BITRATE,
            inspect_bitrate: INSPECT_BITRATE,
            hardware: true,
            encode_wait_ms: ENCODE_WAIT_MS,
        }
    }
}
