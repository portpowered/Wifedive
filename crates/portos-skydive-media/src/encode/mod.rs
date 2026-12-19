//! W6 on Windows: Media Foundation's H.264 encoder. A hardware encoder on
//! the capture adapter when there is one (it reads the NV12 surfaces through
//! the DXGI device manager: no copy to the CPU), otherwise Microsoft's
//! software encoder, which is the one path that reads the scaled picture
//! back. Low-latency, CBR, no B-frames; an IDR when asked.
//!
//! Hardware encoders are asynchronous: they say when they want input and
//! when output is ready through their event queue. The events are taken
//! with `BeginGetEvent` and a callback that signals a Win32 event, so every
//! wait has a deadline. The callback runs on an MMCSS work queue, and an
//! encoder that offers `IMFRealTimeClientEx` is asked to register its own
//! threads with MMCSS too; either may be refused, and what took effect is in
//! [`EncoderInfo`].
//!
//! Every codec setting is optional (an encoder that refuses one keeps its
//! default there); speed is preferred over quality
//! (`CODECAPI_AVEncCommonQualityVsSpeed`, `encoder_quality_vs_speed`).
//!
//! Every `unsafe` block makes one COM or Win32 call or pointer access and
//! says why it is sound.

// `#[implement]` generates `#[inline(always)]` helpers.
#![allow(clippy::inline_always)]

// The offline owner tool shares the receiver's MF source and existing Windows
// bindings. No decoder or extra dependency in the shipping capture path.
#[cfg(test)]
mod bench;
mod configure;
mod events;
mod media;
#[cfg(feature = "test-util")]
#[path = "../../../portos-rtc-receiver/src/mf.rs"]
pub(crate) mod replay;
mod runtime;

use events::Events;
use media::{event, friendly_name, hardware_encoders, memory_sample, read_back, with_locked};
pub(crate) use runtime::{MfRuntime, device_manager};

use std::mem::ManuallyDrop;

use windows::Win32::Graphics::Direct3D11::{D3D11_CPU_ACCESS_READ, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D};
use windows::Win32::Media::MediaFoundation::{
    CLSID_MSH264EncoderMFT, CODECAPI_AVEncVideoForceKeyFrame, ICodecAPI, IMF2DBuffer, IMFActivate, IMFDXGIDeviceManager, IMFMediaBuffer,
    IMFRealTimeClientEx, IMFSample, IMFShutdown, IMFTransform, METransformDrainComplete, METransformHaveOutput, METransformNeedInput,
    MF_E_NOTACCEPTING, MF_E_TRANSFORM_NEED_MORE_INPUT, MF_E_TRANSFORM_STREAM_CHANGE, MF_TRANSFORM_ASYNC, MF_TRANSFORM_ASYNC_UNLOCK,
    MFCreateDXGISurfaceBuffer, MFCreateSample, MFT_MESSAGE_COMMAND_DRAIN, MFT_MESSAGE_NOTIFY_END_OF_STREAM,
    MFT_MESSAGE_NOTIFY_START_OF_STREAM, MFT_MESSAGE_SET_D3D_MANAGER, MFT_OUTPUT_DATA_BUFFER,
};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::System::Variant::VARIANT;
use windows::core::{IUnknown, Interface};

use crate::capture::{Gpu, os};
use crate::clock::{self, MonoTime, NS_PER_MS};
pub(crate) use crate::setup::EncoderInfo;
use crate::{MediaError, Size};

#[derive(Debug, Clone, Copy)]
pub struct EncodeParams {
    pub size: Size,
    pub fps: u32,
    pub bitrate: u32,
    pub gop: u32,
    /// `MF_MT_MPEG2_LEVEL`, or the encoder's choice.
    pub level: Option<u32>,
    /// How long to wait for the encoder before giving the frame up for now.
    pub wait_ms: u32,
    /// `CODECAPI_AVEncCommonQualityVsSpeed` (0 fastest to 100 best quality); `None` leaves the
    /// encoder's default.
    pub quality_vs_speed: Option<u32>,
}

/// The MMCSS task index `IMFRealTimeClientEx::RegisterThreadsEx` is given: 0 asks for a new one.
const NEW_TASK: u32 = 0;
/// The base priority of the encoder's MMCSS-registered threads and work items, relative to the
/// task's: the task's own.
const TASK_BASE_PRIORITY: i32 = 0;

/// Asks an encoder that offers `IMFRealTimeClientEx` to register its threads with MMCSS and to
/// run its work items on `queue` (the events' MMCSS queue). Whether the threads were registered.
fn register_realtime(mft: &IMFTransform, queue: Option<u32>) -> bool {
    if !events::mmcss_allowed() {
        return false;
    }
    let Ok(client) = mft.cast::<IMFRealTimeClientEx>() else { return false };
    let mut task = NEW_TASK;
    // SAFETY: `task` is a valid place for the task index; the class name is a static string.
    let registered = unsafe { client.RegisterThreadsEx(&raw mut task, events::MMCSS_TASK, TASK_BASE_PRIORITY) }.is_ok();
    if let Some(queue) = queue {
        // SAFETY: plain COM call with a queue we hold locked for the encoder's life.
        let _ = unsafe { client.SetWorkQueueEx(queue, TASK_BASE_PRIORITY) };
    }
    registered
}

/// Where each access unit the encoder gives back goes, with its sample time.
pub(crate) enum EncodeEvent<'a> {
    Accepted(MonoTime),
    Output(&'a [u8], i64),
}

fn output(notify: &mut dyn FnMut(EncodeEvent<'_>)) -> impl FnMut(&[u8], i64) -> Result<(), MediaError> + '_ {
    move |data, time| {
        notify(EncodeEvent::Output(data, time));
        Ok(())
    }
}

pub(crate) type OnOutput<'a> = dyn FnMut(&[u8], i64) -> Result<(), MediaError> + 'a;

/// The encoder's input for one NV12 surface: a sample wrapping the surface
/// (hardware), or a sample with its own memory copy of it (software).
struct Input {
    sample: IMFSample,
    memory: Option<IMFMediaBuffer>,
}

/// How long [`H264Encoder::collect`] looks for queued output. The event
/// callback runs on a Media Foundation thread, so a queued event can take a
/// moment to be signalled.
const COLLECT_MS: u64 = 2;
/// A soft wait for output. A later call can pick up a delayed frame.
const OUTPUT_WAIT_MS: u64 = 100;
/// How long the encoder's shutdown waits for its outstanding event request.
const SHUTDOWN_WAIT_NS: u64 = 500 * NS_PER_MS;
/// The most outputs one synchronous pull takes before it gives the loop back.
const PULLS_MAX: usize = 8;
/// Media Foundation's sample-time unit: 100 ns ticks in a second.
const TICKS_PER_S: i64 = 10_000_000;

/// Bytes of an NV12 picture of `size`: a full-size luma plane and two quarter-size chroma planes.
pub(super) const fn nv12_bytes(size: Size) -> u32 {
    /// Luma plus both chroma planes, in quarter-pixel units: 4 + 1 + 1.
    const QUARTERS_PER_PIXEL: u32 = 6;
    const QUARTER: u32 = 4;
    size.width * size.height * QUARTERS_PER_PIXEL / QUARTER
}

/// One H.264 encoder at one picture size.
pub struct H264Encoder {
    // Field order is drop order: the transform before its activation object.
    mft: IMFTransform,
    codec: Option<ICodecAPI>,
    events: Option<Events>,
    inputs: Vec<Input>,
    /// The software path's CPU-readable copy (used only during `encode`).
    staging: Option<ID3D11Texture2D>,
    out_sample: Option<IMFSample>,
    activate: Option<IMFActivate>,
    params: EncodeParams,
    credits: u32,
    pub info: EncoderInfo,
}

impl H264Encoder {
    /// A hardware encoder on the GPU's adapter if `hardware` and one works,
    /// otherwise the software encoder.
    pub(crate) fn new(gpu: &Gpu, manager: &IMFDXGIDeviceManager, params: EncodeParams, hardware: bool) -> Result<Self, MediaError> {
        if hardware && let Some(encoder) = Self::on_adapter(gpu, manager, params)? {
            return Ok(encoder);
        }
        Self::open_software(params)
    }

    pub(crate) fn on_adapter(gpu: &Gpu, manager: &IMFDXGIDeviceManager, params: EncodeParams) -> Result<Option<Self>, MediaError> {
        Ok(hardware_encoders(gpu)?.into_iter().find_map(|activate| Self::open_hardware(activate, manager, params).ok()))
    }

    fn open_hardware(activate: IMFActivate, manager: &IMFDXGIDeviceManager, params: EncodeParams) -> Result<Self, MediaError> {
        let name = friendly_name(&activate).unwrap_or_else(|| "hardware H.264 encoder".to_owned());
        // SAFETY: plain COM call.
        let mft: IMFTransform = unsafe { activate.ActivateObject() }.map_err(os("hardware encoder"))?;
        // SAFETY: plain COM call.
        let attributes = unsafe { mft.GetAttributes() }.map_err(os("encoder attributes"))?;
        // SAFETY: the key is a valid static GUID.
        let asynchronous = unsafe { attributes.GetUINT32(&MF_TRANSFORM_ASYNC) }.unwrap_or(0) == 1;
        if asynchronous {
            // SAFETY: the key is a valid static GUID.
            unsafe { attributes.SetUINT32(&MF_TRANSFORM_ASYNC_UNLOCK, 1) }.map_err(os("unlock encoder"))?;
        }
        // SAFETY: the manager pointer stays valid: the encoder takes its own reference.
        unsafe { mft.ProcessMessage(MFT_MESSAGE_SET_D3D_MANAGER, manager.as_raw() as usize) }.map_err(os("encoder Direct3D manager"))?;
        let events = if asynchronous { Some(Events::new(mft.cast().map_err(os("encoder events"))?)?) } else { None };
        let queue = events.as_ref().and_then(Events::queue);
        let mmcss_threads = register_realtime(&mft, queue);
        let mut encoder = Self::configure(mft, params, &name, true, asynchronous, events)?;
        encoder.info.mmcss_events = queue.is_some();
        encoder.info.mmcss_threads = mmcss_threads;
        encoder.activate = Some(activate);
        Ok(encoder)
    }

    pub(crate) fn open_software(params: EncodeParams) -> Result<Self, MediaError> {
        // SAFETY: the CLSID is a valid static GUID and no outer object is given.
        let mft: IMFTransform = unsafe { CoCreateInstance(&CLSID_MSH264EncoderMFT, None::<&IUnknown>, CLSCTX_INPROC_SERVER) }
            .map_err(os("software encoder"))?;
        let mmcss_threads = register_realtime(&mft, None);
        let mut encoder = Self::configure(mft, params, "Microsoft H.264 software encoder", false, false, None)?;
        encoder.info.mmcss_threads = mmcss_threads;
        Ok(encoder)
    }

    fn configure(
        mft: IMFTransform,
        params: EncodeParams,
        name: &str,
        hardware: bool,
        asynchronous: bool,
        events: Option<Events>,
    ) -> Result<Self, MediaError> {
        let codec: Option<ICodecAPI> = mft.cast().ok();
        let (accepted, refused) = codec.as_ref().map_or_default(|codec| configure::apply_codec_settings(codec, params));
        configure::set_media_types(&mft, params)?;
        let out_sample = configure::output_sample(&mft, params)?;
        configure::start_streaming(&mft)?;
        Ok(Self {
            mft,
            codec,
            events,
            inputs: Vec::new(),
            staging: None,
            out_sample,
            activate: None,
            params,
            credits: 0,
            info: EncoderInfo {
                name: name.into(),
                hardware,
                asynchronous,
                size: params.size,
                accepted,
                refused,
                mmcss_events: false,
                mmcss_threads: false,
            },
        })
    }

    /// Prepares an input sample for each NV12 surface the scaler writes: one
    /// wrapping the surface (hardware), or one with its own memory and a
    /// shared staging texture to read the surface back (software). One per
    /// surface, so a sample still inside the encoder is never rewritten.
    pub(crate) fn bind<'a>(&mut self, gpu: &Gpu, surfaces: impl Iterator<Item = &'a ID3D11Texture2D>) -> Result<(), MediaError> {
        self.inputs.clear();
        self.staging = None;
        let mut surfaces = surfaces.peekable();
        if !self.info.hardware {
            let mut desc = D3D11_TEXTURE2D_DESC::default();
            let first = surfaces.peek().ok_or(MediaError::Unsupported("no surface to encode"))?;
            // SAFETY: `desc` is a valid place for the description.
            unsafe { first.GetDesc(&raw mut desc) };
            desc.Usage = D3D11_USAGE_STAGING;
            desc.BindFlags = 0;
            #[allow(clippy::cast_sign_loss)] // flag bits
            let read = D3D11_CPU_ACCESS_READ.0 as u32;
            desc.CPUAccessFlags = read;
            let mut staging = None;
            // SAFETY: `desc` is a valid description and `staging` a valid place for the result.
            unsafe { gpu.device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging)) }.map_err(os("staging texture"))?;
            self.staging = Some(staging.ok_or(MediaError::Unsupported("no staging texture"))?);
            for _ in surfaces {
                let (buffer, sample) = memory_sample(nv12_bytes(self.params.size))?;
                self.inputs.push(Input { sample, memory: Some(buffer) });
            }
            return Ok(());
        }
        for surface in surfaces {
            // SAFETY: the IID matches the texture's interface; subresource 0 exists.
            let buffer = unsafe { MFCreateDXGISurfaceBuffer(&ID3D11Texture2D::IID, surface, 0, false) }.map_err(os("surface buffer"))?;
            if let Ok(buffer2d) = buffer.cast::<IMF2DBuffer>() {
                // SAFETY: plain COM call.
                if let Ok(len) = unsafe { buffer2d.GetContiguousLength() } {
                    // SAFETY: plain COM call; `len` is the buffer's own length.
                    let _ = unsafe { buffer.SetCurrentLength(len) };
                }
            }
            // SAFETY: plain call.
            let sample = unsafe { MFCreateSample() }.map_err(os("sample"))?;
            // SAFETY: plain COM call with a live buffer.
            unsafe { sample.AddBuffer(&buffer) }.map_err(os("sample"))?;
            self.inputs.push(Input { sample, memory: None });
        }
        Ok(())
    }

    /// Encodes surface `index` (the texture `surface`) at `time` (100 ns).
    /// Calls `on_output` with each access unit that comes out (Annex-B, the
    /// encoder's buffer, valid only during the call) and its sample time;
    /// returns how many came out. Usually one: this frame's, but an encoder
    /// may give it back later. With `drain`, the encoder is drained after
    /// this frame, so everything it holds comes out now (or a timeout error).
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode(
        &mut self,
        gpu: &Gpu,
        index: usize,
        surface: &ID3D11Texture2D,
        time: i64,
        force_idr: bool,
        drain: bool,
        notify: &mut dyn FnMut(EncodeEvent<'_>),
    ) -> Result<u32, MediaError> {
        if force_idr && let Some(codec) = &self.codec {
            let one = VARIANT::from(1u32);
            // SAFETY: the key is a valid static GUID and `one` outlives the call.
            unsafe { codec.SetValue(&CODECAPI_AVEncVideoForceKeyFrame, &raw const one) }.map_err(os("force keyframe"))?;
        }
        let input = self.inputs.get(index).ok_or(MediaError::Unsupported("surface not bound to the encoder"))?;
        if let (Some(staging), Some(memory)) = (&self.staging, &input.memory) {
            read_back(gpu, surface, staging, memory, self.params.size)?;
        }
        let sample = input.sample.clone();
        // SAFETY: plain COM call.
        unsafe { sample.SetSampleTime(time) }.map_err(os("sample time"))?;
        // SAFETY: plain COM call.
        unsafe { sample.SetSampleDuration(TICKS_PER_S / i64::from(self.params.fps.max(1))) }.map_err(os("sample time"))?;
        self.submit(&sample, drain, notify)
    }

    fn submit(&mut self, sample: &IMFSample, drain: bool, notify: &mut dyn FnMut(EncodeEvent<'_>)) -> Result<u32, MediaError> {
        let deadline = clock::now().add_ns(u64::from(self.params.wait_ms) * NS_PER_MS);
        let mut produced = 0;
        if self.events.is_some() {
            while self.credits == 0 {
                match self.next_event(deadline)? {
                    Some(kind) if kind == event(METransformNeedInput.0) => self.credits += 1,
                    Some(kind) if kind == event(METransformHaveOutput.0) => produced += self.pull(&mut output(notify))?,
                    Some(_) => {}
                    None => return Err(MediaError::EncoderStalled("the encoder did not ask for input in time")),
                }
            }
            let accepted = clock::now();
            // SAFETY: plain COM call with a live sample.
            unsafe { self.mft.ProcessInput(0, sample, 0) }.map_err(os("encode"))?;
            notify(EncodeEvent::Accepted(accepted));
            self.credits -= 1;
            if drain {
                return Ok(produced + self.drain(&mut output(notify))?);
            }
            // Some async transforms need another sample before emitting output. A credit means
            // the next tick can supply it; waiting here just burns the timeout.
            let output_deadline = clock::now().add_ns(OUTPUT_WAIT_MS * NS_PER_MS);
            while produced == 0 && self.credits == 0 {
                match self.next_event(output_deadline)? {
                    Some(kind) if kind == event(METransformNeedInput.0) => self.credits += 1,
                    Some(kind) if kind == event(METransformHaveOutput.0) => produced += self.pull(&mut output(notify))?,
                    Some(_) => {}
                    // Not out yet: it comes with a later frame.
                    None => break,
                }
            }
            if produced == 0 && self.credits > 0 {
                produced += self.collect(&mut output(notify))?;
            }
        } else {
            for attempt in 0..2 {
                let accepted = clock::now();
                // SAFETY: plain COM call with a live sample.
                match unsafe { self.mft.ProcessInput(0, sample, 0) } {
                    Ok(()) => {
                        notify(EncodeEvent::Accepted(accepted));
                        break;
                    }
                    Err(e) if e.code() == MF_E_NOTACCEPTING && attempt == 0 => produced += self.pull_all(&mut output(notify))?,
                    Err(e) => return Err(os("encode")(e)),
                }
            }
            if drain {
                return Ok(produced + self.drain(&mut output(notify))?);
            }
            produced += self.pull_all(&mut output(notify))?;
        }
        Ok(produced)
    }

    /// Hands over output the encoder already has, without waiting for more:
    /// queued events (spending at most `COLLECT_MS`), or for a synchronous
    /// encoder whatever `ProcessOutput` gives.
    pub fn collect(&mut self, on_output: &mut OnOutput<'_>) -> Result<u32, MediaError> {
        if self.events.is_none() {
            return self.pull_all(on_output);
        }
        let deadline = clock::now().add_ns(COLLECT_MS * NS_PER_MS);
        let mut produced = 0;
        loop {
            match self.next_event(deadline)? {
                Some(kind) if kind == event(METransformNeedInput.0) => self.credits += 1,
                Some(kind) if kind == event(METransformHaveOutput.0) => produced += self.pull(on_output)?,
                Some(_) => {}
                None => return Ok(produced),
            }
        }
    }

    /// Ends the stream and takes everything the encoder holds, then starts a
    /// new stream. Waits up to the encode wait; a drain that does not finish
    /// is a [`MediaError::EncoderStalled`].
    pub fn drain(&mut self, on_output: &mut OnOutput<'_>) -> Result<u32, MediaError> {
        let deadline = clock::now().add_ns(u64::from(self.params.wait_ms) * NS_PER_MS);
        self.drain_until(deadline, on_output)
    }

    /// Microsoft's order: end of stream, drain, take output until drained,
    /// then start of stream. The restarted encoder asks for input afresh.
    fn drain_until(&mut self, deadline: MonoTime, on_output: &mut OnOutput<'_>) -> Result<u32, MediaError> {
        // SAFETY: plain COM call; the message takes no parameter.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_END_OF_STREAM, 0) }.map_err(os("end encoder stream"))?;
        // SAFETY: plain COM call; the message takes no parameter.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_COMMAND_DRAIN, 0) }.map_err(os("drain encoder"))?;
        let mut produced = 0;
        if self.events.is_some() {
            loop {
                match self.next_event(deadline)? {
                    Some(kind) if kind == event(METransformHaveOutput.0) => produced += self.pull(on_output)?,
                    Some(kind) if kind == event(METransformDrainComplete.0) => break,
                    Some(_) => {}
                    None => return Err(MediaError::EncoderStalled("the encoder did not finish draining in time")),
                }
            }
        } else {
            produced += self.pull_all(on_output)?;
        }
        // SAFETY: plain COM call; the message takes no parameter.
        unsafe { self.mft.ProcessMessage(MFT_MESSAGE_NOTIFY_START_OF_STREAM, 0) }.map_err(os("encoder restart"))?;
        self.credits = 0;
        Ok(produced)
    }

    fn next_event(&mut self, deadline: MonoTime) -> Result<Option<u32>, MediaError> {
        match &mut self.events {
            Some(events) => events.next(deadline),
            None => Ok(None),
        }
    }

    /// Takes output until the encoder needs more input (synchronous encoders).
    fn pull_all(&mut self, on_output: &mut OnOutput<'_>) -> Result<u32, MediaError> {
        let mut produced = 0;
        for _ in 0..PULLS_MAX {
            match self.pull(on_output)? {
                0 => break,
                n => produced += n,
            }
        }
        Ok(produced)
    }

    /// One `ProcessOutput`: 1 if an access unit came out, 0 if none was ready.
    fn pull(&mut self, on_output: &mut OnOutput<'_>) -> Result<u32, MediaError> {
        if let Some(sample) = &self.out_sample {
            // SAFETY: plain COM call; the sample has one buffer.
            let buffer = unsafe { sample.GetBufferByIndex(0) }.map_err(os("output buffer"))?;
            // SAFETY: plain COM call.
            unsafe { buffer.SetCurrentLength(0) }.map_err(os("output buffer"))?;
        }
        let mut out = [MFT_OUTPUT_DATA_BUFFER {
            dwStreamID: 0,
            pSample: ManuallyDrop::new(self.out_sample.clone()),
            dwStatus: 0,
            pEvents: ManuallyDrop::new(None),
        }];
        let mut status = 0u32;
        // SAFETY: `out` holds one valid MFT_OUTPUT_DATA_BUFFER and `status` a valid place for the status.
        let result = unsafe { self.mft.ProcessOutput(0, &mut out, &raw mut status) };
        let [out] = out;
        let sample = ManuallyDrop::into_inner(out.pSample);
        drop(ManuallyDrop::into_inner(out.pEvents));
        match result {
            Ok(()) => {
                let sample = sample.ok_or(MediaError::Unsupported("the encoder gave no sample"))?;
                // SAFETY: plain COM call.
                let time = unsafe { sample.GetSampleTime() }.map_err(os("output time"))?;
                // SAFETY: plain COM call.
                let buffer = unsafe { sample.ConvertToContiguousBuffer() }.map_err(os("output buffer"))?;
                with_locked(&buffer, |data| on_output(data, time))?;
                Ok(1)
            }
            Err(e) if e.code() == MF_E_TRANSFORM_NEED_MORE_INPUT => Ok(0),
            Err(e) if e.code() == MF_E_TRANSFORM_STREAM_CHANGE => {
                // SAFETY: plain COM call.
                let kind = unsafe { self.mft.GetOutputAvailableType(0, 0) }.map_err(os("encoder output type"))?;
                // SAFETY: plain COM call with a live media type.
                unsafe { self.mft.SetOutputType(0, &kind, 0) }.map_err(os("encoder output type"))?;
                Ok(0)
            }
            Err(e) => Err(os("encoder output")(e)),
        }
    }
}

impl Drop for H264Encoder {
    fn drop(&mut self) {
        if let Some(events) = &mut self.events {
            // An asynchronous encoder may still hold our event request. Shut
            // its queue down (which completes the request) and wait for that,
            // so no callback runs after the encoder, or Media Foundation, is gone.
            if let Ok(shutdown) = self.mft.cast::<IMFShutdown>() {
                // SAFETY: plain COM call; the transform is not used for encoding after this.
                let _ = unsafe { shutdown.Shutdown() };
            }
            events.finish(clock::now().add_ns(SHUTDOWN_WAIT_NS));
        }
        if let Some(activate) = &self.activate {
            // SAFETY: plain COM call; the transform is not used after this.
            let _ = unsafe { activate.ShutdownObject() };
        }
    }
}
