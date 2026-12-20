//! What the encoders and the GPU device were asked for and what took effect: the encoder's name,
//! the codec settings it accepted and refused, our GPU scheduling priority, and whether the
//! encoder's event delivery runs on an MMCSS work queue. Fixed-size and `Copy`, so the capture
//! lane can hand it on every step without allocating; built on every system, filled on Windows.

use std::fmt;
use std::ops::RangeInclusive;

use crate::Size;

/// `CODECAPI_AVEncCommonQualityVsSpeed` by default: 0, the fastest encode (Microsoft documents the
/// value as 0 to 100, lower is faster and lower quality).
pub const QUALITY_VS_SPEED: u32 = 0;
/// The values `CODECAPI_AVEncCommonQualityVsSpeed` takes.
pub const QUALITY_VS_SPEED_RANGE: RangeInclusive<u32> = 0..=100;
/// Our Direct3D device's GPU thread priority by default (`IDXGIDevice::SetGPUThreadPriority`):
/// the highest, so capture, scaling and the encoder's input are scheduled ahead of other
/// processes' normal GPU work.
pub const GPU_PRIORITY: u32 = 7;
/// The values we ask for: 0 leaves Windows's default (the API also takes -7 to -1, which would
/// only make our frames later).
pub const GPU_PRIORITY_RANGE: RangeInclusive<u32> = 0..=7;

/// A codec setting the encoder is given. Each is optional: an encoder that refuses one runs with
/// its own default there.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum CodecSetting {
    /// `CODECAPI_AVEncCommonRateControlMode`: constant bit rate.
    RateControl,
    /// `CODECAPI_AVEncCommonMeanBitRate`.
    MeanBitrate,
    /// `CODECAPI_AVLowLatencyMode`.
    LowLatency,
    /// `CODECAPI_AVEncMPVGOPSize`: no periodic IDR.
    GopSize,
    /// `CODECAPI_AVEncMPVDefaultBPictureCount` = 0.
    NoBFrames,
    /// `CODECAPI_AVEncCommonQualityVsSpeed` (`encoder_quality_vs_speed`).
    QualityVsSpeed,
}

impl CodecSetting {
    pub const ALL: [Self; 6] =
        [Self::RateControl, Self::MeanBitrate, Self::LowLatency, Self::GopSize, Self::NoBFrames, Self::QualityVsSpeed];

    /// The setting's name in `get-status` and the call history.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::RateControl => "rate_control_cbr",
            Self::MeanBitrate => "mean_bitrate",
            Self::LowLatency => "low_latency",
            Self::GopSize => "gop_size",
            Self::NoBFrames => "no_b_frames",
            Self::QualityVsSpeed => "quality_vs_speed",
        }
    }

    const fn bit(self) -> u16 {
        1 << self as u8
    }
}

/// A set of [`CodecSetting`]s.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CodecSettings(u16);

impl CodecSettings {
    pub fn insert(&mut self, s: CodecSetting) {
        self.0 |= s.bit();
    }

    #[must_use]
    pub const fn contains(self, s: CodecSetting) -> bool {
        self.0 & s.bit() != 0
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    /// The settings in the set, in [`CodecSetting::ALL`]'s order.
    pub fn iter(self) -> impl Iterator<Item = CodecSetting> {
        CodecSetting::ALL.into_iter().filter(move |s| self.contains(*s))
    }
}

/// The longest encoder name kept, in bytes (longer names are cut at a character boundary).
pub const NAME_BYTES: usize = 64;

/// An encoder's friendly name, kept inline.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct EncoderName {
    bytes: [u8; NAME_BYTES],
    len: u8,
}

impl EncoderName {
    #[must_use]
    pub fn as_str(&self) -> &str {
        std::str::from_utf8(&self.bytes[..usize::from(self.len)]).unwrap_or_default()
    }
}

impl From<&str> for EncoderName {
    fn from(s: &str) -> Self {
        let mut end = s.len().min(NAME_BYTES);
        while !s.is_char_boundary(end) {
            end -= 1;
        }
        let mut bytes = [0; NAME_BYTES];
        bytes[..end].copy_from_slice(&s.as_bytes()[..end]);
        Self { bytes, len: u8::try_from(end).unwrap_or(0) }
    }
}

impl fmt::Display for EncoderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

impl fmt::Debug for EncoderName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(self.as_str(), f)
    }
}

/// Which encoder runs and how.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools)] // independent facts about the encoder, not a mode
pub struct EncoderInfo {
    pub name: EncoderName,
    pub hardware: bool,
    /// An asynchronous (event-driven) transform, as hardware encoders are.
    pub asynchronous: bool,
    pub size: Size,
    /// Codec settings the encoder took.
    pub accepted: CodecSettings,
    /// Codec settings the encoder refused (it runs with its defaults there).
    pub refused: CodecSettings,
    /// The encoder's events are delivered on an MMCSS work queue (an asynchronous encoder only).
    pub mmcss_events: bool,
    /// The encoder registered its own worker threads with MMCSS (`IMFRealTimeClientEx`, offered
    /// by some encoders only).
    pub mmcss_threads: bool,
}

/// Our Direct3D device's GPU thread priority: what was asked, and what the device reports after.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GpuPriority {
    /// What was asked (0: left at Windows's default, nothing was called).
    pub asked: i32,
    /// What the device reports after the call; `None` if it could not be read.
    pub effective: Option<i32>,
    /// Windows refused the asked priority (the device keeps its default).
    pub refused: bool,
}

/// How the display is captured (`video_capture`).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum CaptureMethod {
    /// DXGI Desktop Duplication (`IDXGIOutputDuplication`), the cursor drawn in by us. The default:
    /// while it runs, Windows does not hold mouse button presses until the next refresh, as it does
    /// while a Graphics Capture session runs (about 10 ms a click, measured at 60 Hz).
    #[default]
    Duplication,
    /// Windows Graphics Capture (`GraphicsCaptureSession`), the cursor drawn in by Windows. The
    /// fallback when Desktop Duplication cannot start.
    GraphicsCapture,
}

impl CaptureMethod {
    pub const ALL: [Self; 2] = [Self::Duplication, Self::GraphicsCapture];

    /// The setting's value, and the method's name in `get-status` and the call history.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Duplication => "duplication",
            Self::GraphicsCapture => "graphics_capture",
        }
    }

    /// The method a `video_capture` value names; `None` for any other text.
    #[must_use]
    pub fn parse(value: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.label() == value)
    }
}

/// The capture method asked for and the one running: Desktop Duplication falls back to Graphics
/// Capture when it cannot start (no output of the display on the device's adapter, as on some
/// hybrid-GPU laptops; `DXGI_ERROR_UNSUPPORTED`; `E_ACCESSDENIED`; no first picture).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CaptureSetup {
    pub asked: CaptureMethod,
    pub used: CaptureMethod,
    /// Why the asked method did not start (the step that failed), when `used` is not `asked`.
    pub fallback: Option<&'static str>,
    /// The failed step's `HRESULT`, where it was a Windows call.
    pub fallback_code: Option<i32>,
}

impl CaptureSetup {
    /// The fallback's reason with its `HRESULT`: `duplicate the display (unsupported), HRESULT
    /// 0x887A0004`.
    #[must_use]
    pub fn fallback_reason(&self) -> Option<String> {
        let why = self.fallback?;
        Some(match self.fallback_code {
            // The HRESULT's bits, as Windows prints them.
            #[allow(clippy::cast_sign_loss)]
            Some(code) => format!("{why}, HRESULT {:#010X}", code as u32),
            None => why.to_owned(),
        })
    }
}

/// What a running pipeline set up: both encoders, the device's GPU priority and the capture method.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MediaSetup {
    pub context: EncoderInfo,
    pub inspect: EncoderInfo,
    pub gpu_priority: GpuPriority,
    pub capture: CaptureSetup,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_settings_set_lists_its_members_in_order() {
        let mut s = CodecSettings::default();
        assert!(s.is_empty());
        s.insert(CodecSetting::QualityVsSpeed);
        s.insert(CodecSetting::RateControl);
        assert!(s.contains(CodecSetting::RateControl) && !s.contains(CodecSetting::GopSize));
        assert_eq!(s.iter().map(CodecSetting::label).collect::<Vec<_>>(), ["rate_control_cbr", "quality_vs_speed"]);
        assert_eq!(CodecSetting::ALL.len(), CodecSetting::ALL.iter().map(|s| s.label()).collect::<std::collections::HashSet<_>>().len());
    }

    #[test]
    fn capture_methods_parse_their_labels_and_nothing_else() {
        assert_eq!(CaptureMethod::default(), CaptureMethod::Duplication);
        for m in CaptureMethod::ALL {
            assert_eq!(CaptureMethod::parse(m.label()), Some(m));
        }
        assert_eq!(CaptureMethod::parse("graphics_capture"), Some(CaptureMethod::GraphicsCapture));
        for bad in ["", "Duplication", "wgc", "dda", " duplication"] {
            assert_eq!(CaptureMethod::parse(bad), None, "{bad:?}");
        }
    }

    #[test]
    fn a_fallback_reason_carries_its_hresult() {
        let mut s = CaptureSetup { used: CaptureMethod::GraphicsCapture, ..CaptureSetup::default() };
        assert_eq!(s.fallback_reason(), None);
        s.fallback = Some("no picture from display capture");
        assert_eq!(s.fallback_reason().as_deref(), Some("no picture from display capture"));
        (s.fallback, s.fallback_code) = (Some("duplicate the display (unsupported)"), Some(0x887A_0004_u32.cast_signed()));
        assert_eq!(s.fallback_reason().as_deref(), Some("duplicate the display (unsupported), HRESULT 0x887A0004"));
    }

    #[test]
    fn a_long_name_is_cut_at_a_character_boundary() {
        assert_eq!(EncoderName::from("NVIDIA H.264 Encoder MFT").as_str(), "NVIDIA H.264 Encoder MFT");
        let long = "é".repeat(NAME_BYTES);
        let cut = EncoderName::from(long.as_str());
        assert_eq!(cut.as_str(), "é".repeat(NAME_BYTES / 2));
        assert_eq!(format!("{cut:?}"), format!("{:?}", cut.as_str()));
    }
}
