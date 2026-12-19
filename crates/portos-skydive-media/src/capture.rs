//! W5 on Windows: the Direct3D 11 device, Windows Graphics Capture of one
//! display, and the GPU scaler (the D3D11 video processor) that scales
//! each picture into an NV12 surface for the encoder. Frames never leave
//! the GPU here.
//!
//! Every `unsafe` block makes one COM or Win32 call and says why it is sound.

pub(crate) mod change;
use std::mem::ManuallyDrop;

#[cfg(feature = "test-util")]
pub mod probe;

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, LPARAM, POINT, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0, D3D_FEATURE_LEVEL_11_1};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_FLAG, D3D11_BIND_RENDER_TARGET, D3D11_BIND_VIDEO_ENCODER, D3D11_CREATE_DEVICE_BGRA_SUPPORT,
    D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_SDK_VERSION, D3D11_TEX2D_VPIV, D3D11_TEX2D_VPOV, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT,
    D3D11_VIDEO_COLOR, D3D11_VIDEO_COLOR_0, D3D11_VIDEO_COLOR_RGBA, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
    D3D11_VIDEO_PROCESSOR_COLOR_SPACE, D3D11_VIDEO_PROCESSOR_CONTENT_DESC, D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC,
    D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC, D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0,
    D3D11_VIDEO_PROCESSOR_STREAM, D3D11_VIDEO_USAGE_OPTIMAL_SPEED, D3D11_VPIV_DIMENSION_TEXTURE2D, D3D11_VPOV_DIMENSION_TEXTURE2D,
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11Texture2D, ID3D11VideoContext, ID3D11VideoDevice,
    ID3D11VideoProcessor, ID3D11VideoProcessorEnumerator, ID3D11VideoProcessorInputView, ID3D11VideoProcessorOutputView,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_NV12, DXGI_RATIONAL, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIAdapter1, IDXGIDevice, IDXGIFactory1};
use windows::Win32::Graphics::Gdi::{
    DEVMODEW, ENUM_CURRENT_SETTINGS, EnumDisplayMonitors, EnumDisplaySettingsW, GetMonitorInfoW, HDC, HMONITOR, MONITOR_DEFAULTTOPRIMARY,
    MONITORINFO, MONITORINFOEXW, MonitorFromPoint,
};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::HiDpi::{GetDpiForMonitor, MDT_EFFECTIVE_DPI};
use windows::core::{BOOL, IInspectable, Interface};

use crate::clock::MonoTime;
use crate::geom::Rect;
use crate::setup::GpuPriority;
use crate::{BASE_DPI, CONTEXT_FPS, MediaError, MonitorChoice, MonitorInfo, MonitorRect, Size};

/// `sizeof(MONITORINFO)` (`WinUser.h`), should the conversion ever fail.
const MONITORINFO_SIZE: u32 = 40;
/// `MONITORINFOF_PRIMARY` (`WinUser.h`).
const MONITORINFOF_PRIMARY: u32 = 1;
/// Bytes of an adapter LUID, and of each of its two halves.
const LUID_BYTES: usize = 8;
const LUID_HALF: usize = LUID_BYTES / 2;
/// The most adapters, and outputs per adapter, looked at for the captured display.
const ADAPTERS_MAX: u32 = 16;
const OUTPUTS_MAX: u32 = 16;
/// The most pictures a second capture delivers: every composite of a display up to 240 Hz, so
/// each picture's composition time is the composite that first showed its change (the pacer and
/// change detection see every one).
const CAPTURE_MAX_RATE: u64 = 240;
/// Capture's shortest interval between pictures, in 100 ns ticks.
#[allow(clippy::cast_possible_wrap)] // 41,666: far below i64::MAX
const MIN_UPDATE_TICKS: i64 = (crate::clock::NS_PER_S / crate::clock::NS_PER_TICK / CAPTURE_MAX_RATE) as i64;
/// `D3D11_VIDEO_PROCESSOR_COLOR_SPACE`'s nominal-range bits (4–5) set to 1: 16–235.
const NOMINAL_RANGE: u32 = 1 << 4;

pub(crate) fn os(what: &'static str) -> impl FnOnce(windows::core::Error) -> MediaError {
    move |e| MediaError::Os { what, message: e.message() }
}

/// The primary display.
pub(crate) fn primary_monitor() -> HMONITOR {
    // SAFETY: plain call; with MONITOR_DEFAULTTOPRIMARY it always returns a monitor.
    unsafe { MonitorFromPoint(POINT { x: 0, y: 0 }, MONITOR_DEFAULTTOPRIMARY) }
}

/// The monitor `choice` names, with where it is; an error if a granted
/// handle is not a connected display (any more).
pub(crate) fn resolve(choice: MonitorChoice) -> Result<(HMONITOR, MonitorRect), MediaError> {
    let monitor = match choice {
        MonitorChoice::Primary => primary_monitor(),
        MonitorChoice::Handle(h) => HMONITOR(h as *mut core::ffi::c_void),
    };
    let (rect, _) = describe(monitor).ok_or(MediaError::Unsupported("the granted display is not connected"))?;
    Ok((monitor, rect))
}

/// Where `monitor` is on the virtual desktop, its DPI and whether it is the
/// primary display; `None` if the handle is not a connected display.
pub(crate) fn describe(monitor: HMONITOR) -> Option<(MonitorRect, bool)> {
    let mut info = MONITORINFO { cbSize: u32::try_from(size_of::<MONITORINFO>()).unwrap_or(MONITORINFO_SIZE), ..Default::default() };
    // SAFETY: `info` is a valid MONITORINFO with its size set; an unknown handle fails.
    if !unsafe { GetMonitorInfoW(monitor, &raw mut info) }.as_bool() {
        return None;
    }
    let (mut dpi_x, mut dpi_y) = (BASE_DPI, BASE_DPI);
    // SAFETY: both out pointers are valid; on failure they stay at the base DPI.
    if unsafe { GetDpiForMonitor(monitor, MDT_EFFECTIVE_DPI, &raw mut dpi_x, &raw mut dpi_y) }.is_err() {
        dpi_x = BASE_DPI;
    }
    let r = info.rcMonitor;
    let span = |a: i32, b: i32| u32::try_from(i64::from(b) - i64::from(a)).unwrap_or(0);
    let rect = MonitorRect { left: r.left, top: r.top, width: span(r.left, r.right), height: span(r.top, r.bottom), dpi: dpi_x };
    Some((rect, info.dwFlags & MONITORINFOF_PRIMARY != 0))
}

/// The refresh period of `monitor`'s current display mode; `None` if Windows does not say.
pub(crate) fn refresh_ns(monitor: HMONITOR) -> Option<u64> {
    let mut info = MONITORINFOEXW::default();
    info.monitorInfo.cbSize = u32::try_from(size_of::<MONITORINFOEXW>()).ok()?;
    // SAFETY: `info` is a live MONITORINFOEXW with its size set, which tells the call it may write
    // the device name after the MONITORINFO it starts with; an unknown handle fails.
    if !unsafe { GetMonitorInfoW(monitor, (&raw mut info).cast::<MONITORINFO>()) }.as_bool() {
        return None;
    }
    let mut mode = DEVMODEW { dmSize: u16::try_from(size_of::<DEVMODEW>()).ok()?, ..Default::default() };
    // SAFETY: the device name is the NUL-terminated array GetMonitorInfoW filled, and `mode` is a
    // live DEVMODEW with its size set.
    if !unsafe { EnumDisplaySettingsW(windows::core::PCWSTR(info.szDevice.as_ptr()), ENUM_CURRENT_SETTINGS, &raw mut mode) }.as_bool() {
        return None;
    }
    crate::clock::refresh_period_ns(mode.dmDisplayFrequency)
}

/// Every connected display (`MONITORINFOF_PRIMARY` marks the primary one).
/// Physical pixels in a per-monitor DPI-aware process.
#[must_use]
pub fn monitors() -> Vec<MonitorInfo> {
    unsafe extern "system" fn add(monitor: HMONITOR, _dc: HDC, _clip: *mut RECT, data: LPARAM) -> BOOL {
        // SAFETY: `data` is the address of the `Vec` below, alive and not
        // otherwise borrowed while EnumDisplayMonitors runs.
        let list = unsafe { &mut *(data.0 as *mut Vec<HMONITOR>) };
        list.push(monitor);
        BOOL(1)
    }
    let mut handles: Vec<HMONITOR> = Vec::new();
    // SAFETY: the callback only pushes into `handles`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(add), LPARAM(&raw mut handles as isize)) };
    handles.into_iter().filter_map(|m| describe(m).map(|(rect, primary)| MonitorInfo { handle: m.0 as isize, rect, primary })).collect()
}

/// One Direct3D 11 device on the adapter that drives the captured display,
/// shared by capture, scaling and the hardware encoder.
pub(crate) struct Gpu {
    pub device: ID3D11Device,
    pub context: ID3D11DeviceContext,
    pub video_device: ID3D11VideoDevice,
    pub video_context: ID3D11VideoContext,
    /// The adapter's LUID, as Media Foundation's adapter filter takes it.
    pub luid: [u8; LUID_BYTES],
    pub adapter: String,
    /// The device's GPU thread priority: asked and in effect.
    pub priority: GpuPriority,
}

/// Raises the GPU scheduling priority of `device`'s work (`IDXGIDevice::SetGPUThreadPriority`,
/// -7 to 7, 0 the default) to `asked`, and reads back what is in effect. A refusal (positive values
/// may need a privilege) leaves the default and is recorded, nothing more. 0 calls nothing.
fn raise_gpu_priority(device: &ID3D11Device, asked: u32) -> GpuPriority {
    let asked = i32::try_from(asked).unwrap_or(0);
    let Ok(dxgi) = device.cast::<IDXGIDevice>() else { return GpuPriority { asked, effective: None, refused: asked != 0 } };
    // SAFETY: plain COM call; an out-of-range value is refused with E_INVALIDARG.
    let refused = asked != 0 && unsafe { dxgi.SetGPUThreadPriority(asked) }.is_err();
    // SAFETY: plain COM call.
    let effective = unsafe { dxgi.GetGPUThreadPriority() }.ok();
    GpuPriority { asked, effective, refused }
}

impl Gpu {
    /// A device on the adapter that drives `monitor`, its GPU thread priority raised to
    /// `priority` (`video_gpu_priority`; 0 leaves it).
    pub fn for_monitor(monitor: HMONITOR, priority: u32) -> Result<Self, MediaError> {
        // SAFETY: plain call.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.map_err(os("DXGI factory"))?;
        let mut first: Option<IDXGIAdapter1> = None;
        let mut chosen: Option<IDXGIAdapter1> = None;
        'adapters: for i in 0..ADAPTERS_MAX {
            // SAFETY: plain COM call; past the last adapter it returns an error.
            let Ok(adapter) = (unsafe { factory.EnumAdapters1(i) }) else { break };
            if first.is_none() {
                first = Some(adapter.clone());
            }
            for j in 0..OUTPUTS_MAX {
                // SAFETY: plain COM call; past the last output it returns an error.
                let Ok(output) = (unsafe { adapter.EnumOutputs(j) }) else { break };
                // SAFETY: plain COM call.
                if unsafe { output.GetDesc() }.is_ok_and(|d| d.Monitor == monitor) {
                    chosen = Some(adapter);
                    break 'adapters;
                }
            }
        }
        let adapter = chosen.or(first).ok_or(MediaError::Unsupported("no graphics adapter"))?;
        // SAFETY: plain COM call.
        let desc = unsafe { adapter.GetDesc1() }.map_err(os("adapter"))?;
        let name_len = desc.Description.iter().position(|&c| c == 0).unwrap_or(desc.Description.len());
        let mut luid = [0u8; LUID_BYTES];
        luid[..LUID_HALF].copy_from_slice(&desc.AdapterLuid.LowPart.to_le_bytes());
        luid[LUID_HALF..].copy_from_slice(&desc.AdapterLuid.HighPart.to_le_bytes());

        let mut device = None;
        let mut context = None;
        // SAFETY: the out pointers are valid places for the device and context;
        // the feature-level slice outlives the call.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                Some(&[D3D_FEATURE_LEVEL_11_1, D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        }
        .map_err(os("Direct3D 11 device"))?;
        let device: ID3D11Device = device.ok_or(MediaError::Unsupported("no Direct3D 11 device"))?;
        let context: ID3D11DeviceContext = context.ok_or(MediaError::Unsupported("no Direct3D 11 context"))?;
        // The hardware encoder uses the device from its own threads.
        let multithread: ID3D11Multithread = context.cast().map_err(os("Direct3D 11 multithread"))?;
        // SAFETY: plain COM call.
        let _ = unsafe { multithread.SetMultithreadProtected(true) };
        let priority = raise_gpu_priority(&device, priority);
        Ok(Self {
            video_device: device.cast().map_err(os("Direct3D 11 video device"))?,
            video_context: context.cast().map_err(os("Direct3D 11 video context"))?,
            device,
            context,
            luid,
            adapter: String::from_utf16_lossy(&desc.Description[..name_len]),
            priority,
        })
    }

    /// An NV12 texture the video processor can write and the encoder read.
    pub fn nv12_texture(&self, size: Size) -> Result<ID3D11Texture2D, MediaError> {
        let mut desc = D3D11_TEXTURE2D_DESC {
            Width: size.width,
            Height: size.height,
            MipLevels: 1,
            ArraySize: 1,
            Format: DXGI_FORMAT_NV12,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            Usage: D3D11_USAGE_DEFAULT,
            BindFlags: bind(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_VIDEO_ENCODER.0),
            CPUAccessFlags: 0,
            MiscFlags: 0,
        };
        let mut texture = None;
        // SAFETY: `desc` is a valid description and `texture` a valid place for the result.
        let made = unsafe { self.device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture)) };
        if made.is_err() {
            // Some drivers do not take the encoder bind flag; render target is enough.
            desc.BindFlags = bind(D3D11_BIND_RENDER_TARGET.0);
            // SAFETY: as above.
            unsafe { self.device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture)) }.map_err(os("NV12 texture"))?;
        }
        texture.ok_or(MediaError::Unsupported("no NV12 texture"))
    }
}

#[allow(clippy::cast_sign_loss)] // flag bits
fn bind(bits: i32) -> u32 {
    D3D11_BIND_FLAG(bits).0 as u32
}

/// The newest picture of the display, held until a newer one arrives.
pub(crate) struct Latest<'a> {
    pub texture: &'a ID3D11Texture2D,
    /// When the picture was composed (QPC base).
    pub time: MonoTime,
    /// When this process took it from the capture pool (`TryGetNextFrame` returned it).
    pub arrived: MonoTime,
}

struct Held {
    _frame: Direct3D11CaptureFrame,
    texture: ID3D11Texture2D,
    /// The composition time ([`crate::clock::composition_time`]).
    time: MonoTime,
    arrived: MonoTime,
}

/// Windows Graphics Capture of one display into a free-threaded pool of
/// three BGRA textures. Capture only delivers a picture when the display
/// changes; the newest one is held so the scheduler can resend it.
pub(crate) struct DisplayCapture {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    device: IDirect3DDevice,
    _item: GraphicsCaptureItem,
    size: Size,
    current: Option<Held>,
    /// The registration of the frame-arrived handler, if one is set.
    arrival: Option<i64>,
    monitor: HMONITOR,
    /// The display mode's refresh period, read again when the display changes size.
    refresh_ns: Option<u64>,
}

const POOL_BUFFERS: i32 = 3;

impl DisplayCapture {
    pub fn new(gpu: &Gpu, monitor: HMONITOR) -> Result<Self, MediaError> {
        let dxgi: IDXGIDevice = gpu.device.cast().map_err(os("DXGI device"))?;
        // SAFETY: plain call with a live DXGI device.
        let inspectable = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }.map_err(os("WinRT Direct3D device"))?;
        let device: IDirect3DDevice = inspectable.cast().map_err(os("WinRT Direct3D device"))?;
        let interop = windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(os("capture item factory"))?;
        // SAFETY: `monitor` is a monitor handle from MonitorFromPoint.
        let item: GraphicsCaptureItem = unsafe { interop.CreateForMonitor(monitor) }.map_err(os("capture item for the display"))?;
        let size = item.Size().map_err(os("display size"))?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(&device, DirectXPixelFormat::B8G8R8A8UIntNormalized, POOL_BUFFERS, size)
            .map_err(os("capture frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(os("capture session"))?;
        let _ = session.SetIsCursorCaptureEnabled(true);
        // No yellow border (allowed for desktop apps on Windows 11).
        let _ = session.SetIsBorderRequired(false);
        // Windows 11 24H2+.
        let _ = session.SetMinUpdateInterval(TimeSpan { duration: MIN_UPDATE_TICKS });
        session.StartCapture().map_err(os("start capture"))?;
        let refresh_ns = refresh_ns(monitor);
        Ok(Self { session, pool, device, _item: item, size: to_size(size), current: None, arrival: None, monitor, refresh_ns })
    }

    /// The display's size as capture last saw it.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Calls `wake` from a system thread whenever a picture arrives, replacing an earlier one.
    pub fn on_arrival(&mut self, wake: std::sync::Arc<dyn Fn() + Send + Sync>) -> Result<(), MediaError> {
        if let Some(token) = self.arrival.take() {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let handler = TypedEventHandler::<Direct3D11CaptureFramePool, IInspectable>::new(move |_, _| {
            wake();
            Ok(())
        });
        self.arrival = Some(self.pool.FrameArrived(&handler).map_err(os("capture frame event"))?);
        Ok(())
    }

    /// The newest picture: one that arrived since the last call, or the one
    /// held before. `None` until the first picture arrives, and once after
    /// the display changed size (the pool is rebuilt at the new size).
    pub fn latest(&mut self) -> Result<Option<Latest<'_>>, MediaError> {
        self.latest_each(&mut |_, _| {})
    }

    /// [`Self::latest`], handing every picture that arrived since the last call to `each`, oldest
    /// first, with its composition time.
    pub fn latest_each(&mut self, each: &mut dyn FnMut(&ID3D11Texture2D, MonoTime)) -> Result<Option<Latest<'_>>, MediaError> {
        // Each picture goes back to the pool as the next one replaces it.
        while let Ok(frame) = self.pool.TryGetNextFrame() {
            let arrived = crate::clock::now();
            let content = to_size(frame.ContentSize().map_err(os("capture frame size"))?);
            if content != self.size && content.width > 0 && content.height > 0 {
                self.current = None;
                drop(frame);
                self.size = content;
                self.refresh_ns = refresh_ns(self.monitor);
                let size = SizeInt32 { Width: to_i32(content.width), Height: to_i32(content.height) };
                self.pool
                    .Recreate(&self.device, DirectXPixelFormat::B8G8R8A8UIntNormalized, POOL_BUFFERS, size)
                    .map_err(os("capture frame pool"))?;
                return Ok(None);
            }
            // The stamp is the compositor's present target, on the same QPC base as `now`.
            let target = MonoTime::from_100ns(frame.SystemRelativeTime().map_err(os("capture frame time"))?.duration);
            let time = crate::clock::composition_time(target, arrived, self.refresh_ns);
            let surface = frame.Surface().map_err(os("capture surface"))?;
            let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(os("capture surface"))?;
            // SAFETY: plain COM call; the surface is a Direct3D 11 texture.
            let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(os("capture texture"))?;
            each(&texture, time);
            self.current = Some(Held { _frame: frame, texture, time, arrived });
        }
        Ok(self.current.as_ref().map(|h| Latest { texture: &h.texture, time: h.time, arrived: h.arrived }))
    }
}

impl Drop for DisplayCapture {
    fn drop(&mut self) {
        self.current = None;
        if let Some(token) = self.arrival.take() {
            let _ = self.pool.RemoveFrameArrived(token);
        }
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

fn to_size(s: SizeInt32) -> Size {
    Size::new(u32::try_from(s.Width).unwrap_or(0), u32::try_from(s.Height).unwrap_or(0))
}

fn to_i32(v: u32) -> i32 {
    i32::try_from(v).unwrap_or(i32::MAX)
}

fn rect(r: Rect) -> RECT {
    RECT { left: to_i32(r.left), top: to_i32(r.top), right: to_i32(r.right), bottom: to_i32(r.bottom) }
}

/// An NV12 picture the scaler writes and the encoder reads.
pub(crate) struct Surface {
    pub texture: ID3D11Texture2D,
    view: ID3D11VideoProcessorOutputView,
}

const INPUT_VIEWS: usize = 4;

/// Scales a display picture into a fixed ring of NV12 surfaces with the
/// D3D11 video processor: the whole display onto the whole picture (the
/// picture is fitted to the display's shape), BT.601 limited range.
pub struct Scaler {
    enumerator: ID3D11VideoProcessorEnumerator,
    processor: ID3D11VideoProcessor,
    /// Input views of the capture pool's textures, made once per texture.
    inputs: [Option<(ID3D11Texture2D, ID3D11VideoProcessorInputView)>; INPUT_VIEWS],
    next_input: usize,
    surfaces: Vec<Surface>,
}

impl Scaler {
    pub(crate) fn new(gpu: &Gpu, source: Size, out: Size, count: usize) -> Result<Self, MediaError> {
        let rate = DXGI_RATIONAL { Numerator: CONTEXT_FPS, Denominator: 1 };
        let desc = D3D11_VIDEO_PROCESSOR_CONTENT_DESC {
            InputFrameFormat: D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE,
            InputFrameRate: rate,
            InputWidth: source.width,
            InputHeight: source.height,
            OutputFrameRate: rate,
            OutputWidth: out.width,
            OutputHeight: out.height,
            Usage: D3D11_VIDEO_USAGE_OPTIMAL_SPEED,
        };
        // SAFETY: `desc` is a valid content description.
        let enumerator =
            unsafe { gpu.video_device.CreateVideoProcessorEnumerator(&raw const desc) }.map_err(os("video processor enumerator"))?;
        // SAFETY: plain COM call with a live enumerator.
        let processor = unsafe { gpu.video_device.CreateVideoProcessor(&enumerator, 0) }.map_err(os("video processor"))?;
        let vc = &gpu.video_context;
        let src = rect(Rect { left: 0, top: 0, right: source.width, bottom: source.height });
        let full = rect(Rect { left: 0, top: 0, right: out.width, bottom: out.height });
        let dst = full;
        // The picture's state is set once; every blit reuses it.
        // SAFETY: plain call with a live processor.
        unsafe { vc.VideoProcessorSetStreamFrameFormat(&processor, 0, D3D11_VIDEO_FRAME_FORMAT_PROGRESSIVE) };
        // SAFETY: `src` outlives the call.
        unsafe { vc.VideoProcessorSetStreamSourceRect(&processor, 0, true, Some(&raw const src)) };
        // SAFETY: `dst` outlives the call.
        unsafe { vc.VideoProcessorSetStreamDestRect(&processor, 0, true, Some(&raw const dst)) };
        // SAFETY: `full` outlives the call.
        unsafe { vc.VideoProcessorSetOutputTargetRect(&processor, true, Some(&raw const full)) };
        // Input: full-range RGB (bits all zero). Output: BT.601 (YCbCr_Matrix 0),
        // nominal range 16–235 (bits 4–5 = 1), what decoders assume without VUI.
        let input_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: 0 };
        let output_space = D3D11_VIDEO_PROCESSOR_COLOR_SPACE { _bitfield: NOMINAL_RANGE };
        // SAFETY: the colour space outlives the call.
        unsafe { vc.VideoProcessorSetStreamColorSpace(&processor, 0, &raw const input_space) };
        // SAFETY: the colour space outlives the call.
        unsafe { vc.VideoProcessorSetOutputColorSpace(&processor, &raw const output_space) };
        let black =
            D3D11_VIDEO_COLOR { Anonymous: D3D11_VIDEO_COLOR_0 { RGBA: D3D11_VIDEO_COLOR_RGBA { R: 0.0, G: 0.0, B: 0.0, A: 1.0 } } };
        // SAFETY: the colour outlives the call.
        unsafe { vc.VideoProcessorSetOutputBackgroundColor(&processor, false, &raw const black) };
        // No driver "enhancements" on screen content.
        // SAFETY: plain call with a live processor.
        unsafe { vc.VideoProcessorSetStreamAutoProcessingMode(&processor, 0, false) };

        let mut surfaces = Vec::with_capacity(count);
        for _ in 0..count.max(1) {
            let texture = gpu.nv12_texture(out)?;
            let view_desc = D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC {
                ViewDimension: D3D11_VPOV_DIMENSION_TEXTURE2D,
                Anonymous: D3D11_VIDEO_PROCESSOR_OUTPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPOV { MipSlice: 0 } },
            };
            let mut view = None;
            // SAFETY: live texture and enumerator; `view_desc` and `view` are valid for the call.
            unsafe { gpu.video_device.CreateVideoProcessorOutputView(&texture, &enumerator, &raw const view_desc, Some(&raw mut view)) }
                .map_err(os("video processor output view"))?;
            let view = view.ok_or(MediaError::Unsupported("no video processor output view"))?;
            surfaces.push(Surface { texture, view });
        }
        Ok(Self { enumerator, processor, inputs: Default::default(), next_input: 0, surfaces })
    }

    pub fn surfaces(&self) -> impl Iterator<Item = &ID3D11Texture2D> {
        self.surfaces.iter().map(|s| &s.texture)
    }

    /// Scales `source` into surface `index` (one the encoder does not hold).
    pub(crate) fn scale(&mut self, gpu: &Gpu, source: &ID3D11Texture2D, index: usize) -> Result<(), MediaError> {
        let input = self.input_view(gpu, source)?;
        let view = &self.surfaces.get(index).ok_or(MediaError::Unsupported("no such NV12 surface"))?.view;
        let stream =
            D3D11_VIDEO_PROCESSOR_STREAM { Enable: true.into(), pInputSurface: ManuallyDrop::new(Some(input)), ..Default::default() };
        let streams = [stream];
        // SAFETY: live processor and output view; `streams` holds one enabled
        // stream with a live input view and outlives the call.
        let result = unsafe { gpu.video_context.VideoProcessorBlt(&self.processor, view, 0, &streams) };
        let [stream] = streams;
        // Release the reference the stream held.
        drop(ManuallyDrop::into_inner(stream.pInputSurface));
        result.map_err(os("video processor blit"))
    }

    /// The input view of a capture texture: made on first sight, then reused
    /// (the capture pool cycles through the same few textures).
    fn input_view(&mut self, gpu: &Gpu, texture: &ID3D11Texture2D) -> Result<ID3D11VideoProcessorInputView, MediaError> {
        if let Some((_, view)) = self.inputs.iter().flatten().find(|(t, _)| t.as_raw() == texture.as_raw()) {
            return Ok(view.clone());
        }
        let desc = D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC {
            FourCC: 0,
            ViewDimension: D3D11_VPIV_DIMENSION_TEXTURE2D,
            Anonymous: D3D11_VIDEO_PROCESSOR_INPUT_VIEW_DESC_0 { Texture2D: D3D11_TEX2D_VPIV { MipSlice: 0, ArraySlice: 0 } },
        };
        let mut view = None;
        // SAFETY: live texture and enumerator; `desc` and `view` are valid for the call.
        unsafe { gpu.video_device.CreateVideoProcessorInputView(texture, &self.enumerator, &raw const desc, Some(&raw mut view)) }
            .map_err(os("video processor input view"))?;
        let view = view.ok_or(MediaError::Unsupported("no video processor input view"))?;
        self.inputs[self.next_input] = Some((texture.clone(), view.clone()));
        self.next_input = (self.next_input + 1) % INPUT_VIEWS;
        Ok(view)
    }
}
