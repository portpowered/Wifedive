//! The last good desktop picture and the 16-bit float conversion, on the software rasterizer (WARP):
//! no display, no capture. A local-only bench times the extra copy on this computer's GPU.

use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE, D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::D3D11_SUBRESOURCE_DATA;
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_FORMAT_NV12, DXGI_FORMAT_UNKNOWN};

use super::super::super::cursor::tests::{device, finish, read};
use super::*;

const W: u32 = 8;
const H: u32 = 2;
const SIZE: Size = Size::new(W, H);

/// A texture of [`SIZE`] in `format` holding `bytes` (`pitch` bytes a row).
fn filled(device: &ID3D11Device, format: DXGI_FORMAT, bytes: &[u8], pitch: u32) -> ID3D11Texture2D {
    assert_eq!(bytes.len(), (pitch * H) as usize);
    let desc = D3D11_TEXTURE2D_DESC {
        Width: W,
        Height: H,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        ..Default::default()
    };
    let data = D3D11_SUBRESOURCE_DATA { pSysMem: bytes.as_ptr().cast(), SysMemPitch: pitch, SysMemSlicePitch: 0 };
    let mut texture = None;
    // SAFETY: valid description; `bytes` holds every row and outlives the call.
    unsafe { device.CreateTexture2D(&raw const desc, Some(&raw const data), Some(&raw mut texture)) }.unwrap();
    texture.unwrap()
}

/// A BGRA picture, each pixel's bytes from its index and `seed`.
fn bgra_bytes(seed: u8) -> Vec<u8> {
    (0..W * H).map(|i| u8::try_from(i).unwrap()).flat_map(|i| [seed, i, 255 - i, 255]).collect()
}

/// A 16-bit float RGBA picture, every pixel `rgba` (half-float bits).
fn float_bytes(rgba: [u16; 4]) -> Vec<u8> {
    (0..W * H).flat_map(|_| rgba.iter().flat_map(|c| c.to_le_bytes())).collect()
}

/// A half float's value.
fn half(bits: u16) -> f64 {
    let sign = if bits & 0x8000 != 0 { -1.0 } else { 1.0 };
    let exp = i32::from((bits >> 10) & 0x1F);
    let frac = f64::from(bits & 0x3FF);
    sign * if exp == 0 { frac * 2f64.powi(-24) } else { (1.0 + frac / 1024.0) * 2f64.powi(exp - 15) }
}

/// scRGB (linear) to 8-bit sRGB, clamped.
fn srgb(linear: f64) -> u8 {
    let c = linear.clamp(0.0, 1.0);
    let s = if c <= 0.003_130_8 { c * 12.92 } else { 1.055 * c.powf(1.0 / 2.4) - 0.055 };
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // 0..=255 after the clamp
    let byte = (s * 255.0).round() as u8;
    byte
}

/// The desktop copied into a fresh ring slot and read back, as BGRA bytes.
fn slot_bytes(device: &ID3D11Device, context: &ID3D11DeviceContext, desktop: &Desktop) -> Vec<u8> {
    let (slot, _) = bgra(device, SIZE).unwrap();
    assert!(desktop.copy_to(context, &slot), "there is a desktop");
    read(device, context, &slot, W, H).concat()
}

#[test]
fn the_desktop_formats_are_copied_converted_or_refused_by_name() {
    for f in [DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8A8_UNORM_SRGB, DXGI_FORMAT_B8G8R8A8_TYPELESS] {
        assert_eq!(format(f), Format::Copy, "{f:?}");
    }
    assert_eq!(format(DXGI_FORMAT_R16G16B16A16_FLOAT), Format::Convert);
    let refused = |f| match format(f) {
        Format::Refused(why) => why,
        other => panic!("{f:?}: {other:?}"),
    };
    assert_eq!(refused(DXGI_FORMAT_R16G16B16A16_TYPELESS), "the duplicated picture is 16-bit float (FP16 / HDR), not 8-bit BGRA");
    for f in [DXGI_FORMAT_R10G10B10A2_UNORM, DXGI_FORMAT_R10G10B10A2_TYPELESS, DXGI_FORMAT_R10G10B10_XR_BIAS_A2_UNORM] {
        assert_eq!(refused(f), "the duplicated picture is 10-bit, not 8-bit BGRA", "{f:?}");
    }
    for f in [DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM_SRGB, DXGI_FORMAT_R8G8B8A8_TYPELESS] {
        assert_eq!(refused(f), "the duplicated picture is 8-bit RGBA, not BGRA", "{f:?}");
    }
    assert_eq!(refused(DXGI_FORMAT_B8G8R8X8_UNORM), "the duplicated picture is in DXGI format 88, not 8-bit BGRA");
    assert_eq!(refused(DXGI_FORMAT_NV12), "the duplicated picture is in DXGI format 103, not 8-bit BGRA");
    assert_eq!(refused(DXGI_FORMAT_UNKNOWN), "the duplicated picture is in DXGI format 0, not 8-bit BGRA");
    assert_eq!(refused(DXGI_FORMAT(132)), "the duplicated picture is in DXGI format 132, not 8-bit BGRA");
    assert_eq!(refused(DXGI_FORMAT(133)), UNKNOWN);
    assert_eq!(refused(DXGI_FORMAT(-1)), UNKNOWN);
    // Every number names itself.
    for (n, why) in NUMBERED.iter().enumerate() {
        assert!(why.contains(&format!("format {n},")), "{n}: {why}");
    }
}

#[test]
fn a_pointer_only_picture_is_built_from_the_last_good_desktop_not_its_own_float_texture() {
    let (device, context) = device(D3D_DRIVER_TYPE_WARP);
    let mut desktop = Desktop::new(&device, &context, SIZE).unwrap();
    let empty = bgra(&device, SIZE).unwrap().0;
    assert!(!desktop.copy_to(&context, &empty), "nothing before the first picture");

    let present = bgra_bytes(7);
    desktop
        .update(&device, &context, &filled(&device, DXGI_FORMAT_B8G8R8A8_UNORM, &present, W * 4), DXGI_FORMAT_B8G8R8A8_UNORM, true)
        .unwrap();
    assert_eq!(slot_bytes(&device, &context, &desktop), present);

    // Pointer-only, unconverted: a quarter of white. Its texture is not read; the present stays.
    let pointer_only = filled(&device, DXGI_FORMAT_R16G16B16A16_FLOAT, &float_bytes([0x3400, 0x3400, 0x3400, 0x3C00]), W * 8);
    desktop.update(&device, &context, &pointer_only, DXGI_FORMAT_R16G16B16A16_FLOAT, false).unwrap();
    assert_eq!(slot_bytes(&device, &context, &desktop), present);
    // Nor is one in a format that cannot be the desktop.
    let rgba = filled(&device, DXGI_FORMAT_R8G8B8A8_UNORM, &bgra_bytes(99), W * 4);
    desktop.update(&device, &context, &rgba, DXGI_FORMAT_R8G8B8A8_UNORM, false).unwrap();
    assert_eq!(slot_bytes(&device, &context, &desktop), present);

    // A new desktop in that format is refused, by name, and leaves the last one.
    let refused = desktop.update(&device, &context, &rgba, DXGI_FORMAT_R8G8B8A8_UNORM, true);
    assert!(matches!(refused, Err(MediaError::Unsupported("the duplicated picture is 8-bit RGBA, not BGRA"))), "{refused:?}");
    assert_eq!(slot_bytes(&device, &context, &desktop), present);

    // A new desktop in 16-bit float (the duplication's first picture) is converted.
    desktop.update(&device, &context, &pointer_only, DXGI_FORMAT_R16G16B16A16_FLOAT, true).unwrap();
    let grey = |p: &[u8]| p[..3].iter().all(|c| c.abs_diff(srgb(0.25)) <= 1) && p[3] == 255;
    assert!(slot_bytes(&device, &context, &desktop).chunks(4).all(grey));

    // After a resize there is no desktop: the next picture is taken whatever it says.
    desktop.resize(&device, SIZE).unwrap();
    assert!(!desktop.copy_to(&context, &empty));
    desktop.update(&device, &context, &pointer_only, DXGI_FORMAT_R16G16B16A16_FLOAT, false).unwrap();
    assert!(slot_bytes(&device, &context, &desktop).chunks(4).all(grey));
}

#[test]
fn a_float_picture_converts_to_srgb_clamped() {
    // 0, a value on the linear segment, 0.1, 0.25, 0.5, 1, 2 (above white) and -1 (below black).
    const VALUES: [u16; 8] = [0x0000, 0x1A8C, 0x2E66, 0x3400, 0x3800, 0x3C00, 0x4000, 0xBC00];
    let (device, context) = device(D3D_DRIVER_TYPE_WARP);
    let mut desktop = Desktop::new(&device, &context, SIZE).unwrap();
    // Pixel i: red VALUES[i], green VALUES[i + 1], blue VALUES[i + 2] (wrapping), alpha 1; both rows.
    let pixel = |i: usize| [VALUES[i % 8], VALUES[(i + 1) % 8], VALUES[(i + 2) % 8], 0x3C00];
    let bytes: Vec<u8> = (0..(W * H) as usize).flat_map(|i| pixel(i % W as usize).into_iter().flat_map(u16::to_le_bytes)).collect();
    let picture = filled(&device, DXGI_FORMAT_R16G16B16A16_FLOAT, &bytes, W * 8);
    desktop.update(&device, &context, &picture, DXGI_FORMAT_R16G16B16A16_FLOAT, true).unwrap();
    let out = slot_bytes(&device, &context, &desktop);
    for (i, got) in out.chunks(4).enumerate() {
        let [r, g, b, _] = pixel(i % W as usize);
        let want = [srgb(half(b)), srgb(half(g)), srgb(half(r)), 255];
        assert!(got.iter().zip(want).all(|(g, w)| g.abs_diff(w) <= 1), "pixel {i}: {got:?}, want {want:?}");
    }
    // Clamped exactly: pixel 4's blue is 2.0, pixel 5's is -1.
    assert_eq!((out[16], out[20]), (255, 0));
}

/// Times `RUNS` pictures on a `kind` device at 1080p: straight into the ring (the old way), and
/// through the desktop (one more copy).
fn copy_cost(kind: D3D_DRIVER_TYPE) {
    const RUNS: u32 = 200;
    let (device, context) = device(kind);
    let size = Size::new(1920, 1080);
    let (duplicated, _) = bgra(&device, size).unwrap();
    let (slot, _) = bgra(&device, size).unwrap();
    let mut desktop = Desktop::new(&device, &context, size).unwrap();
    let time = |through_desktop: bool, desktop: &mut Desktop| {
        finish(&device, &context);
        let started = std::time::Instant::now();
        for _ in 0..RUNS {
            if through_desktop {
                desktop.update(&device, &context, &duplicated, DXGI_FORMAT_B8G8R8A8_UNORM, true).unwrap();
                desktop.copy_to(&context, &slot);
            } else {
                // SAFETY: same size and format on one device.
                unsafe { context.CopyResource(&slot, &duplicated) };
            }
        }
        finish(&device, &context);
        started.elapsed().as_secs_f64() * 1e6 / f64::from(RUNS)
    };
    let straight = time(false, &mut desktop);
    let through = time(true, &mut desktop);
    println!(
        "{kind:?} 1080p, CPU and GPU together: straight {straight:.1} us a picture, through the desktop {through:.1} us (+{:.1})",
        through - straight
    );
}

#[test]
#[ignore = "local only: copies on this computer's GPU and on WARP; run by hand"]
fn local_only_desktop_copy_cost_at_1080p() {
    copy_cost(D3D_DRIVER_TYPE_HARDWARE);
    copy_cost(D3D_DRIVER_TYPE_WARP);
}
