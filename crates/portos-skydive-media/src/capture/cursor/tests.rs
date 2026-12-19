//! The cursor's shapes on the CPU, and its drawing on the software rasterizer (WARP, present on every
//! Windows): no display, no capture. A local-only bench times the per-picture work on this
//! computer's GPU.

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ,
    D3D11_MAPPED_SUBRESOURCE, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION, D3D11_USAGE_STAGING, D3D11CreateDevice,
};
use windows::core::BOOL;

use super::*;

const SIDE: u32 = 16;
/// The picture's colour before the cursor: BGRA.
const BACKGROUND: [u8; BGRA] = [40, 80, 160, 255];

pub(in crate::capture) fn device(kind: D3D_DRIVER_TYPE) -> (ID3D11Device, ID3D11DeviceContext) {
    let (mut device, mut context) = (None, None);
    // SAFETY: the out pointers are valid places; the feature-level slice outlives the call.
    unsafe {
        D3D11CreateDevice(
            None,
            kind,
            HMODULE::default(),
            D3D11_CREATE_DEVICE_BGRA_SUPPORT,
            Some(&[D3D_FEATURE_LEVEL_11_0]),
            D3D11_SDK_VERSION,
            Some(&raw mut device),
            None,
            Some(&raw mut context),
        )
    }
    .unwrap();
    (device.unwrap(), context.unwrap())
}

/// A picture of `size` filled with [`BACKGROUND`], and its render target.
fn picture(device: &ID3D11Device, width: u32, height: u32) -> (ID3D11Texture2D, ID3D11RenderTargetView) {
    let pixels = BACKGROUND.repeat((width * height) as usize);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0),
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: pixels.as_ptr().cast(), SysMemPitch: width * 4, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: valid description; `pixels` holds every row and outlives the call.
    unsafe { device.CreateTexture2D(&raw const desc, Some(&raw const data), Some(&raw mut texture)) }.unwrap();
    let texture = texture.unwrap();
    let view = target(device, &texture).unwrap();
    (texture, view)
}

/// Every pixel of `texture`, row by row.
pub(in crate::capture) fn read(
    device: &ID3D11Device,
    context: &ID3D11DeviceContext,
    texture: &ID3D11Texture2D,
    width: u32,
    height: u32,
) -> Vec<[u8; BGRA]> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_STAGING,
        CPUAccessFlags: u32::try_from(D3D11_CPU_ACCESS_READ.0).unwrap(),
        ..Default::default()
    };
    let mut staging = None;
    // SAFETY: valid description and output place.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut staging)) }.unwrap();
    let staging = staging.unwrap();
    // SAFETY: same size and format on one device.
    unsafe { context.CopyResource(&staging, texture) };
    let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
    // SAFETY: a staging texture with CPU read access; `mapped` is writable.
    unsafe { context.Map(&staging, 0, D3D11_MAP_READ, 0, Some(&raw mut mapped)) }.unwrap();
    let mut out = Vec::new();
    for y in 0..height as usize {
        for x in 0..width as usize {
            // SAFETY: inside the mapped rows (`RowPitch` each), read before the unmap below.
            let p = unsafe { mapped.pData.cast::<u8>().wrapping_add(y * mapped.RowPitch as usize + x * BGRA).cast::<[u8; BGRA]>().read() };
            out.push(p);
        }
    }
    // SAFETY: balances the map above.
    unsafe { context.Unmap(&staging, 0) };
    out
}

/// Waits until the GPU has done everything queued so far.
pub(in crate::capture) fn finish(device: &ID3D11Device, context: &ID3D11DeviceContext) {
    let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
    let mut query = None;
    // SAFETY: valid description and output place.
    unsafe { device.CreateQuery(&raw const desc, Some(&raw mut query)) }.unwrap();
    let query = query.unwrap();
    // SAFETY: a live event query of this device.
    unsafe { context.End(&query) };
    let mut done = BOOL(0);
    while !done.as_bool() {
        // SAFETY: an event query's data is a BOOL, `done` is one.
        let _ = unsafe { context.GetData(&query, Some((&raw mut done).cast()), u32::try_from(size_of::<BOOL>()).unwrap(), 0) };
    }
}

/// A 2×1 monochrome shape (pitch 1): AND bits then XOR bits, per pixel (and, xor).
fn mono(pixels: [(bool, bool); 2]) -> Vec<u8> {
    let row = |f: fn((bool, bool)) -> bool| pixels.iter().enumerate().fold(0u8, |b, (i, p)| if f(*p) { b | (0x80 >> i) } else { b });
    vec![row(|p| p.0), row(|p| p.1)]
}

#[test]
fn a_monochrome_shape_is_black_white_clear_or_inverting() {
    let s = Shape::convert(ShapeKind::Monochrome, 2, 2, 1, &mono([(false, false), (false, true)])).unwrap();
    assert_eq!((s.width, s.height), (2, 1), "the reported height is both masks");
    assert_eq!(s.over, [BLACK, WHITE].concat());
    assert_eq!(s.invert, None, "nothing inverts");
    let s = Shape::convert(ShapeKind::Monochrome, 2, 2, 1, &mono([(true, false), (true, true)])).unwrap();
    assert_eq!(s.over, [CLEAR, CLEAR].concat());
    assert_eq!(s.invert, Some([CLEAR, WHITE].concat()));
}

#[test]
fn a_masked_colour_shape_replaces_or_xors_and_a_colour_shape_is_copied() {
    let data = [[10, 20, 30, 0], [200, 100, 50, 0xFF]].concat();
    let s = Shape::convert(ShapeKind::MaskedColor, 2, 1, 8, &data).unwrap();
    assert_eq!(s.over, [[10, 20, 30, 0xFF], CLEAR].concat());
    assert_eq!(s.invert, Some([CLEAR, [200, 100, 50, 0xFF]].concat()));
    // Rows padded to a pitch of 12: the padding is skipped.
    let data = [[1, 2, 3, 4], [5, 6, 7, 8], [9; 4], [11, 12, 13, 14], [15, 16, 17, 18], [9; 4]].concat();
    let s = Shape::convert(ShapeKind::Color, 2, 2, 12, &data).unwrap();
    assert_eq!(s.over, [[1, 2, 3, 4], [5, 6, 7, 8], [11, 12, 13, 14], [15, 16, 17, 18]].concat());
    assert_eq!(s.invert, None);
}

#[test]
fn a_shape_shorter_than_its_size_or_too_large_is_refused() {
    assert_eq!(Shape::convert(ShapeKind::Color, 2, 2, 8, &[0; 15]), None);
    assert_eq!(Shape::convert(ShapeKind::Color, 2, 2, 4, &[0; 16]), None, "a pitch under a row");
    assert_eq!(Shape::convert(ShapeKind::Monochrome, 8, 2, 1, &[0; 1]), None, "the XOR mask is missing");
    assert_eq!(Shape::convert(ShapeKind::Monochrome, 8, 1, 1, &[0; 2]), None, "no row once halved");
    assert_eq!(Shape::convert(ShapeKind::Color, MAX_SIDE + 1, 1, (MAX_SIDE + 1) * 4, &vec![0; (MAX_SIDE as usize + 1) * 4]), None);
    assert_eq!(Shape::convert(ShapeKind::Color, 0, 1, 0, &[]), None);
}

#[test]
fn the_cursor_is_drawn_blended_inverted_and_clipped_on_the_software_rasterizer() {
    let (device, context) = device(D3D_DRIVER_TYPE_WARP);
    let (texture, view) = picture(&device, SIDE, SIDE);
    let mut painter = Painter::new(&device, &context).unwrap();
    // Nothing is drawn before a shape is set.
    painter.draw(&context, &view, POINT { x: 0, y: 0 });
    assert!(read(&device, &context, &texture, SIDE, SIDE).iter().all(|p| *p == BACKGROUND));

    // A 4×1 monochrome row: black, white, clear, inverting; at (3, 5).
    let and = 0b0011_0000;
    let xor = 0b0101_0000;
    painter.set_shape(&device, &Shape::convert(ShapeKind::Monochrome, 4, 2, 1, &[and, xor]).unwrap()).unwrap();
    painter.draw(&context, &view, POINT { x: 3, y: 5 });
    let px = read(&device, &context, &texture, SIDE, SIDE);
    let at = |x: u32, y: u32| px[(y * SIDE + x) as usize];
    let inverted = [255 - BACKGROUND[0], 255 - BACKGROUND[1], 255 - BACKGROUND[2], 255];
    assert_eq!([at(3, 5), at(4, 5), at(5, 5), at(6, 5)], [[0, 0, 0, 255], [255, 255, 255, 255], BACKGROUND, inverted]);
    let touched = [(3, 5), (4, 5), (6, 5)];
    for y in 0..SIDE {
        for x in 0..SIDE {
            if !touched.contains(&(x, y)) {
                assert_eq!(at(x, y), BACKGROUND, "({x}, {y}) is outside the cursor");
            }
        }
    }

    // A colour shape half transparent, hanging off the top-left corner: blended, clipped.
    let (texture, view) = picture(&device, SIDE, SIDE);
    let half = [[0, 0, 255, 128]; 4].concat();
    painter.set_shape(&device, &Shape::convert(ShapeKind::Color, 2, 2, 8, &half).unwrap()).unwrap();
    painter.draw(&context, &view, POINT { x: -1, y: -1 });
    let px = read(&device, &context, &texture, SIDE, SIDE);
    let blended = px[0];
    let near = |a: u8, b: u8| a.abs_diff(b) <= 2;
    assert!(near(blended[0], 20) && near(blended[1], 40) && near(blended[2], 207) && blended[3] == 255, "{blended:?}");
    assert!(px[1..].iter().all(|p| *p == BACKGROUND), "only (0, 0) is under the visible quarter");
}

#[test]
#[ignore = "local only: copies and draws on this computer's GPU; run by hand"]
fn local_only_cursor_cost_on_a_1080p_picture() {
    const RUNS: u32 = 200;
    let (device, context) = device(D3D_DRIVER_TYPE_HARDWARE);
    let (w, h) = (1920, 1080);
    let (source, _) = picture(&device, w, h);
    let (copy, view) = picture(&device, w, h);
    let mut painter = Painter::new(&device, &context).unwrap();
    let arrow = [[0, 0, 0, 255]; 32 * 32].concat();
    painter.set_shape(&device, &Shape::convert(ShapeKind::Color, 32, 32, 128, &arrow).unwrap()).unwrap();
    let mut cpu = std::time::Duration::ZERO;
    let started = std::time::Instant::now();
    for i in 0..RUNS {
        let call = std::time::Instant::now();
        // SAFETY: same size and format on one device.
        unsafe { context.CopyResource(&copy, &source) };
        painter.draw(&context, &view, POINT { x: i32::try_from(i).unwrap(), y: 100 });
        cpu += call.elapsed();
    }
    finish(&device, &context);
    let all = started.elapsed();
    println!(
        "1080p copy + cursor draw: CPU {:.1} us a picture; CPU and GPU together {:.1} us a picture over {RUNS}",
        cpu.as_secs_f64() * 1e6 / f64::from(RUNS),
        all.as_secs_f64() * 1e6 / f64::from(RUNS)
    );
}
