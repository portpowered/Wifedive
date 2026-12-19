//! Opening an encoder: codec settings, the H.264 output and NV12 input types, the output sample the
//! software path needs, and the start-of-stream messages.

use windows::Win32::Media::MediaFoundation::{
    CODECAPI_AVEncCommonMeanBitRate, CODECAPI_AVEncCommonQualityVsSpeed, CODECAPI_AVEncCommonRateControlMode,
    CODECAPI_AVEncMPVDefaultBPictureCount, CODECAPI_AVEncMPVGOPSize, CODECAPI_AVLowLatencyMode, ICodecAPI, IMFMediaType, IMFSample,
    IMFTransform, MF_MT_AVG_BITRATE, MF_MT_FRAME_RATE, MF_MT_FRAME_SIZE, MF_MT_INTERLACE_MODE, MF_MT_MAJOR_TYPE, MF_MT_MPEG2_LEVEL,
    MF_MT_MPEG2_PROFILE, MF_MT_PIXEL_ASPECT_RATIO, MF_MT_SUBTYPE, MFCreateMediaType, MFMediaType_Video, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264,
    MFVideoInterlace_Progressive, eAVEncCommonRateControlMode_CBR, eAVEncH264VProfile_Base,
};
use windows::Win32::System::Variant::VARIANT;
use windows::core::GUID;

use super::EncodeParams;
use super::media::{memory_sample, nv12_input_type, set_guid, set_u32, set_u64};
use crate::MediaError;
use crate::capture::os;
use crate::setup::{CodecSetting, CodecSettings};

/// Media Foundation packs a pair of u32s (width:height, numerator:denominator) as `high << 32 | low`.
const HIGH_HALF: u32 = u32::BITS;
/// A square pixel: 1:1.
const SQUARE_PIXEL: u64 = (1 << HIGH_HALF) | 1;
/// H.264 Baseline's `profile_idc` (ITU-T H.264 A.2.1), should the enum not convert.
const BASELINE_PROFILE_IDC: u32 = 66;

/// The codec API key of a setting.
const fn key(setting: CodecSetting) -> &'static GUID {
    match setting {
        CodecSetting::RateControl => &CODECAPI_AVEncCommonRateControlMode,
        CodecSetting::MeanBitrate => &CODECAPI_AVEncCommonMeanBitRate,
        CodecSetting::LowLatency => &CODECAPI_AVLowLatencyMode,
        CodecSetting::GopSize => &CODECAPI_AVEncMPVGOPSize,
        CodecSetting::NoBFrames => &CODECAPI_AVEncMPVDefaultBPictureCount,
        CodecSetting::QualityVsSpeed => &CODECAPI_AVEncCommonQualityVsSpeed,
    }
}

/// The value `params` gives a setting; `None`: not set (the encoder's default).
fn value(setting: CodecSetting, params: EncodeParams) -> Option<VARIANT> {
    Some(match setting {
        CodecSetting::RateControl => VARIANT::from(u32::try_from(eAVEncCommonRateControlMode_CBR.0).unwrap_or(0)),
        CodecSetting::MeanBitrate => VARIANT::from(params.bitrate),
        CodecSetting::LowLatency => VARIANT::from(true),
        CodecSetting::GopSize => VARIANT::from(params.gop),
        CodecSetting::NoBFrames => VARIANT::from(0u32),
        CodecSetting::QualityVsSpeed => VARIANT::from(params.quality_vs_speed?),
    })
}

/// Applies the codec settings, each on its own: those the encoder took, and those it refused (it
/// runs with its defaults there).
pub(super) fn apply_codec_settings(codec: &ICodecAPI, params: EncodeParams) -> (CodecSettings, CodecSettings) {
    let (mut accepted, mut refused) = (CodecSettings::default(), CodecSettings::default());
    for setting in CodecSetting::ALL {
        let Some(value) = value(setting, params) else { continue };
        // SAFETY: the key is a valid static GUID and `value` outlives the call.
        if unsafe { codec.SetValue(key(setting), &raw const value) }.is_ok() {
            accepted.insert(setting);
        } else {
            refused.insert(setting);
        }
    }
    (accepted, refused)
}

/// Sets the H.264 output type, then the NV12 input type, at the picture size and frame rate.
pub(super) fn set_media_types(mft: &IMFTransform, params: EncodeParams) -> Result<(), MediaError> {
    let size = (u64::from(params.size.width) << HIGH_HALF) | u64::from(params.size.height);
    let rate = (u64::from(params.fps) << HIGH_HALF) | 1;
    // SAFETY: plain call.
    let output: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(os("media type"))?;
    set_guid(&output, &MF_MT_MAJOR_TYPE, &MFMediaType_Video)?;
    set_guid(&output, &MF_MT_SUBTYPE, &MFVideoFormat_H264)?;
    set_u32(&output, &MF_MT_AVG_BITRATE, params.bitrate)?;
    set_u64(&output, &MF_MT_FRAME_SIZE, size)?;
    set_u64(&output, &MF_MT_FRAME_RATE, rate)?;
    set_u64(&output, &MF_MT_PIXEL_ASPECT_RATIO, SQUARE_PIXEL)?;
    set_u32(&output, &MF_MT_INTERLACE_MODE, u32::try_from(MFVideoInterlace_Progressive.0).unwrap_or(2))?;
    set_u32(&output, &MF_MT_MPEG2_PROFILE, u32::try_from(eAVEncH264VProfile_Base.0).unwrap_or(BASELINE_PROFILE_IDC))?;
    if let Some(level) = params.level {
        set_u32(&output, &MF_MT_MPEG2_LEVEL, level)?;
    }
    // SAFETY: plain COM call with a live media type.
    unsafe { mft.SetOutputType(0, &output, 0) }.map_err(os("encoder output type"))?;

    let input = nv12_input_type(mft)?;
    set_u64(&input, &MF_MT_FRAME_SIZE, size)?;
    set_u64(&input, &MF_MT_FRAME_RATE, rate)?;
    set_u64(&input, &MF_MT_PIXEL_ASPECT_RATIO, SQUARE_PIXEL)?;
    set_u32(&input, &MF_MT_INTERLACE_MODE, u32::try_from(MFVideoInterlace_Progressive.0).unwrap_or(2))?;
    // SAFETY: plain COM call with a live media type.
    unsafe { mft.SetInputType(0, &input, 0) }.map_err(os("encoder input type"))
}

/// The sample the encoder writes into, when it does not provide its own.
pub(super) fn output_sample(mft: &IMFTransform, params: EncodeParams) -> Result<Option<IMFSample>, MediaError> {
    // SAFETY: plain COM call.
    let stream = unsafe { mft.GetOutputStreamInfo(0) }.map_err(os("encoder output stream"))?;
    #[allow(clippy::cast_sign_loss)] // flag bits
    let provides = (MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 | MFT_OUTPUT_STREAM_CAN_PROVIDE_SAMPLES.0) as u32;
    if stream.dwFlags & provides != 0 {
        return Ok(None);
    }
    let frame_bytes = super::nv12_bytes(params.size);
    Ok(Some(memory_sample(stream.cbSize.max(frame_bytes))?.1))
}

pub(super) fn start_streaming(mft: &IMFTransform) -> Result<(), MediaError> {
    // SAFETY: plain COM calls; the messages take no parameter.
    unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) }.map_err(os("encoder start"))?;
    // SAFETY: as above.
    unsafe { mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }.map_err(os("encoder start"))
}
