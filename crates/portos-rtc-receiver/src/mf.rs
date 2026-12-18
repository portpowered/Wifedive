//! H.264 decoding with the Media Foundation decoder that ships with Windows.
//!
//! It decodes every profile cameras send (Ring sends High), uses the GPU
//! when it can, and follows the stream when the camera switches encodings
//! mid-session (new parameter sets, a new size): the decoder reports a
//! stream change and the output format is read again.
//!
//! Every `unsafe` block makes one COM call or pointer access and says why
//! it is sound.

use std::mem::ManuallyDrop;

use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264DecoderMFT, CODECAPI_AVLowLatencyMode, IMFMediaType, IMFSample, IMFTransform, MF_E_NOTACCEPTING,
    MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_MT_DEFAULT_STRIDE, MF_MT_FRAME_SIZE, MF_MT_MAJOR_TYPE,
    MF_MT_MINIMUM_DISPLAY_APERTURE, MF_MT_SUBTYPE, MF_VERSION, MFCreateMediaType, MFCreateMemoryBuffer, MFCreateSample, MFMediaType_Video,
    MFSTARTUP_NOSOCKET, MFShutdown, MFStartup, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_BEGIN_STREAMING,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_OUTPUT_DATA_BUFFER, MFT_OUTPUT_STREAM_PROVIDES_SAMPLES, MFVideoFormat_H264, MFVideoFormat_NV12,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx};
use windows::core::{GUID, IUnknown};

/// Sample times only need to increase; 30 frames a second is as good as any.
const FRAME_TICKS: i64 = 333_333;

/// The decoder's current output: NV12 with `height` rows (the coded height,
/// rounded up to whole macroblocks) of `stride` bytes, of which `crop` is the picture.
#[derive(Debug, Clone, Copy)]
struct OutputFormat {
    height: usize,
    stride: usize,
    crop: (usize, usize, usize, usize),
    provides_samples: bool,
    sample_size: u32,
}

pub struct MfDecoder {
    mft: IMFTransform,
    format: Option<OutputFormat>,
    time: i64,
}

fn err(what: &str, e: &windows::core::Error) -> String {
    format!("Media Foundation {what}: {e}")
}

impl MfDecoder {
    pub fn new() -> Result<Self, String> {
        // SAFETY: initializes COM on this thread; no pointers are passed. A
        // thread already in another apartment still works with the decoder,
        // so the result is not checked.
        let _ = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        // SAFETY: plain call; balanced by MFShutdown in Drop.
        unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) }.map_err(|e| err("startup", &e))?;
        // SAFETY: the CLSID is a valid static GUID and no outer object is given.
        let mft: IMFTransform = unsafe { CoCreateInstance(&CLSID_MSH264DecoderMFT, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(|e| err("H.264 decoder", &e))?;
        // SAFETY: plain COM call on a live interface.
        if let Ok(attributes) = unsafe { mft.GetAttributes() } {
            // SAFETY: the key is a valid static GUID. Low latency: a picture out
            // for every frame in, instead of the decoder holding some back.
            let _ = unsafe { attributes.SetUINT32(&CODECAPI_AVLowLatencyMode, 1) };
        }
        // SAFETY: plain COM call.
        let input: IMFMediaType = unsafe { MFCreateMediaType() }.map_err(|e| err("media type", &e))?;
        // SAFETY: both arguments are valid static GUIDs.
        unsafe { input.SetGUID(&MF_MT_MAJOR_TYPE, &MFMediaType_Video) }.map_err(|e| err("media type", &e))?;
        // SAFETY: both arguments are valid static GUIDs.
        unsafe { input.SetGUID(&MF_MT_SUBTYPE, &MFVideoFormat_H264) }.map_err(|e| err("media type", &e))?;
        // SAFETY: plain COM call with a live media type.
        unsafe { mft.SetInputType(0, &input, 0) }.map_err(|e| err("input type", &e))?;
        let mut decoder = Self { mft, format: None, time: 0 };
        decoder.read_output_format()?;
        // SAFETY: plain COM calls; the messages take no parameter.
        let _ = unsafe { decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_BEGIN_STREAMING, 0) };
        // SAFETY: as above.
        let _ = unsafe { decoder.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) };
        Ok(decoder)
    }

    /// Picks NV12 output and reads its size, after start and after every
    /// stream change.
    fn read_output_format(&mut self) -> Result<(), String> {
        for index in 0.. {
            // SAFETY: plain COM call; an index past the end returns an error.
            let Ok(kind) = (unsafe { self.mft.GetOutputAvailableType(0, index) }) else { break };
            // SAFETY: the key is a valid static GUID.
            let subtype: GUID = unsafe { kind.GetGUID(&MF_MT_SUBTYPE) }.unwrap_or_default();
            if subtype != MFVideoFormat_NV12 {
                continue;
            }
            // SAFETY: plain COM call with a live media type.
            unsafe { self.mft.SetOutputType(0, &kind, 0) }.map_err(|e| err("output type", &e))?;
            // SAFETY: the key is a valid static GUID.
            let size = unsafe { kind.GetUINT64(&MF_MT_FRAME_SIZE) }.map_err(|e| err("frame size", &e))?;
            let width = usize::try_from(size >> 32).unwrap_or(0);
            let height = usize::try_from(size & 0xffff_ffff).unwrap_or(0);
            // SAFETY: the key is a valid static GUID.
            let stride =
                unsafe { kind.GetUINT32(&MF_MT_DEFAULT_STRIDE) }.ok().and_then(|s| usize::try_from(s).ok()).filter(|&s| s >= width);
            let crop = aperture(&kind).filter(|&(x, y, w, h)| x + w <= width && y + h <= height && w > 0 && h > 0);
            // SAFETY: plain COM call.
            let info = unsafe { self.mft.GetOutputStreamInfo(0) }.map_err(|e| err("output stream", &e))?;
            #[allow(clippy::cast_sign_loss)] // a flag value, not a number
            let provides = MFT_OUTPUT_STREAM_PROVIDES_SAMPLES.0 as u32;
            self.format = Some(OutputFormat {
                height,
                stride: stride.unwrap_or(width),
                crop: crop.unwrap_or((0, 0, width, height)),
                provides_samples: info.dwFlags & provides != 0,
                sample_size: info.cbSize,
            });
            return Ok(());
        }
        Err("Media Foundation: the H.264 decoder offers no NV12 output".into())
    }

    /// Decodes one access unit (Annex B). Converts the newest picture it
    /// yields into `pixels` (0RGB) and returns its size; `None` while no
    /// picture is ready, as before the first keyframe.
    pub fn decode(&mut self, annex_b: &[u8], pixels: &mut Vec<u32>) -> Result<Option<(usize, usize)>, String> {
        let sample = self.input_sample(annex_b)?;
        let mut size = None;
        for _ in 0..2 {
            // SAFETY: plain COM call with a live sample.
            match unsafe { self.mft.ProcessInput(0, &sample, 0) } {
                Ok(()) => break,
                // Full: take its pictures out, then offer the frame again.
                Err(e) if e.code() == MF_E_NOTACCEPTING => size = self.drain(pixels)?.or(size),
                Err(e) => return Err(err("decode", &e)),
            }
        }
        Ok(self.drain(pixels)?.or(size))
    }

    /// Asks the decoder for the pictures it is still holding back (some Windows editions keep the
    /// first one despite low latency) and converts the newest. The stream goes on after it.
    #[allow(dead_code)] // `portos-skydive-media` includes this file for replay and never flushes
    pub fn flush(&mut self, pixels: &mut Vec<u32>) -> Result<Option<(usize, usize)>, String> {
        // SAFETY: plain COM call; the message takes no parameter.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }.map_err(|e| err("drain", &e))?;
        self.drain(pixels)
    }

    fn input_sample(&mut self, data: &[u8]) -> Result<IMFSample, String> {
        let len = u32::try_from(data.len()).map_err(|_| "access unit too large".to_owned())?;
        // SAFETY: plain call.
        let buffer = unsafe { MFCreateMemoryBuffer(len) }.map_err(|e| err("buffer", &e))?;
        let mut ptr: *mut u8 = std::ptr::null_mut();
        // SAFETY: `ptr` is a valid place for the buffer's address.
        unsafe { buffer.Lock(&raw mut ptr, None, None) }.map_err(|e| err("buffer", &e))?;
        if !ptr.is_null() {
            // SAFETY: the buffer was made `len` bytes long and is locked, so
            // `ptr` points to `len` writable bytes that do not overlap `data`.
            unsafe { std::ptr::copy_nonoverlapping(data.as_ptr(), ptr, data.len()) };
        }
        // SAFETY: balances the Lock above.
        unsafe { buffer.Unlock() }.map_err(|e| err("buffer", &e))?;
        // SAFETY: plain COM call; `len` is within the buffer.
        unsafe { buffer.SetCurrentLength(len) }.map_err(|e| err("buffer", &e))?;
        // SAFETY: plain call.
        let sample = unsafe { MFCreateSample() }.map_err(|e| err("sample", &e))?;
        // SAFETY: plain COM call with a live buffer.
        unsafe { sample.AddBuffer(&buffer) }.map_err(|e| err("sample", &e))?;
        // SAFETY: plain COM call.
        unsafe { sample.SetSampleTime(self.time) }.map_err(|e| err("sample", &e))?;
        self.time += FRAME_TICKS;
        Ok(sample)
    }

    /// Takes every picture the decoder has ready, converting the newest.
    fn drain(&mut self, pixels: &mut Vec<u32>) -> Result<Option<(usize, usize)>, String> {
        let mut size = None;
        // A stream change is followed by pictures; anything else ends the loop.
        for _ in 0..64 {
            let Some(format) = self.format else { return Ok(size) };
            let provided = if format.provides_samples { None } else { Some(Self::output_sample(format.sample_size)?) };
            let mut out = [MFT_OUTPUT_DATA_BUFFER {
                dwStreamID: 0,
                pSample: ManuallyDrop::new(provided),
                dwStatus: 0,
                pEvents: ManuallyDrop::new(None),
            }];
            let mut status = 0u32;
            // SAFETY: `out` is one valid MFT_OUTPUT_DATA_BUFFER and `status` a valid place for the status.
            let result = unsafe { self.mft.ProcessOutput(0, &mut out, &raw mut status) };
            // Take ownership back so the sample and any events are released.
            let sample = ManuallyDrop::into_inner(std::mem::replace(&mut out[0].pSample, ManuallyDrop::new(None)));
            drop(ManuallyDrop::into_inner(std::mem::replace(&mut out[0].pEvents, ManuallyDrop::new(None))));
            match result {
                Ok(()) => {
                    if let Some(sample) = sample {
                        size = Some(convert(&sample, format, pixels)?);
                    }
                }
                Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => return Ok(size),
                Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => self.read_output_format()?,
                Err(e) => return Err(err("decode", &e)),
            }
        }
        Ok(size)
    }

    fn output_sample(size: u32) -> Result<IMFSample, String> {
        // SAFETY: plain call.
        let buffer = unsafe { MFCreateMemoryBuffer(size) }.map_err(|e| err("buffer", &e))?;
        // SAFETY: plain call.
        let sample = unsafe { MFCreateSample() }.map_err(|e| err("sample", &e))?;
        // SAFETY: plain COM call with a live buffer.
        unsafe { sample.AddBuffer(&buffer) }.map_err(|e| err("sample", &e))?;
        Ok(sample)
    }
}

impl Drop for MfDecoder {
    fn drop(&mut self) {
        // SAFETY: balances the MFStartup in `new`.
        let _ = unsafe { MFShutdown() };
    }
}

/// The picture inside the coded frame (`MF_MT_MINIMUM_DISPLAY_APERTURE`):
/// x, y, width, height.
fn aperture(kind: &IMFMediaType) -> Option<(usize, usize, usize, usize)> {
    // MFVideoArea: OffsetX {u16 fract, i16 value}, OffsetY likewise, SIZE {i32 cx, i32 cy}.
    let mut blob = [0u8; 16];
    // SAFETY: the key is a valid static GUID and `blob` is writable for its length.
    unsafe { kind.GetBlob(&MF_MT_MINIMUM_DISPLAY_APERTURE, &mut blob, None) }.ok()?;
    let x = i16::from_le_bytes([blob[2], blob[3]]);
    let y = i16::from_le_bytes([blob[6], blob[7]]);
    let w = i32::from_le_bytes([blob[8], blob[9], blob[10], blob[11]]);
    let h = i32::from_le_bytes([blob[12], blob[13], blob[14], blob[15]]);
    Some((usize::try_from(x).ok()?, usize::try_from(y).ok()?, usize::try_from(w).ok()?, usize::try_from(h).ok()?))
}

/// Converts the NV12 picture in `sample` to 0RGB, cropped.
fn convert(sample: &IMFSample, format: OutputFormat, pixels: &mut Vec<u32>) -> Result<(usize, usize), String> {
    // SAFETY: plain COM call.
    let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(|e| err("picture", &e))?;
    let mut ptr: *mut u8 = std::ptr::null_mut();
    let mut len = 0u32;
    // SAFETY: `ptr` and `len` are valid places for the buffer's address and length.
    unsafe { buffer.Lock(&raw mut ptr, None, Some(&raw mut len)) }.map_err(|e| err("picture", &e))?;
    let needed = format.stride * format.height * 3 / 2;
    let result = if ptr.is_null() || (len as usize) < needed {
        Err(format!("Media Foundation picture: {len} bytes, expected {needed}"))
    } else {
        // SAFETY: the buffer is locked and `len` bytes long from `ptr`; the
        // slice is dropped before Unlock below.
        let data = unsafe { std::slice::from_raw_parts(ptr, len as usize) };
        let (luma, chroma) = data.split_at(format.stride * format.height);
        Ok(crate::video::nv12_to_0rgb(luma, chroma, format.stride, format.crop, pixels))
    };
    // SAFETY: balances the Lock above.
    let _ = unsafe { buffer.Unlock() };
    result
}
