//! The cursor, drawn into Desktop Duplication's pictures (Graphics Capture draws it in itself;
//! Desktop Duplication reports where the pointer is and its shape, and leaves it out).
//!
//! A shape becomes two small BGRA textures when it changes ([`Shape::convert`], on the CPU, a few
//! thousand pixels): `over`, alpha-blended onto the picture, and `invert`, drawn with the blend
//! `src·(1−dst) + dst·(1−src)`, which inverts the picture where `invert` is white and leaves it where
//! it is black. For a monochrome shape that is exact (black, white, transparent, inverted). A
//! masked-colour shape's XOR pixels go into `invert` with their colour: exact for channels of 0 and
//! 255 (inverting, or leaving), the "exclusion" blend in between, which is close to XOR.
//!
//! Each picture then costs one or two draws of a quad the cursor's size (a pixel shader that samples
//! the shape, compiled once a process with `D3DCompile` from the system's `d3dcompiler_47.dll`): a
//! few hundred pixels written, and a dozen context calls, under the device's lock so no other
//! thread's calls come between them.
//!
//! The draw leaves its shaders, sampler, blend state, viewport and topology bound on the shared
//! immediate context (it unbinds only its render target and shape). The only other draw on it is
//! Desktop Duplication's 16-bit float conversion (`duplication/desktop.rs`), which sets its whole
//! pipeline state under the same lock; the scaler and change detection use copies and the video
//! processor. A component that draws there must do the same.

use windows::Win32::Foundation::POINT;
use windows::Win32::Graphics::Direct3D::Fxc::{D3DCOMPILE_ENABLE_STRICTNESS, D3DCOMPILE_OPTIMIZATION_LEVEL3, D3DCompile};
use windows::Win32::Graphics::Direct3D::{D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP, ID3DBlob};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_SHADER_RESOURCE, D3D11_BLEND, D3D11_BLEND_DESC, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_ALPHA,
    D3D11_BLEND_INV_SRC_COLOR, D3D11_BLEND_ONE, D3D11_BLEND_OP_ADD, D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_ZERO, D3D11_COLOR_WRITE_ENABLE_ALL,
    D3D11_COMPARISON_NEVER, D3D11_FILTER_MIN_MAG_MIP_POINT, D3D11_FLOAT32_MAX, D3D11_RENDER_TARGET_BLEND_DESC, D3D11_SAMPLER_DESC,
    D3D11_SUBRESOURCE_DATA, D3D11_TEXTURE_ADDRESS_CLAMP, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11_VIEWPORT, ID3D11BlendState,
    ID3D11DepthStencilView, ID3D11Device, ID3D11DeviceContext, ID3D11Multithread, ID3D11PixelShader, ID3D11RenderTargetView,
    ID3D11SamplerState, ID3D11ShaderResourceView, ID3D11Texture2D, ID3D11VertexShader,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::core::{Interface, PCSTR, s};

use std::sync::OnceLock;

use super::{bind, os};
use crate::MediaError;

/// Bytes of a BGRA pixel.
const BGRA: usize = 4;
/// The alpha byte's index in a BGRA pixel.
const ALPHA: usize = 3;
/// Opaque, and a masked-colour pixel's "XOR with the screen" mark.
const OPAQUE: u8 = 0xFF;
const WHITE: [u8; BGRA] = [0xFF, 0xFF, 0xFF, 0xFF];
const BLACK: [u8; BGRA] = [0, 0, 0, OPAQUE];
const CLEAR: [u8; BGRA] = [0; BGRA];
/// The largest shape drawn, each way (Windows's largest accessibility cursor is 256 pixels).
const MAX_SIDE: u32 = 512;
/// Bits in a byte of a monochrome mask, most significant first.
const BITS: usize = 8;
const TOP_BIT: u8 = 0x80;
/// A quad as a triangle strip: four vertices, made by the vertex shader from their index.
const QUAD: u32 = 4;
/// A blend description has one state per simultaneous render target (`D3D11_SIMULTANEOUS_RENDER_TARGET_COUNT`).
const RENDER_TARGETS: usize = 8;
/// Every sample counts (`OMSetBlendState`'s mask).
const ALL_SAMPLES: u32 = u32::MAX;

/// The quad over the viewport (the cursor's rectangle), and the shape sampled pixel for pixel.
const SHADER: &str = "
struct V { float4 pos : SV_Position; float2 uv : TEXCOORD0; };
V vs(uint id : SV_VertexID) {
    V v;
    v.uv = float2(id & 1, id >> 1);
    v.pos = float4(v.uv.x * 2 - 1, 1 - v.uv.y * 2, 0, 1);
    return v;
}
Texture2D shape : register(t0);
SamplerState nearest : register(s0);
float4 ps(V v) : SV_Target { return shape.Sample(nearest, v.uv); }
";

/// How Desktop Duplication encodes a pointer shape (`DXGI_OUTDUPL_POINTER_SHAPE_TYPE`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ShapeKind {
    /// 32-bit BGRA with alpha.
    Color,
    /// 32-bit BGR; alpha 0 replaces the screen with the colour, 0xFF XORs the screen with it.
    MaskedColor,
    /// 1 bit a pixel: an AND mask over an XOR mask, the reported height both together.
    Monochrome,
}

/// A pointer shape ready to upload: `over` (straight alpha) and, if any pixel inverts the screen,
/// `invert` (white where it inverts, zero, which leaves the picture, elsewhere).
#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) struct Shape {
    pub width: u32,
    pub height: u32,
    pub over: Vec<u8>,
    pub invert: Option<Vec<u8>>,
}

impl Shape {
    /// The shape `data` holds (`pitch` bytes a row, `height` rows as reported); `None` if it is
    /// empty, too large or shorter than its size says.
    pub fn convert(kind: ShapeKind, width: u32, height: u32, pitch: u32, data: &[u8]) -> Option<Self> {
        let rows = if kind == ShapeKind::Monochrome { height / 2 } else { height };
        if width == 0 || rows == 0 || width > MAX_SIDE || rows > MAX_SIDE {
            return None;
        }
        let pitch = usize::try_from(pitch).ok()?;
        let (w, h) = (usize::try_from(width).ok()?, usize::try_from(rows).ok()?);
        let row_bytes = if kind == ShapeKind::Monochrome { w.div_ceil(BITS) } else { w * BGRA };
        let stored = if kind == ShapeKind::Monochrome { 2 * h } else { h };
        if pitch < row_bytes || data.len() < (stored - 1) * pitch + row_bytes {
            return None;
        }
        let mut over = Vec::with_capacity(w * h * BGRA);
        let mut invert = vec![0u8; w * h * BGRA];
        let mut inverts = false;
        for y in 0..h {
            for x in 0..w {
                let (o, i) = match kind {
                    ShapeKind::Color => (pixel(data, y * pitch + x * BGRA), CLEAR),
                    ShapeKind::MaskedColor => masked(pixel(data, y * pitch + x * BGRA)),
                    ShapeKind::Monochrome => monochrome(bit(data, y * pitch, x), bit(data, (y + h) * pitch, x)),
                };
                over.extend_from_slice(&o);
                if i != CLEAR {
                    inverts = true;
                    invert[(y * w + x) * BGRA..][..BGRA].copy_from_slice(&i);
                }
            }
        }
        Some(Self { width, height: rows, over, invert: inverts.then_some(invert) })
    }
}

fn pixel(data: &[u8], at: usize) -> [u8; BGRA] {
    data.get(at..at + BGRA).and_then(|p| p.try_into().ok()).unwrap_or(CLEAR)
}

fn bit(data: &[u8], row: usize, x: usize) -> bool {
    let byte = data.get(row + x / BITS).copied().unwrap_or(0);
    byte & (TOP_BIT >> (x % BITS)) != 0
}

/// A masked-colour pixel as (over, invert).
fn masked(p: [u8; BGRA]) -> ([u8; BGRA], [u8; BGRA]) {
    if p[ALPHA] == OPAQUE { (CLEAR, [p[0], p[1], p[2], OPAQUE]) } else { ([p[0], p[1], p[2], OPAQUE], CLEAR) }
}

/// A monochrome pixel's AND and XOR bits as (over, invert).
fn monochrome(and: bool, xor: bool) -> ([u8; BGRA], [u8; BGRA]) {
    match (and, xor) {
        (false, false) => (BLACK, CLEAR),
        (false, true) => (WHITE, CLEAR),
        (true, false) => (CLEAR, CLEAR),
        (true, true) => (CLEAR, WHITE),
    }
}

/// The current shape on the GPU.
struct Uploaded {
    over: ID3D11ShaderResourceView,
    invert: Option<ID3D11ShaderResourceView>,
    width: u32,
    height: u32,
}

/// Draws the cursor into a picture.
pub(crate) struct Painter {
    vs: ID3D11VertexShader,
    ps: ID3D11PixelShader,
    nearest: ID3D11SamplerState,
    over: ID3D11BlendState,
    invert: ID3D11BlendState,
    shape: Option<Uploaded>,
    multithread: ID3D11Multithread,
}

impl Painter {
    pub fn new(device: &ID3D11Device, context: &ID3D11DeviceContext) -> Result<Self, MediaError> {
        let (vs_code, ps_code) = bytecode()?;
        let mut vs = None;
        // SAFETY: the bytecode is a compiled vertex shader; `vs` is a valid place for the result.
        unsafe { device.CreateVertexShader(vs_code, None, Some(&raw mut vs)) }.map_err(os("cursor vertex shader"))?;
        let mut ps = None;
        // SAFETY: the bytecode is a compiled pixel shader; `ps` is a valid place for the result.
        unsafe { device.CreatePixelShader(ps_code, None, Some(&raw mut ps)) }.map_err(os("cursor pixel shader"))?;
        let desc = D3D11_SAMPLER_DESC {
            Filter: D3D11_FILTER_MIN_MAG_MIP_POINT,
            AddressU: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressV: D3D11_TEXTURE_ADDRESS_CLAMP,
            AddressW: D3D11_TEXTURE_ADDRESS_CLAMP,
            ComparisonFunc: D3D11_COMPARISON_NEVER,
            MaxLOD: D3D11_FLOAT32_MAX,
            ..Default::default()
        };
        let mut nearest = None;
        // SAFETY: `desc` is a valid sampler description and `nearest` a valid place for the result.
        unsafe { device.CreateSamplerState(&raw const desc, Some(&raw mut nearest)) }.map_err(os("cursor sampler"))?;
        Ok(Self {
            vs: vs.ok_or(MediaError::Unsupported("no cursor vertex shader"))?,
            ps: ps.ok_or(MediaError::Unsupported("no cursor pixel shader"))?,
            nearest: nearest.ok_or(MediaError::Unsupported("no cursor sampler"))?,
            over: blend(device, D3D11_BLEND_SRC_ALPHA, D3D11_BLEND_INV_SRC_ALPHA)?,
            invert: blend(device, D3D11_BLEND_INV_DEST_COLOR, D3D11_BLEND_INV_SRC_COLOR)?,
            shape: None,
            multithread: context.cast().map_err(os("Direct3D 11 multithread"))?,
        })
    }

    /// Uploads a new pointer shape.
    pub fn set_shape(&mut self, device: &ID3D11Device, shape: &Shape) -> Result<(), MediaError> {
        let over = view(device, shape, &shape.over)?;
        let invert = shape.invert.as_ref().map(|i| view(device, shape, i)).transpose()?;
        self.shape = Some(Uploaded { over, invert, width: shape.width, height: shape.height });
        Ok(())
    }

    /// Draws the current shape (if there is one) into `target` with its top-left corner `at`.
    pub fn draw(&self, context: &ID3D11DeviceContext, target: &ID3D11RenderTargetView, at: POINT) {
        let Some(shape) = &self.shape else { return };
        #[allow(clippy::cast_precision_loss)] // display coordinates and cursor sides: far below 2^24
        let viewport = D3D11_VIEWPORT {
            TopLeftX: at.x as f32,
            TopLeftY: at.y as f32,
            Width: shape.width as f32,
            Height: shape.height as f32,
            MinDepth: 0.0,
            MaxDepth: 1.0,
        };
        let _locked = Locked::enter(&self.multithread);
        // The blocks below are plain state calls on a live context with live objects of its device;
        // the slices outlive each call.
        // SAFETY: as said.
        unsafe { context.IASetInputLayout(None) };
        // SAFETY: as said.
        unsafe { context.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLESTRIP) };
        // SAFETY: as said.
        unsafe { context.VSSetShader(&self.vs, None) };
        // SAFETY: as said.
        unsafe { context.PSSetShader(&self.ps, None) };
        // SAFETY: as said.
        unsafe { context.PSSetSamplers(0, Some(&[Some(self.nearest.clone())])) };
        // SAFETY: as said.
        unsafe { context.RSSetState(None) };
        // SAFETY: as said.
        unsafe { context.RSSetViewports(Some(&[viewport])) };
        // SAFETY: as said.
        unsafe { context.OMSetRenderTargets(Some(&[Some(target.clone())]), None::<&ID3D11DepthStencilView>) };
        pass(context, &shape.over, &self.over);
        if let Some(invert) = &shape.invert {
            pass(context, invert, &self.invert);
        }
        // Nothing stays bound: the picture is the scaler's input next.
        // SAFETY: as said.
        unsafe { context.OMSetRenderTargets(None, None::<&ID3D11DepthStencilView>) };
        // SAFETY: as said.
        unsafe { context.PSSetShaderResources(0, Some(&[None])) };
    }
}

/// One draw of the quad sampling `shape`, blended with `blend`, on the pipeline `draw` set.
fn pass(context: &ID3D11DeviceContext, shape: &ID3D11ShaderResourceView, blend: &ID3D11BlendState) {
    // SAFETY: plain state call with a live view of this device; the slice outlives the call.
    unsafe { context.PSSetShaderResources(0, Some(&[Some(shape.clone())])) };
    // SAFETY: plain state call with a live blend state of this device.
    unsafe { context.OMSetBlendState(blend, None, ALL_SAMPLES) };
    // SAFETY: the pipeline is fully set by `Painter::draw`; four vertices from their index, no buffers.
    unsafe { context.Draw(QUAD, 0) };
}

/// A render target view of a picture the cursor is drawn into.
pub(crate) fn target(device: &ID3D11Device, texture: &ID3D11Texture2D) -> Result<ID3D11RenderTargetView, MediaError> {
    let mut view = None;
    // SAFETY: a live texture with the render-target bind flag; `view` is a valid place for the result.
    unsafe { device.CreateRenderTargetView(texture, None, Some(&raw mut view)) }.map_err(os("capture render target"))?;
    view.ok_or(MediaError::Unsupported("no capture render target"))
}

/// Holds the device's lock (`ID3D11Multithread::Enter`) until dropped.
pub(crate) struct Locked<'a>(&'a ID3D11Multithread);

impl<'a> Locked<'a> {
    pub fn enter(m: &'a ID3D11Multithread) -> Self {
        // SAFETY: plain call; balanced by `Leave` in `drop`.
        unsafe { m.Enter() };
        Self(m)
    }
}

impl Drop for Locked<'_> {
    fn drop(&mut self) {
        // SAFETY: balances the `Enter` in `enter`.
        unsafe { self.0.Leave() };
    }
}

/// The cursor's vertex and pixel shaders, compiled once a process (`None` if they did not compile:
/// the same source fails the same way every time).
static BYTECODE: OnceLock<Option<(Vec<u8>, Vec<u8>)>> = OnceLock::new();

fn bytecode() -> Result<(&'static [u8], &'static [u8]), MediaError> {
    let code = BYTECODE.get_or_init(|| {
        let vs = compile(SHADER, s!("cursor"), s!("vs"), s!("vs_4_0")).ok()?;
        let ps = compile(SHADER, s!("cursor"), s!("ps"), s!("ps_4_0")).ok()?;
        Some((blob(&vs).to_vec(), blob(&ps).to_vec()))
    });
    code.as_ref().map(|(vs, ps)| (vs.as_slice(), ps.as_slice())).ok_or(MediaError::Unsupported("the cursor shaders do not compile"))
}

/// Compiles `entry` of the HLSL `source` (called `name` in the compiler's messages) for `target`.
pub(crate) fn compile(source: &'static str, name: PCSTR, entry: PCSTR, target: PCSTR) -> Result<ID3DBlob, MediaError> {
    let mut code = None;
    // SAFETY: the source pointer and length describe `source`, which is 'static; the callers pass
    // `s!()` literals for the names, which are NUL-terminated and 'static; `code` is a valid place
    // for the result.
    unsafe {
        D3DCompile(
            source.as_ptr().cast(),
            source.len(),
            name,
            None,
            None,
            entry,
            target,
            D3DCOMPILE_ENABLE_STRICTNESS | D3DCOMPILE_OPTIMIZATION_LEVEL3,
            0,
            &raw mut code,
            None,
        )
    }
    .map_err(os("compile a capture shader"))?;
    code.ok_or(MediaError::Unsupported("no capture shader"))
}

/// The bytes of a compiled shader.
pub(crate) fn blob(code: &ID3DBlob) -> &[u8] {
    // SAFETY: plain COM call.
    let ptr = unsafe { code.GetBufferPointer() };
    // SAFETY: plain COM call.
    let len = unsafe { code.GetBufferSize() };
    // SAFETY: the blob owns `len` bytes at `ptr` for as long as it lives, which outlives the slice.
    unsafe { std::slice::from_raw_parts(ptr.cast::<u8>(), len) }
}

fn blend(device: &ID3D11Device, src: D3D11_BLEND, dest: D3D11_BLEND) -> Result<ID3D11BlendState, MediaError> {
    let target = D3D11_RENDER_TARGET_BLEND_DESC {
        BlendEnable: true.into(),
        SrcBlend: src,
        DestBlend: dest,
        BlendOp: D3D11_BLEND_OP_ADD,
        // The picture keeps its own alpha.
        SrcBlendAlpha: D3D11_BLEND_ZERO,
        DestBlendAlpha: D3D11_BLEND_ONE,
        BlendOpAlpha: D3D11_BLEND_OP_ADD,
        RenderTargetWriteMask: u8::try_from(D3D11_COLOR_WRITE_ENABLE_ALL.0).unwrap_or(u8::MAX),
    };
    let desc = D3D11_BLEND_DESC { RenderTarget: [target; RENDER_TARGETS], ..Default::default() };
    let mut state = None;
    // SAFETY: `desc` is a valid blend description and `state` a valid place for the result.
    unsafe { device.CreateBlendState(&raw const desc, Some(&raw mut state)) }.map_err(os("cursor blend state"))?;
    state.ok_or(MediaError::Unsupported("no cursor blend state"))
}

/// A shader view of a BGRA texture of `shape`'s size holding `pixels`.
fn view(device: &ID3D11Device, shape: &Shape, pixels: &[u8]) -> Result<ID3D11ShaderResourceView, MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: shape.width,
        Height: shape.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind(D3D11_BIND_SHADER_RESOURCE.0),
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let pitch = shape.width.saturating_mul(u32::try_from(BGRA).unwrap_or(0));
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: pitch, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: `desc` is valid and `pixels` holds `height` rows of `pitch` bytes (`Shape::convert`),
    // alive for the call; `texture` is a valid place for the result.
    unsafe { device.CreateTexture2D(&raw const desc, Some(&raw const data), Some(&raw mut texture)) }.map_err(os("cursor texture"))?;
    let texture = texture.ok_or(MediaError::Unsupported("no cursor texture"))?;
    let mut srv = None;
    // SAFETY: a live texture with the shader-resource bind flag; `srv` is a valid place for the result.
    unsafe { device.CreateShaderResourceView(&texture, None, Some(&raw mut srv)) }.map_err(os("cursor texture view"))?;
    srv.ok_or(MediaError::Unsupported("no cursor texture view"))
}

#[cfg(test)]
pub(super) mod tests;
