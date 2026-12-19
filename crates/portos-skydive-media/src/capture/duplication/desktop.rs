//! The last good desktop picture, which every picture the thread queues is built from.
//!
//! Windows may compose the desktop in 16-bit float (advanced colour) even on an SDR display. A
//! duplication asked for 8-bit BGRA then converts each picture that carries a present, but hands the
//! first picture after it is made, and every pointer-only picture, in the composition's own format,
//! unconverted (seen on Windows 11, an RTX 4090 at 1080p, SDR colour space 12, with `DuplicateOutput1`
//! and plain `DuplicateOutput` alike). A copy of such a picture into a BGRA texture silently does
//! nothing.
//!
//! So [`Desktop`] keeps an 8-bit BGRA texture the display's size. A picture that carries a present,
//! and on an SDR display the first picture of a duplication, becomes the new desktop: copied in when
//! its format is in BGRA's copy group, converted when it is 16-bit float (scRGB, linear, encoded to
//! sRGB clamped to 0..1 by a pixel shader, after a copy into a float texture the shader may read).
//! On SDR only the first picture needs that, so its cost does not matter. A pointer-only picture
//! leaves the desktop as it is; its own texture is never read. Each queued picture is a copy of the
//! desktop with the pointer drawn in: one more full-picture copy per present than copying straight
//! into the ring.
//!
//! On an HDR display (colour space G2084) SDR white is 2.5 to 6 in scRGB, not 1, so the clamp would
//! turn most of the screen white: the conversion is never used there. Only `DuplicateOutput1`'s
//! pictures with a present, converted by Windows, become the desktop; the thread waits a bounded time
//! for the first one (`acquire.rs`), and plain `DuplicateOutput` is refused at open.
//!
//! A new desktop in any other format ends the duplication; the reason names the format ([`refusal`]).

use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11BlendState,
    ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_TYPELESS, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_R8G8B8A8_TYPELESS,
    DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R10G10B10_XR_BIAS_A2_UNORM, DXGI_FORMAT_R10G10B10A2_TYPELESS,
    DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R16G16B16A16_FLOAT, DXGI_FORMAT_R16G16B16A16_TYPELESS, DXGI_SAMPLE_DESC,
};
use windows::core::{Interface, s};

use std::sync::OnceLock;

use super::super::cursor::{Locked, blob, compile, target};
use super::super::{bind, os};
use crate::clock::MonoTime;
use crate::{MediaError, Size};

/// What becomes of a new desktop picture in a given format.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Format {
    /// In 8-bit BGRA's copy group: copied bit for bit.
    Copy,
    /// 16-bit float (scRGB): converted to 8-bit sRGB.
    Convert,
    /// Neither: the duplication ends, for this reason.
    Refused(&'static str),
}

pub(super) fn format(format: DXGI_FORMAT) -> Format {
    match format {
        DXGI_FORMAT_B8G8R8A8_UNORM | DXGI_FORMAT_B8G8R8A8_UNORM_SRGB | DXGI_FORMAT_B8G8R8A8_TYPELESS => Format::Copy,
        DXGI_FORMAT_R16G16B16A16_FLOAT => Format::Convert,
        other => Format::Refused(refusal(other)),
    }
}

/// Why a picture in `format` cannot be the desktop: a short name for the common formats, else the
/// format's number.
pub(super) fn refusal(format: DXGI_FORMAT) -> &'static str {
    match format {
        DXGI_FORMAT_R16G16B16A16_FLOAT | DXGI_FORMAT_R16G16B16A16_TYPELESS => {
            "the duplicated picture is 16-bit float (FP16 / HDR), not 8-bit BGRA"
        }
        DXGI_FORMAT_R10G10B10A2_UNORM | DXGI_FORMAT_R10G10B10A2_TYPELESS | DXGI_FORMAT_R10G10B10_XR_BIAS_A2_UNORM => {
            "the duplicated picture is 10-bit, not 8-bit BGRA"
        }
        DXGI_FORMAT_R8G8B8A8_UNORM | DXGI_FORMAT_R8G8B8A8_UNORM_SRGB | DXGI_FORMAT_R8G8B8A8_TYPELESS => {
            "the duplicated picture is 8-bit RGBA, not BGRA"
        }
        other => usize::try_from(other.0).ok().and_then(|i| NUMBERED.get(i)).copied().unwrap_or(UNKNOWN),
    }
}

macro_rules! numbered {
    ($($n:literal)*) => { [$(concat!("the duplicated picture is in DXGI format ", $n, ", not 8-bit BGRA")),*] };
}

/// The refusal of each DXGI format by number, up to the last texture format Windows defines (132).
const NUMBERED: [&str; 133] = numbered![
    0 1 2 3 4 5 6 7 8 9 10 11 12 13 14 15 16 17 18 19 20 21 22 23 24 25 26 27 28 29 30 31 32 33 34 35 36 37 38 39 40 41 42 43 44 45 46
    47 48 49 50 51 52 53 54 55 56 57 58 59 60 61 62 63 64 65 66 67 68 69 70 71 72 73 74 75 76 77 78 79 80 81 82 83 84 85 86 87 88 89 90
    91 92 93 94 95 96 97 98 99 100 101 102 103 104 105 106 107 108 109 110 111 112 113 114 115 116 117 118 119 120 121 122 123 124 125
    126 127 128 129 130 131 132
];
const UNKNOWN: &str = "the duplicated picture is in an unknown DXGI format, not 8-bit BGRA";
/// The longest an HDR display's duplication waits for its first picture with a present (converted by
/// Windows) before it ends, so the lane falls back to Graphics Capture (which waits 3 s for a first
/// picture of its own).
pub(super) const FIRST_PRESENT_MAX_NS: u64 = crate::clock::NS_PER_S;
pub(super) const NO_HDR_PRESENT: &str = "the HDR display presented nothing within 1 s, and its first duplicated picture is not converted";

/// Whether a picture in `format` becomes the desktop: one that carries a present, or a duplication's
/// first: on an SDR display whatever its format (converted if need be), on HDR only if Windows
/// already converted it to BGRA; else HDR waits for a present.
pub(super) fn takes_desktop(present: bool, fresh: bool, hdr: bool, picture: DXGI_FORMAT) -> bool {
    present || (fresh && (!hdr || format(picture) == Format::Copy))
}

/// Whether a duplication of an HDR display, made at `opened`, has waited too long for its first
/// desktop picture.
pub(super) fn first_present_overdue(hdr: bool, ready: bool, opened: MonoTime, now: MonoTime) -> bool {
    hdr && !ready && now.since(opened) >= FIRST_PRESENT_MAX_NS
}

/// A 16-bit float picture on an HDR display: Windows did not convert it, and the clamp would not do.
pub(super) const HDR_FLOAT: &str = "the duplicated picture is 16-bit float on an HDR display, which Windows did not convert";

/// A triangle over the whole target; each pixel the float picture's, clamped to 0..1 and encoded to
/// sRGB (the target is 8-bit UNORM, which rounds).
const SHADER: &str = "
float4 vs(uint id : SV_VertexID) : SV_Position {
    float2 uv = float2((id << 1) & 2, id & 2);
    return float4(uv.x * 2 - 1, 1 - uv.y * 2, 0, 1);
}
Texture2D<float4> picture : register(t0);
float4 ps(float4 pos : SV_Position) : SV_Target {
    float3 c = saturate(picture.Load(int3(pos.xy, 0)).rgb);
    float3 s = c <= 0.0031308 ? c * 12.92 : 1.055 * pow(c, 1.0 / 2.4) - 0.055;
    return float4(s, 1);
}
";
/// The triangle's vertices, made by the vertex shader from their index.
const TRIANGLE: u32 = 3;
/// Every sample counts (`OMSetBlendState`'s mask).
const ALL_SAMPLES: u32 = u32::MAX;

/// The last good desktop picture, and what converts a 16-bit float one.
pub(super) struct Desktop {
    texture: ID3D11Texture2D,
    target: ID3D11RenderTargetView,
    size: Size,
    /// It holds a picture (false until the first is taken, and after a resize).
    ready: bool,
    /// The display is HDR: a 16-bit float picture is refused, not converted.
    hdr: bool,
    convert: Convert,
}

impl Desktop {
    /// Makes the desktop texture and everything the conversion needs, so a failure shows at open.
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, size: Size, hdr: bool) -> Result<Self, MediaError> {
        let (texture, target) = bgra(device, size)?;
        Ok(Self { texture, target, size, ready: false, hdr, convert: Convert::new(device, context, size)? })
    }

    /// Starts again at a new display size, with no picture until the next is taken.
    pub fn resize(&mut self, device: &ID3D11Device, size: Size) -> Result<(), MediaError> {
        (self.texture, self.target) = bgra(device, size)?;
        self.convert.scratch = float(device, size)?;
        (self.size, self.ready) = (size, false);
        Ok(())
    }

    /// Whether the display is HDR, as a new duplication found it.
    pub fn set_hdr(&mut self, hdr: bool) {
        self.hdr = hdr;
    }

    pub fn hdr(&self) -> bool {
        self.hdr
    }

    /// It holds a picture.
    pub fn ready(&self) -> bool {
        self.ready
    }

    /// Takes `picture` (the display's size, in `format`) as the new desktop when `new` ([`takes_desktop`]);
    /// else leaves the last one, and `picture` is not read.
    pub fn update(
        &mut self,
        context: &ID3D11DeviceContext,
        picture: &ID3D11Texture2D,
        format: DXGI_FORMAT,
        new: bool,
    ) -> Result<(), MediaError> {
        if !new {
            return Ok(());
        }
        match self::format(format) {
            // SAFETY: two live textures of the same size, their formats in one copy group, on one device.
            Format::Copy => unsafe { context.CopyResource(&self.texture, picture) },
            Format::Convert if self.hdr => return Err(MediaError::Unsupported(HDR_FLOAT)),
            Format::Convert => self.convert.run(context, picture, &self.target, self.size),
            Format::Refused(why) => return Err(MediaError::Unsupported(why)),
        }
        self.ready = true;
        Ok(())
    }

    /// Copies the desktop into `slot` (8-bit BGRA, the display's size); false when there is none yet.
    pub fn copy_to(&self, context: &ID3D11DeviceContext, slot: &ID3D11Texture2D) -> bool {
        if self.ready {
            // SAFETY: two live 8-bit BGRA textures of the display's size on one device.
            unsafe { context.CopyResource(slot, &self.texture) };
        }
        self.ready
    }
}

/// The 16-bit float to 8-bit sRGB conversion.
struct Convert {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    multithread: ID3D11Multithread,
    /// The float picture copied where the shader can read it (the duplication's own texture need not
    /// be bound for shaders), at the display's size.
    scratch: (ID3D11Texture2D, ID3D11ShaderResourceView),
}

impl Convert {
    fn new(device: &ID3D11Device, context: &ID3D11DeviceContext, size: Size) -> Result<Self, MediaError> {
        let (vs_code, ps_code) = bytecode()?;
        let mut vs = None;
        // SAFETY: the bytecode is a compiled vertex shader; `vs` is a valid place for the result.
        unsafe { device.CreateVertexShader(vs_code, None, Some(&raw mut vs)) }.map_err(os("desktop conversion vertex shader"))?;
        let mut ps = None;
        // SAFETY: the bytecode is a compiled pixel shader; `ps` is a valid place for the result.
        unsafe { device.CreatePixelShader(ps_code, None, Some(&raw mut ps)) }.map_err(os("desktop conversion pixel shader"))?;
        Ok(Self {
            vs: vs.ok_or(MediaError::Unsupported("no desktop conversion vertex shader"))?,
            ps: ps.ok_or(MediaError::Unsupported("no desktop conversion pixel shader"))?,
            multithread: context.cast().map_err(os("Direct3D 11 multithread"))?,
            scratch: float(device, size)?,
        })
    }

    /// Converts `picture` (16-bit float, `size`) into `target`.
    fn run(&self, context: &ID3D11DeviceContext, picture: &ID3D11Texture2D, target: &ID3D11RenderTargetView, size: Size) {
        let (scratch, view) = &self.scratch;
        #[allow(clippy::cast_precision_loss)] // display sides: far below 2^24
        let viewport = D3D11_VIEWPORT {
            TopLeftX: 0.0,
            TopLeftY: 0.0,
            Width: size.width as f32,
            Height: size.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let _locked = Locked::enter(&self.multithread);
        // SAFETY: two live 16-bit float textures of the same size on one device.
        unsafe { context.CopyResource(scratch, picture) };
        // The blocks below are plain state calls on a live context with live objects of its device;
        // the slices outlive each call.
        // SAFETY: as said.
        unsafe { context.IASetInputLayout(None) };
        // SAFETY: as said.
        unsafe { context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST) };
        // SAFETY: as said.
        unsafe { context.VSSetShader(&self.vs, None) };
        // SAFETY: as said.
        unsafe { context.PSSetShader(&self.ps, None) };
        // SAFETY: as said.
        unsafe { context.PSSetShaderResources(0, Some(&[Some(view.clone())])) };
        // SAFETY: as said.
        unsafe { context.RSSetState(None) };
        // SAFETY: as said.
        unsafe { context.RSSetViewports(Some(&[viewport])) };
        // SAFETY: as said.
        unsafe { context.OMSetBlendState(None::<&ID3D11BlendState>, None, ALL_SAMPLES) };
        // SAFETY: as said.
        unsafe { context.OMSetRenderTargets(Some(&[Some(target.clone())]), None::<&ID3D11DepthStencilView>) };
        // SAFETY: the pipeline is fully set above; three vertices from their index, no buffers.
        unsafe { context.Draw(TRIANGLE, 0) };
        // SAFETY: as said.
        unsafe { context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>) };
        // SAFETY: as said.
        unsafe { context.PSSetShaderResources(0, Some(&[None])) };
    }
}

/// The conversion's shaders, compiled once a process (`None` if they did not compile).
static BYTECODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();

fn bytecode() -> Result<(&'static [u8], &'static [u8]), MediaError> {
    let code = BYTECODE.get_or_init(|| {
        let vs: ID3DBlob = compile(SHADER, s!("desktop"), s!("vs"), s!("vs_4_0")).ok()?;
        let ps: ID3DBlob = compile(SHADER, s!("desktop"), s!("ps"), s!("ps_4_0")).ok()?;
        Some((blob(&vs).to_vec(), blob(&ps).to_vec()))
    });
    code.as_ref()
        .map(|(vs, ps)| (vs.as_slice(), ps.as_slice()))
        .ok_or(MediaError::Unsupported("the desktop conversion shaders do not compile"))
}

/// A texture of `size` in `format` with `bind` flags.
fn texture(device: &ID3D11Device, size: Size, format: DXGI_FORMAT, bind_bits: i32) -> Result<ID3D11Texture2D, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.width,
        Height: size.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind(bind_bits),
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut texture = None;
    // SAFETY: `desc` is a valid description and `texture` a valid place for the result.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture)) }.map_err(os("capture copy texture"))?;
    texture.ok_or(MediaError::Unsupported("no capture copy texture"))
}

/// An 8-bit BGRA texture of `size` that can be drawn into and read by shaders, and its render target:
/// the desktop and each ring slot.
pub(super) fn bgra(device: &ID3D11Device, size: Size) -> Result<(ID3D11Texture2D, ID3D11RenderTargetView), MediaError> {
    let texture = texture(device, size, DXGI_FORMAT_B8G8R8A8_UNORM, D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0)?;
    let view = target(device, &texture)?;
    Ok((texture, view))
}

/// A 16-bit float texture of `size` that shaders can read, and its view.
fn float(device: &ID3D11Device, size: Size) -> Result<(ID3D11Texture2D, ID3D11ShaderResourceView), MediaError> {
    let texture = texture(device, size, DXGI_FORMAT_R16G16B16A16_FLOAT, D3D11_BIND_SHADER_RESOURCE.0)?;
    let mut view = None;
    // SAFETY: a live texture with the shader-resource bind flag; `view` is a valid place for the result.
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&raw mut view)) }.map_err(os("desktop conversion view"))?;
    Ok((texture, view.ok_or(MediaError::Unsupported("no desktop conversion view"))?))
}

#[cfg(test)]
mod tests;
