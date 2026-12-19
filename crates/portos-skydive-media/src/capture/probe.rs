//! Owner-only readback of a single pixel from the same WGC stream the encoder reads.

use windows::Win32::Graphics::Direct3D11::{
    D3D11_BOX, D3D11_CPU_ACCESS_READ, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};

use super::graphics::GraphicsCapture;
use super::{Gpu, os, primary_monitor};
use crate::MediaError;

const BGRA_BYTES: usize = 4;

pub struct DesktopPixelProbe {
    capture: GraphicsCapture,
    staging: ID3D11Texture2D,
    gpu: Gpu,
    _com: Com,
}

impl DesktopPixelProbe {
    pub fn primary() -> Result<Self, MediaError> {
        if std::env::var("PORTOS_SKYDIVE_DESKTOP").as_deref() != Ok("1") {
            return Err(MediaError::Unsupported("the owner must enable the live desktop test"));
        }
        let com = Com::new()?;
        let monitor = primary_monitor();
        // A probe keeps no deadline: Windows's default GPU priority (0).
        let gpu = Gpu::for_monitor(monitor, 0)?;
        let staging = staging_pixel(&gpu)?;
        let capture = GraphicsCapture::new(&gpu, monitor)?;
        let _ = capture.session.SetIsCursorCaptureEnabled(false);
        Ok(Self { capture, staging, gpu, _com: com })
    }

    /// Read one monitor-local pixel from a newly composed frame, in BGRA order.
    pub fn fresh_pixel(&mut self, x: u32, y: u32) -> Result<Option<[u8; BGRA_BYTES]>, MediaError> {
        let size = self.capture.size();
        let mut fresh = false;
        let Some(frame) = self.capture.latest_each(&mut |_, _, _| fresh = true)? else { return Ok(None) };
        if !fresh || x >= size.width || y >= size.height {
            return Ok(None);
        }
        let region = D3D11_BOX { left: x, top: y, front: 0, right: x + 1, bottom: y + 1, back: 1 };
        // SAFETY: both textures are live and of the same format. The region is a single in-bounds pixel.
        unsafe { self.gpu.context.CopySubresourceRegion(&self.staging, 0, 0, 0, 0, frame.texture, 0, Some(&raw const region)) };
        let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
        // SAFETY: the staging texture has CPU read access and mapped is writable.
        unsafe { self.gpu.context.Map(&self.staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }
            .map_err(os("map capture probe pixel"))?;
        // SAFETY: a successfully mapped 1x1 BGRA texture has at least four readable bytes.
        let pixel = unsafe { mapped.pData.cast::<[u8; BGRA_BYTES]>().read() };
        // SAFETY: balances the map of staging subresource 0 immediately above.
        unsafe { self.gpu.context.Unmap(&self.staging, 0) };
        Ok(Some(pixel))
    }
}

fn staging_pixel(gpu: &Gpu) -> Result<ID3D11Texture2D, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: 1,
        Height: 1,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: u32::try_from(D3D11_CPU_ACCESS_READ.0).unwrap_or_default(),
        ..D3D11_TEXTURE2D_DESC::default()
    };
    let mut staging = None;
    // SAFETY: descriptor and output storage are live; no initial data for the staging texture.
    unsafe { gpu.device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging)) }.map_err(os("allocate capture probe pixel"))?;
    staging.ok_or(MediaError::Unsupported("the capture probe has no staging texture"))
}

struct Com;

impl Com {
    fn new() -> Result<Self, MediaError> {
        // SAFETY: initialize COM on this test thread before creating the capture session.
        unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok().map_err(os("initialize the capture probe thread"))?;
        Ok(Self)
    }
}

impl Drop for Com {
    fn drop(&mut self) {
        // SAFETY: balances the successful CoInitializeEx on this thread.
        unsafe { CoUninitialize() };
    }
}
