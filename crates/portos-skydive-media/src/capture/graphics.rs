//! Windows Graphics Capture of one display: the fallback capture method (`video_capture =
//! "graphics_capture"`), and the one the owner-only pixel probe reads. Windows draws the cursor in.

use windows::Foundation::{TimeSpan, TypedEventHandler};
use windows::Graphics::Capture::{Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::core::{IInspectable, Interface};

use super::{CAPTURE_MAX_RATE, Gpu, Latest, os, refresh_ns, to_i32};
use crate::clock::MonoTime;
use crate::{MediaError, Size};

/// Capture's shortest interval between pictures, in 100 ns ticks.
#[allow(clippy::cast_possible_wrap)] // 41,666: far below i64::MAX
const MIN_UPDATE_TICKS: i64 = (crate::clock::NS_PER_S / crate::clock::NS_PER_TICK / CAPTURE_MAX_RATE) as i64;
const POOL_BUFFERS: i32 = 3;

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
pub(crate) struct GraphicsCapture {
    pub(super) session: GraphicsCaptureSession,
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

impl GraphicsCapture {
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

    /// [`super::DisplayCapture::latest_each`] for Graphics Capture.
    pub fn latest_each(&mut self, each: &mut dyn FnMut(&ID3D11Texture2D, MonoTime, bool)) -> Result<Option<Latest<'_>>, MediaError> {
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
            each(&texture, time, false);
            self.current = Some(Held { _frame: frame, texture, time, arrived });
        }
        Ok(self.current.as_ref().map(|h| Latest { texture: &h.texture, time: h.time, arrived: h.arrived }))
    }
}

impl Drop for GraphicsCapture {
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
