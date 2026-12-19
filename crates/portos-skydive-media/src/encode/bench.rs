//! Local-only encode timing: the real (hardware first) H.264 encoder on synthetic 1920×1080
//! pictures, without screen capture. A scrolling BGRA picture is written into a texture in code,
//! scaled to NV12 by the same video processor the pipeline uses, and encoded; each frame's time is
//! taken as the pipeline's `encode_us` is: from just after the scale was queued to the access unit
//! coming out. Run once idle and once with another device keeping the GPU's copy engine busy.
//!
//! Uses this computer's GPU, nothing else (no capture, input, network or audio). Run by hand:
//!
//! ```text
//! cargo test -p portos-skydive-media --release --lib local_only_encode_bench -- --ignored --nocapture --test-threads=1
//! ```
#![allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::too_many_lines)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_UNKNOWN, D3D_FEATURE_LEVEL_11_0};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_CREATE_DEVICE_FLAG, D3D11_QUERY_DESC, D3D11_QUERY_EVENT, D3D11_SDK_VERSION,
    D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Query, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_SAMPLE_DESC};
use windows::Win32::Graphics::Dxgi::{CreateDXGIFactory1, IDXGIFactory1};

use super::{EncodeEvent, EncodeParams, H264Encoder, MfRuntime, device_manager};
use crate::capture::{Gpu, Scaler, primary_monitor};
use crate::clock::{self, MonoTime, NS_PER_MS, NS_PER_S};
use crate::nal::level_for;
use crate::{CONTEXT_BITRATE, Size};

const SIZE: Size = Size::new(1920, 1080);
const FPS: u32 = 30;
const WARMUP: usize = 60;
const FRAMES: usize = 300;
const SURFACES: usize = 4;
const BYTES_PER_PIXEL: u32 = 4;
/// Rows the picture scrolls each frame.
const SCROLL_ROWS: usize = 6;
/// Distinct pictures, shown in turn (the scroll wraps after them).
const SOURCES: usize = 16;
/// The load device's textures: 4096² RGBA, 64 MiB each.
const LOAD_SIDE: u32 = 4096;
/// Copies the load device queues before it waits for them.
const LOAD_BATCH: usize = 32;

#[derive(Debug, Default)]
struct Spread {
    avg_us: f64,
    p50_us: u64,
    p90_us: u64,
    p99_us: u64,
    max_us: u64,
}

fn spread(mut us: Vec<u64>) -> Spread {
    us.sort_unstable();
    let at = |q: f64| us[((us.len() as f64 * q).ceil() as usize).saturating_sub(1).min(us.len() - 1)];
    Spread {
        avg_us: us.iter().sum::<u64>() as f64 / us.len() as f64,
        p50_us: at(0.50),
        p90_us: at(0.90),
        p99_us: at(0.99),
        max_us: *us.last().unwrap(),
    }
}

/// A picture taller than the frame, so each frame shows it scrolled a little further: text-like
/// runs of dark pixels on light rows, and some coloured blocks.
fn pattern(rows: usize) -> Vec<u8> {
    let w = SIZE.width as usize;
    let mut seed = 0x2545_F491_4F6C_DD1Du64;
    let mut next = move || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };
    let mut px = vec![0xF0u8; w * rows * BYTES_PER_PIXEL as usize];
    for row in 0..rows {
        let line = &mut px[row * w * 4..(row + 1) * w * 4];
        if row % 18 < 12 {
            let mut x = 0;
            while x < w {
                let run = (next() % 9 + 1) as usize;
                let ink = next() % 3 == 0;
                for p in x..(x + run).min(w) {
                    if ink {
                        line[p * 4..p * 4 + 3].copy_from_slice(&[0x20, 0x20, 0x20]);
                    }
                }
                x += run;
            }
        }
        if (row / 120) % 3 == 1 {
            let colour = [(row * 3) as u8, 0x80, (255 - row % 256) as u8];
            for p in (w / 2)..(w / 2 + 300) {
                line[p * 4..p * 4 + 3].copy_from_slice(&colour);
            }
        }
    }
    px
}

fn texture(device: &ID3D11Device, width: u32, height: u32, format: windows::Win32::Graphics::Dxgi::Common::DXGI_FORMAT) -> ID3D11Texture2D {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: width,
        Height: height,
        MipLevels: 1,
        ArraySize: 1,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: (D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0) as u32,
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let mut t = None;
    // SAFETY: a valid description and a valid place for the result.
    unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut t)) }.unwrap();
    t.unwrap()
}

/// Another device on the same adapter that keeps copying 64 MiB textures until `stop`: work the
/// GPU scheduler must interleave with ours, as DWM's and other apps' is on a real call.
fn load(luid: [u8; 8], stop: Arc<AtomicBool>) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        // SAFETY: plain call.
        let factory: IDXGIFactory1 = unsafe { CreateDXGIFactory1() }.unwrap();
        let adapter = (0..16)
            // SAFETY: plain COM call; past the last adapter it fails.
            .map_while(|i| unsafe { factory.EnumAdapters1(i) }.ok())
            .find(|a| {
                // SAFETY: plain COM call.
                let d = unsafe { a.GetDesc1() }.unwrap();
                let mut l = [0u8; 8];
                l[..4].copy_from_slice(&d.AdapterLuid.LowPart.to_le_bytes());
                l[4..].copy_from_slice(&d.AdapterLuid.HighPart.to_le_bytes());
                l == luid
            })
            .unwrap();
        let (mut device, mut context): (Option<ID3D11Device>, Option<ID3D11DeviceContext>) = (None, None);
        // SAFETY: valid out pointers and feature levels.
        unsafe {
            D3D11CreateDevice(
                &adapter,
                D3D_DRIVER_TYPE_UNKNOWN,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_FLAG(0),
                Some(&[D3D_FEATURE_LEVEL_11_0]),
                D3D11_SDK_VERSION,
                Some(&raw mut device),
                None,
                Some(&raw mut context),
            )
        }
        .unwrap();
        let (device, context) = (device.unwrap(), context.unwrap());
        let a = texture(&device, LOAD_SIDE, LOAD_SIDE, DXGI_FORMAT_R8G8B8A8_UNORM);
        let b = texture(&device, LOAD_SIDE, LOAD_SIDE, DXGI_FORMAT_R8G8B8A8_UNORM);
        let desc = D3D11_QUERY_DESC { Query: D3D11_QUERY_EVENT, MiscFlags: 0 };
        let mut query: Option<ID3D11Query> = None;
        // SAFETY: a valid description and place for the query.
        unsafe { device.CreateQuery(&raw const desc, Some(&raw mut query)) }.unwrap();
        let query = query.unwrap();
        while !stop.load(Ordering::Relaxed) {
            for i in 0..LOAD_BATCH {
                let (dst, src) = if i % 2 == 0 { (&a, &b) } else { (&b, &a) };
                // SAFETY: two live textures of one size and format.
                unsafe { context.CopyResource(dst, src) };
            }
            // SAFETY: a live query.
            unsafe { context.End(&query) };
            // SAFETY: plain call.
            unsafe { context.Flush() };
            // Busy-poll the batch's completion so the queue never runs dry or grows without bound.
            loop {
                let mut done = windows::core::BOOL(0);
                // SAFETY: a live event query, whose data is one BOOL; `done` is a valid place for it.
                let _ = unsafe { context.GetData(&query, Some((&raw mut done).cast()), 4, 0) };
                if done.as_bool() || stop.load(Ordering::Relaxed) {
                    break;
                }
                std::thread::yield_now();
            }
        }
    })
}

/// Encodes `WARMUP + FRAMES` pictures at `FPS` and returns the last `FRAMES` frames' encode times,
/// and the encoder's name.
fn run(gpu: &Gpu, hardware: bool) -> (String, Spread) {
    let manager = device_manager(gpu).unwrap();
    let params = EncodeParams {
        size: SIZE,
        fps: FPS,
        bitrate: CONTEXT_BITRATE,
        gop: u32::MAX,
        level: Some(u32::from(level_for(SIZE, FPS))),
        wait_ms: 500,
    };
    let mut encoder = H264Encoder::new(gpu, &manager, params, hardware).unwrap();
    let mut scaler = Scaler::new(gpu, SIZE, SIZE, SURFACES).unwrap();
    encoder.bind(gpu, scaler.surfaces()).unwrap();
    // The pictures are uploaded once, before timing: a captured picture is already on the GPU.
    let rows = SIZE.height as usize + SCROLL_ROWS * SOURCES;
    let px = pattern(rows);
    let pitch = SIZE.width * BYTES_PER_PIXEL;
    let sources: Vec<ID3D11Texture2D> = (0..SOURCES)
        .map(|i| {
            let t = texture(&gpu.device, SIZE.width, SIZE.height, DXGI_FORMAT_B8G8R8A8_UNORM);
            let from = &px[i * SCROLL_ROWS * pitch as usize..];
            // SAFETY: `from` holds at least `SIZE.height` rows of `pitch` bytes.
            unsafe { gpu.context.UpdateSubresource(&t, 0, None, from.as_ptr().cast(), pitch, 0) };
            t
        })
        .collect();
    let period = NS_PER_S / u64::from(FPS);
    let mut times = Vec::with_capacity(FRAMES);
    let start = clock::now();
    for frame in 0..WARMUP + FRAMES {
        let due = start.add_ns(period * frame as u64);
        while clock::now() < due {
            std::thread::sleep(std::time::Duration::from_micros(200));
        }
        let index = frame % SURFACES;
        scaler.scale(gpu, &sources[frame % SOURCES], index).unwrap();
        let surface = scaler.surfaces().nth(index).cloned().unwrap();
        let submitted = clock::now();
        let mut out: Option<MonoTime> = None;
        let mut note = |e: EncodeEvent<'_>| {
            if let EncodeEvent::Output(..) = e {
                out.get_or_insert_with(clock::now);
            }
        };
        let time = (frame as i64 + 1) * 10_000_000 / i64::from(FPS);
        encoder.encode(gpu, index, &surface, time, frame == 0, false, &mut note).unwrap();
        let deadline = submitted.add_ns(500 * NS_PER_MS);
        while out.is_none() && clock::now() < deadline {
            encoder
                .collect(&mut |_, _| {
                    out.get_or_insert_with(clock::now);
                    Ok(())
                })
                .unwrap();
        }
        let encoded = out.expect("the frame came out within 500 ms");
        if frame >= WARMUP {
            times.push(encoded.since(submitted) / 1_000);
        }
    }
    (encoder.info.name.clone(), spread(times))
}

#[test]
#[ignore = "local only: encodes synthetic frames on this computer's GPU; run by hand"]
fn local_only_encode_bench_1080p() {
    let _mf = MfRuntime::start().unwrap();
    let gpu = Gpu::for_monitor(primary_monitor()).unwrap();
    println!("adapter: {}", gpu.adapter);
    for hardware in [true, false] {
        for loaded in [false, true] {
            let stop = Arc::new(AtomicBool::new(false));
            let worker = loaded.then(|| load(gpu.luid, Arc::clone(&stop)));
            let (name, s) = run(&gpu, hardware);
            stop.store(true, Ordering::Relaxed);
            if let Some(w) = worker {
                w.join().unwrap();
            }
            println!(
                "{name}{}: {FRAMES} frames {}x{}: avg {:.2} ms, p50 {:.2}, p90 {:.2}, p99 {:.2}, max {:.2}",
                if loaded { " (GPU loaded)" } else { "" },
                SIZE.width,
                SIZE.height,
                s.avg_us / 1_000.0,
                s.p50_us as f64 / 1_000.0,
                s.p90_us as f64 / 1_000.0,
                s.p99_us as f64 / 1_000.0,
                s.max_us as f64 / 1_000.0,
            );
        }
    }
}
