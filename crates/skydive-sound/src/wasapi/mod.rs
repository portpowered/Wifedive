//! WASAPI devices (Windows): the microphone and the speaker, each a
//! shared-mode, event-driven stream on a device thread of its own (COM
//! objects belong to the thread that made them), kept open by the lane's
//! supervisor (`lane`): every attempt opens the default communications
//! endpoint as it is then. Device changes come from an
//! `IMMNotificationClient` (`watch`) whose callbacks only bump counters.
//!
//! **Echo cancellation.** Both streams are opened in
//! `AudioCategory_Communications` (`IAudioClient2::SetClientProperties`).
//! That puts the capture stream in the communications signal-processing
//! mode, where Windows runs the endpoint's echo canceller: the driver's
//! own, or on Windows 11 24H2 and later the OS "Voice Clarity" one when the
//! driver has none. On Windows 11 22H2 and later the capture client then
//! answers `IAudioEffectsManager` (is the AEC effect present, is it on; on
//! if it can be switched) and `IAcousticEchoCancellationControl`, which
//! points the canceller's reference at the speaker's render endpoint, so the
//! down lane's stream is the echo reference. [`portos_skydive_audio::EchoCancellation`] reports
//! what was found; older systems report [`portos_skydive_audio::AecEffect::Unknown`] and use the
//! default communications render endpoint as the reference. A microphone
//! that follows the default speaker points its reference again whenever
//! Windows switches that speaker, and every reopen sets it all up again.
//!
//! Every stream is 32-bit float at the device's own rate and channel count
//! (`AUTOCONVERTPCM` converts if the engine mixes in another sample type);
//! the lanes resample to and from 48 kHz mono themselves.

mod aec;
mod capture;
mod render;
mod watch;

use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::{CloseHandle, ERROR_NOT_FOUND, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::Audio::{
    AUDCLNT_SHAREMODE_SHARED, AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM, AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
    AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY, AUDCLNT_STREAMOPTIONS_NONE, AudioCategory_Communications, AudioCategory_Other,
    AudioClientProperties, DEVICE_STATE_ACTIVE, EDataFlow, IAudioClient2, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator, WAVEFORMATEX,
    WAVEFORMATEXTENSIBLE, WAVEFORMATEXTENSIBLE_0, eCapture, eCommunications,
};
use windows::Win32::Media::KernelStreaming::WAVE_FORMAT_EXTENSIBLE;
use windows::Win32::Media::Multimedia::KSDATAFORMAT_SUBTYPE_IEEE_FLOAT;
use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToBSTR};
use windows::Win32::System::Com::{
    CLSCTX_ALL, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, STGM_READ,
};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{HRESULT, HSTRING, PCWSTR};

pub use capture::MicConfig;
pub(crate) use capture::microphone;
pub use render::SpeakerConfig;
pub(crate) use render::speaker;

use portos_skydive_audio::AudioError;

/// The facility of an HRESULT made from a Win32 error code.
const FACILITY_WIN32: u32 = 7;
/// A device thread checks for stop at least this often (milliseconds).
const WAIT_MS: u32 = 20;
/// The shared-mode buffer asked for: 40 ms, in 100 ns units.
const BUFFER_HNS: i64 = 400_000;

fn os(what: &'static str) -> impl Fn(windows::core::Error) -> AudioError {
    move |e| AudioError::Os { what, message: e.message() }
}

/// COM on this thread, multithreaded, until dropped. Made first on a device
/// thread so it is dropped after every COM object.
struct Com;

impl Com {
    fn init() -> Result<Self, AudioError> {
        // SAFETY: plain call on a thread this crate owns; balanced by `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        hr.ok().map_err(os("CoInitializeEx"))?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: balances the successful `CoInitializeEx` in `init`.
        unsafe { CoUninitialize() };
    }
}

/// An auto-reset event WASAPI signals when the buffer is ready.
struct Event(HANDLE);

impl Event {
    fn new() -> Result<Self, AudioError> {
        // SAFETY: plain call; no name, default security, the handle is owned by `Self`.
        let handle = unsafe { CreateEventW(None, false, false, PCWSTR::null()) }.map_err(os("CreateEventW"))?;
        Ok(Self(handle))
    }

    /// Waits up to `ms`; whether the event was signalled.
    fn wait(&self, ms: u32) -> bool {
        // SAFETY: the handle is valid until `drop`.
        let woke = unsafe { WaitForSingleObject(self.0, ms) };
        woke == WAIT_OBJECT_0
    }
}

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the handle was made by `CreateEventW` and is closed once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

/// An audio endpoint, its id and friendly name.
struct Endpoint {
    device: IMMDevice,
    id: String,
    name: Option<String>,
}

fn enumerator() -> Result<IMMDeviceEnumerator, AudioError> {
    // SAFETY: plain COM activation on an initialised thread.
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }.map_err(os("MMDeviceEnumerator"))
}

/// The endpoint with `id`, or the default communications endpoint of
/// `flow`; [`AudioError::NoDevice`] if there is none or it is not plugged in.
fn endpoint(flow: EDataFlow, id: Option<&str>) -> Result<Endpoint, AudioError> {
    let enumerator = enumerator()?;
    let device = match id {
        Some(id) => {
            let id = HSTRING::from(id);
            // SAFETY: `id` is a valid string for the call.
            unsafe { enumerator.GetDevice(&id) }.map_err(|_| AudioError::NoDevice)?
        }
        // SAFETY: plain call.
        None => unsafe { enumerator.GetDefaultAudioEndpoint(flow, eCommunications) }.map_err(|e| {
            // E_NOTFOUND: no such endpoint at all.
            if e.code() == HRESULT::from_components(1, FACILITY_WIN32, ERROR_NOT_FOUND.0) {
                AudioError::NoDevice
            } else {
                os("GetDefaultAudioEndpoint")(e)
            }
        })?,
    };
    // SAFETY: plain call.
    if unsafe { device.GetState() }.map_err(os("IMMDevice::GetState"))? != DEVICE_STATE_ACTIVE {
        return Err(AudioError::NoDevice);
    }
    // SAFETY: plain call; the string is freed below.
    let raw = unsafe { device.GetId() }.map_err(os("IMMDevice::GetId"))?;
    // SAFETY: `GetId` returned a valid, NUL-terminated string.
    let id = unsafe { raw.to_string() };
    // SAFETY: `GetId` allocated the string with the COM allocator; freed once.
    unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
    let id = id.map_err(|_| AudioError::Unsupported("an endpoint id that is not UTF-16"))?;
    let name = friendly_name(&device);
    Ok(Endpoint { device, id, name })
}

/// The id of the active microphone whose friendly name is `name` (the name Windows shows, which a
/// person picked in setup or Settings), or `None` when no active one has it: the caller then uses
/// the default communications microphone.
#[must_use]
pub fn microphone_named(name: &str) -> Option<String> {
    let _com = Com::init().ok()?;
    let enumerator = enumerator().ok()?;
    // SAFETY: plain call; the collection is released when dropped.
    let all = unsafe { enumerator.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) }.ok()?;
    // SAFETY: plain call.
    let count = unsafe { all.GetCount() }.ok()?;
    (0..count).find_map(|i| {
        // SAFETY: `i` is below the collection's count.
        let device = unsafe { all.Item(i) }.ok()?;
        if friendly_name(&device).as_deref() != Some(name) {
            return None;
        }
        // SAFETY: plain call; the string is freed below.
        let raw = unsafe { device.GetId() }.ok()?;
        // SAFETY: `GetId` returned a valid, NUL-terminated string.
        let id = unsafe { raw.to_string() }.ok();
        // SAFETY: `GetId` allocated the string with the COM allocator; freed once.
        unsafe { CoTaskMemFree(Some(raw.0.cast_const().cast())) };
        id
    })
}

/// The endpoint's friendly name ("Headset Microphone (Astro A50 Voice)").
fn friendly_name(device: &IMMDevice) -> Option<String> {
    // SAFETY: plain call.
    let store = unsafe { device.OpenPropertyStore(STGM_READ) }.ok()?;
    let key = PKEY_Device_FriendlyName;
    // SAFETY: `key` is a valid key that outlives the call.
    let mut value = unsafe { store.GetValue(&raw const key) }.ok()?;
    // SAFETY: `value` is a valid PROPVARIANT from `GetValue`.
    let name = unsafe { PropVariantToBSTR(&raw const value) }.ok().map(|b| b.display().to_string());
    // SAFETY: frees what `GetValue` allocated, once.
    let _ = unsafe { PropVariantClear(&raw mut value) };
    name
}

/// An initialised (not started) shared-mode, event-driven stream.
struct Stream {
    client: IAudioClient2,
    event: Event,
    rate: u32,
    channels: u16,
    buffer_frames: u32,
}

/// The device's mix rate, channel count and channel mask.
fn mix_format(client: &IAudioClient2) -> Result<(u32, u16, u32), AudioError> {
    // SAFETY: plain call; the format is freed below.
    let mix = unsafe { client.GetMixFormat() }.map_err(os("IAudioClient::GetMixFormat"))?;
    // SAFETY: `GetMixFormat` returned a valid format; packed, so read unaligned.
    let head: WAVEFORMATEX = unsafe { mix.read_unaligned() };
    let mask = if u32::from(head.wFormatTag) == WAVE_FORMAT_EXTENSIBLE && head.cbSize >= 22 {
        // SAFETY: an extensible format with `cbSize >= 22` is a whole WAVEFORMATEXTENSIBLE.
        unsafe { mix.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() }.dwChannelMask
    } else {
        0
    };
    // SAFETY: allocated by `GetMixFormat` with the COM allocator; freed once.
    unsafe { CoTaskMemFree(Some(mix.cast_const().cast())) };
    if head.nSamplesPerSec == 0 || head.nChannels == 0 {
        return Err(AudioError::Unsupported("the device reports no rate or no channels"));
    }
    Ok((head.nSamplesPerSec, head.nChannels, mask))
}

/// 32-bit float at `rate` with `channels` (and the device's `mask`).
fn float_format(rate: u32, channels: u16, mask: u32) -> WAVEFORMATEXTENSIBLE {
    let block = channels * 4;
    WAVEFORMATEXTENSIBLE {
        Format: WAVEFORMATEX {
            wFormatTag: u16::try_from(WAVE_FORMAT_EXTENSIBLE).unwrap_or(u16::MAX),
            nChannels: channels,
            nSamplesPerSec: rate,
            nAvgBytesPerSec: rate * u32::from(block),
            nBlockAlign: block,
            wBitsPerSample: 32,
            cbSize: 22,
        },
        Samples: WAVEFORMATEXTENSIBLE_0 { wValidBitsPerSample: 32 },
        dwChannelMask: mask,
        SubFormat: KSDATAFORMAT_SUBTYPE_IEEE_FLOAT,
    }
}

impl Stream {
    /// Opens `device` in shared mode, in the communications category if
    /// `communications`, as 32-bit float at the device's rate.
    fn open(device: &IMMDevice, communications: bool) -> Result<Self, AudioError> {
        // SAFETY: plain COM activation on an initialised thread.
        let client: IAudioClient2 = unsafe { device.Activate(CLSCTX_ALL, None) }.map_err(os("IMMDevice::Activate"))?;
        let properties = AudioClientProperties {
            cbSize: u32::try_from(size_of::<AudioClientProperties>()).unwrap_or(u32::MAX),
            bIsOffload: false.into(),
            eCategory: if communications { AudioCategory_Communications } else { AudioCategory_Other },
            Options: AUDCLNT_STREAMOPTIONS_NONE,
        };
        // SAFETY: `properties` is a valid struct that outlives the call.
        unsafe { client.SetClientProperties(&raw const properties) }.map_err(os("IAudioClient2::SetClientProperties"))?;
        let (rate, channels, mask) = mix_format(&client)?;
        let format = float_format(rate, channels, mask);
        let flags = AUDCLNT_STREAMFLAGS_EVENTCALLBACK | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;
        let pformat = (&raw const format).cast::<WAVEFORMATEX>();
        // SAFETY: `format` is a valid WAVEFORMATEXTENSIBLE (its head is a WAVEFORMATEX) that outlives the call.
        unsafe { client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_HNS, 0, pformat, None) }
            .map_err(os("IAudioClient::Initialize"))?;
        let event = Event::new()?;
        // SAFETY: the event outlives the stream (both are fields of `Self`, the client dropped first).
        unsafe { client.SetEventHandle(event.0) }.map_err(os("IAudioClient::SetEventHandle"))?;
        // SAFETY: plain call on an initialised client.
        let buffer_frames = unsafe { client.GetBufferSize() }.map_err(os("IAudioClient::GetBufferSize"))?;
        Ok(Self { client, event, rate, channels, buffer_frames })
    }

    fn start(&self) -> Result<(), AudioError> {
        // SAFETY: plain call on an initialised client.
        unsafe { self.client.Start() }.map_err(os("IAudioClient::Start"))
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: plain call; stopping a stream that is not running is harmless.
        let _ = unsafe { self.client.Stop() };
    }
}
