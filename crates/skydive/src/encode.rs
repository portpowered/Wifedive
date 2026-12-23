//! The surface's pictures as H.264 for the engine's paced video lane
//! ([`portos_skydive_session::edge::Pictures`]): `OpenH264`, constrained baseline, no B-frames, one frame in
//! flight, a keyframe only on request or every two seconds. Each access unit starts with the STIME
//! SEI and carries the SPS at the level the server is told (`write_access_unit`).
//!
//! The lane asks every slot. With no new picture the last one is encoded again (a tiny P frame);
//! before the first picture a grey one stands in. If the encoder fails the still grey picture of
//! the engine's synthetic lane goes instead, so a call never stalls on a codec error.

use std::sync::Arc;
use std::sync::atomic::Ordering;

use openh264::OpenH264API;
use openh264::encoder::{BitRate, Encoder, EncoderConfig, FrameRate, FrameType, IntraFramePeriod, RateControlMode, UsageType};
use openh264::formats::{RgbaSliceU8, YUVBuffer};
use portos_skydive_media::clock::NtpMs;
use portos_skydive_media::nal::{level_for, write_access_unit};
use portos_skydive_media::stime::{Stime, ntp64_from_ms};
use portos_skydive_session::edge::{PictureChange, Pictures};
use portos_skydive_transport::synthetic::{FRAME_RATE, STIME_CLOCK_GAP_US, StillPicture};

use crate::surface::{Shared, Size};

/// Bits a second for the pictures at 30 fps: enough for a 1280x720 game view. Other frame rates
/// scale it, so each frame keeps the same bits.
const BITRATE: u32 = 2_500_000;
/// A keyframe at least this often (seconds), so a lost one heals.
const KEYFRAME_SECONDS: u32 = 2;

pub(crate) struct SurfacePictures {
    shared: Arc<Shared>,
    size: Size,
    encoder: Option<Encoder>,
    yuv: YUVBuffer,
    level: u8,
    fallback: StillPicture,
    out: Vec<u8>,
    keyframe: bool,
    failed: bool,
    pub(crate) tap: Option<crate::config::SentTap>,
    /// The `seen` of the picture being encoded, and of the last one reported as a change.
    seen: u64,
    reported: u64,
}

impl SurfacePictures {
    /// Pictures at `fps` frames a second (the call's [`crate::ConfigBuilder::frame_rate`]).
    pub(crate) fn new(shared: Arc<Shared>, fps: u32) -> Self {
        let size = shared.picture;
        let bitrate = u32::try_from(u64::from(BITRATE) * u64::from(fps) / u64::from(FRAME_RATE)).unwrap_or(u32::MAX);
        #[allow(clippy::cast_precision_loss)] // 5 to 120
        let config = EncoderConfig::new()
            .bitrate(BitRate::from_bps(bitrate))
            .max_frame_rate(FrameRate::from_hz(fps as f32))
            .usage_type(UsageType::ScreenContentRealTime)
            .rate_control_mode(RateControlMode::Bitrate)
            .skip_frames(false)
            .intra_frame_period(IntraFramePeriod::from_num_frames(KEYFRAME_SECONDS * fps))
            .num_threads(1);
        let encoder = match Encoder::with_api_config(OpenH264API::from_source(), config) {
            Ok(e) => Some(e),
            Err(e) => {
                tracing::warn!("skydive: the H.264 encoder did not start ({e}); sending a still picture");
                None
            }
        };
        let grey = vec![128; size.pixels() * 3 / 2];
        shared.wanted.store(true, Ordering::Release);
        Self {
            yuv: YUVBuffer::from_vec(grey, size.width as usize, size.height as usize),
            level: level_for(portos_skydive_media::Size::new(size.width, size.height), fps),
            fallback: StillPicture::new(size.width, size.height),
            failed: encoder.is_none(),
            tap: None,
            seen: 0,
            reported: 0,
            encoder,
            shared,
            size,
            out: Vec::new(),
            keyframe: true,
        }
    }

    fn encode(&mut self, capture_ntp_ms: u64, clock_us: u64) -> Option<(Vec<u8>, bool)> {
        if let Some(picture) = self.shared.take() {
            self.seen = self.seen.max(picture.seen);
            self.yuv.read_rgba8(RgbaSliceU8::new(&picture.rgba, (self.size.width as usize, self.size.height as usize)));
        }
        let encoder = self.encoder.as_mut()?;
        if std::mem::take(&mut self.keyframe) {
            encoder.force_intra_frame();
        }
        let encoded = match encoder.encode(&self.yuv) {
            Ok(bits) => bits,
            Err(e) => {
                tracing::warn!("skydive: the H.264 encoder failed ({e}); sending a still picture from now on");
                return None;
            }
        };
        let keyframe = matches!(encoded.frame_type(), FrameType::IDR | FrameType::I);
        let bytes = encoded.to_vec();
        let stime = Stime {
            ntp64: ntp64_from_ms(NtpMs(capture_ntp_ms)),
            capture_us: clock_us,
            source_us: clock_us.saturating_sub(STIME_CLOCK_GAP_US),
        };
        match write_access_unit(&bytes, &stime, self.level, &mut self.out) {
            Ok(info) => Some((self.out.clone(), keyframe || info.idr)),
            Err(e) => {
                tracing::warn!("skydive: an encoded picture could not be framed ({e:?}); sending a still picture from now on");
                None
            }
        }
    }
}

impl Pictures for SurfacePictures {
    fn next_access_unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool) {
        let unit = self.unit(capture_ntp_ms, clock_us);
        if let Some(tap) = self.tap.as_mut() {
            tap(&unit.0, unit.1);
        }
        unit
    }

    fn request_keyframe(&mut self) {
        self.keyframe = true;
        self.fallback.request_keyframe();
    }

    fn coded_size(&self) -> Option<[u32; 2]> {
        Some([self.size.width, self.size.height])
    }

    /// A picture whose `seen` grew is the first to show those inputs: the engine measures the
    /// model's reaction from it.
    fn change(&mut self) -> Option<PictureChange> {
        let marker = self.seen > self.reported;
        self.reported = self.seen;
        Some(PictureChange { marker })
    }

    fn wait_for_fresh(&mut self, timeout: std::time::Duration) -> bool {
        self.shared.wait_fresh(timeout)
    }
}

impl SurfacePictures {
    fn unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool) {
        if !self.failed {
            if let Some(unit) = self.encode(capture_ntp_ms, clock_us) {
                return unit;
            }
            self.failed = true;
            self.fallback.request_keyframe();
        }
        self.fallback.next_access_unit(capture_ntp_ms, clock_us)
    }
}

impl Drop for SurfacePictures {
    fn drop(&mut self) {
        self.shared.wanted.store(false, Ordering::Release);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;
    use crate::surface::{Frame, surface};
    use portos_skydive_media::nal::{nal_type, nal_units, parse_sps};

    #[test]
    fn a_pushed_picture_becomes_an_access_unit_with_stime_first() {
        let (surface, frames) = surface(Size::new(320, 240));
        let mut pictures = SurfacePictures::new(surface.shared.clone(), FRAME_RATE);
        assert!(frames.wanted(), "a running lane wants pictures");
        let px = vec![200; 320 * 240 * 4];
        frames.push(Frame::Rgba { width: 320, height: 240, stride: 320 * 4, pixels: &px });
        let (unit, keyframe) = pictures.next_access_unit(1_000, 5_000);
        assert!(keyframe, "the first picture is a keyframe");
        let kinds: Vec<u8> = nal_units(&unit).map(nal_type).collect();
        assert_eq!(kinds.first(), Some(&6), "STIME SEI first: {kinds:?}");
        assert!(kinds.contains(&7) && kinds.contains(&5), "SPS and IDR: {kinds:?}");
        let sps = nal_units(&unit).find(|n| nal_type(n) == 7).unwrap();
        let info = parse_sps(sps).unwrap();
        assert_eq!((info.width, info.height), (320, 240));
        let (_, keyframe) = pictures.next_access_unit(1_033, 38_000);
        assert!(!keyframe, "then P frames");
        pictures.request_keyframe();
        assert!(pictures.next_access_unit(1_066, 71_000).1, "a keyframe on request");
        drop(pictures);
        assert!(!frames.wanted(), "no lane, no pictures wanted");
    }

    #[test]
    fn the_first_picture_showing_a_newer_input_is_a_marker() {
        let (surface, frames) = surface(Size::new(320, 240));
        let mut pictures = SurfacePictures::new(surface.shared.clone(), FRAME_RATE);
        let px = vec![90; 320 * 240 * 4];
        let picture = Frame::Rgba { width: 320, height: 240, stride: 320 * 4, pixels: &px };
        let mut next = |seen: Option<u64>| {
            if let Some(seen) = seen {
                frames.push_seen(picture, std::time::Instant::now(), seen);
            }
            pictures.next_access_unit(0, 0);
            pictures.change().map(|c| c.marker)
        };
        assert_eq!(next(Some(0)), Some(false), "nothing acknowledged yet");
        assert_eq!(next(Some(1)), Some(true), "input 1 is on screen");
        assert_eq!(next(None), Some(false), "the same picture again is no news");
        assert_eq!(next(Some(1)), Some(false), "a new picture of the same input is not either");
        assert_eq!(next(Some(3)), Some(true));
    }
}
