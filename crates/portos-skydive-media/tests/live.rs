//! Live capture and encode of this computer's primary display: about 150
//! context frames and two inspect frames, every access unit checked, then
//! decoded back with the repository's Media Foundation decoder. Prints the
//! encoders in use, the fitted picture sizes, capture→encoded latency and
//! Rust heap allocations per frame on the steady path. A second test
//! captures a display other than the primary one, when there is one.
//!
//! Needs a Windows desktop session (not a service). Run it with:
//!
//! ```text
//! PORTOS_SKYDIVE_LIVE=1 cargo test -p portos-skydive-media --release --test live -- --ignored --nocapture --test-threads=1
//! ```
#![cfg(windows)]
// The counting allocator below is the one unsafe item: it forwards to the system allocator.
#![allow(unsafe_code)]
// A test: failing loudly is the point; the report is one long sequence.
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::too_many_lines, clippy::cast_precision_loss)]

use std::alloc::{GlobalAlloc, Layout, System};
use std::sync::atomic::{AtomicU64, Ordering};

use portos_skydive_media::clock::{self, MonoTime};
use portos_skydive_media::geom::picture_size;
use portos_skydive_media::nal::{NAL_PPS, NAL_SPS, PPS_HEADER, SPS_HEADER, level_for, nal_type, nal_units, summarize};
use portos_skydive_media::{FrameKind, MediaConfig, MediaPipeline, MonitorChoice, Size, monitors};

/// Live tests run only with `PORTOS_SKYDIVE_LIVE=1` (and `--ignored`).
fn live() -> bool {
    let on = std::env::var("PORTOS_SKYDIVE_LIVE").is_ok_and(|v| v == "1");
    if !on {
        println!("PORTOS_SKYDIVE_LIVE is not 1: skipped");
    }
    on
}

/// Physical pixels and real DPIs, as the worker sees them.
fn per_monitor_dpi_aware() {
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext};
    // SAFETY: plain call; failing (already set) is fine.
    let _ = unsafe { SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2) };
}

struct Counting;

static ALLOCATIONS: AtomicU64 = AtomicU64::new(0);

// SAFETY: every method forwards to the system allocator with the same
// arguments; counting does not touch the memory.
unsafe impl GlobalAlloc for Counting {
    unsafe fn alloc(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: the caller's contract for `alloc` is passed on unchanged.
        unsafe { System.alloc(layout) }
    }

    unsafe fn alloc_zeroed(&self, layout: Layout) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.alloc_zeroed(layout) }
    }

    unsafe fn dealloc(&self, ptr: *mut u8, layout: Layout) {
        // SAFETY: as above.
        unsafe { System.dealloc(ptr, layout) }
    }

    unsafe fn realloc(&self, ptr: *mut u8, layout: Layout, new_size: usize) -> *mut u8 {
        ALLOCATIONS.fetch_add(1, Ordering::Relaxed);
        // SAFETY: as above.
        unsafe { System.realloc(ptr, layout, new_size) }
    }
}

#[global_allocator]
static GLOBAL: Counting = Counting;

#[derive(Debug, Clone, Copy)]
struct Record {
    kind: FrameKind,
    seq: u64,
    idr: bool,
    mark_mono: MonoTime,
    ntp_ms: u64,
    source: MonoTime,
    fresh: bool,
    taken: MonoTime,
    encoded_at: MonoTime,
    offset: usize,
    len: usize,
    picture: Size,
}

/// Past 300 frames (10 s): an encoder left at a common default GOP (300, or
/// fewer) would put an IDR of its own in this run, and the IDR count catches it.
const CONTEXT_FRAMES: usize = 320;
const WARMUP_STEPS: usize = 10;

fn percentile(sorted: &[u64], p: usize) -> f64 {
    if sorted.is_empty() {
        return f64::NAN;
    }
    let i = (sorted.len() * p).div_ceil(100).saturating_sub(1).min(sorted.len() - 1);
    #[allow(clippy::cast_precision_loss)]
    let v = sorted[i] as f64 / 1e6;
    v
}

/// The hardware encoder path (falls back to software where there is none).
/// See the module comment for how to run it.
#[test]
#[ignore = "captures the desktop and uses the GPU encoder; run by hand"]
fn captures_encodes_stamps_and_decodes_the_primary_display() {
    if live() {
        run(MediaConfig::new(clock::sample()));
    }
}

/// The software encoder path: the one that reads the scaled picture back.
/// See the module comment for how to run it.
#[test]
#[ignore = "captures the desktop; run by hand"]
fn the_software_encoder_path_does_the_same() {
    if live() {
        run(MediaConfig { hardware: false, ..MediaConfig::new(clock::sample()) });
    }
}

/// A display other than the primary one, captured by its handle: the rect
/// is the one Windows reports and the pictures are fitted to it.
#[test]
#[ignore = "captures a second display; run by hand"]
fn captures_a_non_primary_display_when_there_is_one() {
    if !live() {
        return;
    }
    per_monitor_dpi_aware();
    let all = monitors();
    for m in &all {
        println!(
            "display: {}x{} at ({}, {}), {} dpi, primary {}",
            m.rect.width, m.rect.height, m.rect.left, m.rect.top, m.rect.dpi, m.primary
        );
    }
    assert_eq!(all.iter().filter(|m| m.primary).count(), 1, "one primary display");
    let Some(other) = all.iter().find(|m| !m.primary) else {
        println!("only one display: nothing more to capture");
        return;
    };
    let config = MediaConfig { monitor: MonitorChoice::Handle(other.handle), ..MediaConfig::new(clock::sample()) };
    let mut pipeline = MediaPipeline::new(config, 3_000).expect("start capture of the second display");
    assert_eq!(pipeline.monitor_rect(), other.rect);
    let display = pipeline.info().display;
    assert_eq!((display.width, display.height), (other.rect.width, other.rect.height), "capture is the granted display");
    let run = take(&mut pipeline, 20, &[10]);
    drop(pipeline);
    check_access_units(&run, config.pacing.max_fps);
    let expected = picture_size(display, FrameKind::Context, other.rect.scale());
    assert!(run.records.iter().filter(|r| r.kind == FrameKind::Context).all(|r| r.picture == expected));
    println!("second display: {} access units, context {}x{}", run.records.len(), expected.width, expected.height);
}

/// Which capture method was asked for and which one runs, and why it fell back if it did.
fn print_capture(when: &str, capture: portos_skydive_media::CaptureSetup) {
    println!(
        "{when}: asked {}, used {}, fallback {}",
        capture.asked.label(),
        capture.used.label(),
        capture.fallback_reason().unwrap_or_else(|| "none".to_owned())
    );
}

fn run(config: MediaConfig) {
    per_monitor_dpi_aware();
    let mut pipeline = MediaPipeline::new(config, 3_000).expect("start capture and encoders");
    let info = pipeline.info();
    let rect = pipeline.monitor_rect();
    println!("adapter: {}", info.adapter);
    println!("display: {}x{} at ({}, {}), {} dpi", info.display.width, info.display.height, rect.left, rect.top, rect.dpi);
    println!("context encoder: {:?}", info.context);
    println!("inspect encoder: {:?}", info.inspect);
    println!("GPU priority: {:?}", pipeline.setup().gpu_priority);
    print_capture("capture at start", pipeline.setup().capture);
    for kind in [FrameKind::Context, FrameKind::Inspect] {
        let lb = pipeline.letterbox(kind);
        println!(
            "{kind:?} picture {}x{} (level {}), scale {:.6}x{:.6}, offset ({}, {}), epoch {}",
            lb.picture.width,
            lb.picture.height,
            level_for(lb.picture, config.pacing.max_fps),
            lb.scale_x(),
            lb.scale_y(),
            lb.offset_x(),
            lb.offset_y(),
            lb.epoch.0
        );
        assert_eq!(lb.picture, picture_size(info.display, kind, rect.scale()));
        assert_eq!((lb.offset_x(), lb.offset_y()), (0, 0), "no bars");
    }
    for encoder in [&info.context, &info.inspect] {
        assert!(
            !encoder.refused.contains(portos_skydive_media::CodecSetting::GopSize),
            "{}: no GOP setting, so it may insert IDRs of its own",
            encoder.name
        );
    }
    let run = take(&mut pipeline, CONTEXT_FRAMES, &[15, 40]);
    // A duplication that fails during the run is rebuilt, and may fall back then.
    print_capture("capture after the run", pipeline.setup().capture);
    let warnings = pipeline.warnings();
    drop(pipeline);
    println!("warnings: {warnings:?}");
    assert!(!warnings.dpi_unaware, "the test process is per-monitor DPI aware");
    assert_eq!(warnings.keyframe_give_ups, 0, "every forced IDR came out");
    check_access_units(&run, config.pacing.max_fps);
    let (decoded, inspect_decoded) = decode_back(&run);
    report(&run, decoded, inspect_decoded);
}

/// What one capture run kept: the access units back to back and a record of each.
struct Run {
    bytes: Vec<u8>,
    records: Vec<Record>,
    steady_allocations: u64,
    steady_steps: u64,
}

impl Run {
    fn au(&self, r: &Record) -> &[u8] {
        &self.bytes[r.offset..r.offset + r.len]
    }
}

/// Steps the pipeline until `contexts` context frames came out and one
/// inspect frame for each entry of `inspect_at` (asked for after that many
/// context frames).
fn take(pipeline: &mut MediaPipeline, contexts: usize, inspect_at: &[usize]) -> Run {
    // Everything the callback stores is allocated up front.
    let mut run = Run { bytes: Vec::with_capacity(160 << 20), records: Vec::with_capacity(512), steady_allocations: 0, steady_steps: 0 };
    let (mut steps, mut seen, mut asked) = (0usize, 0usize, 0usize);
    let deadline = clock::now().add_ns(30_000_000_000);
    while seen < contexts || run.records.iter().filter(|r| r.kind == FrameKind::Inspect).count() < inspect_at.len() {
        assert!(clock::now() < deadline, "only {seen} context frames in 30 s");
        if inspect_at.get(asked).is_some_and(|&at| seen >= at) {
            pipeline.request_inspect();
            asked += 1;
        }
        clock::sleep_until(pipeline.next_due());
        let taken = clock::now();
        let before = ALLOCATIONS.load(Ordering::Relaxed);
        let Run { bytes, records, .. } = &mut run;
        pipeline
            .step(&mut |f| {
                let offset = bytes.len();
                if bytes.capacity() - bytes.len() >= f.annex_b.len() && records.len() < records.capacity() {
                    bytes.extend_from_slice(f.annex_b);
                    records.push(Record {
                        kind: f.kind,
                        seq: f.mark.seq.0,
                        idr: f.idr,
                        mark_mono: f.mark.mono,
                        ntp_ms: f.mark.ntp_ms.0,
                        source: f.source,
                        fresh: f.source_fresh,
                        taken,
                        encoded_at: f.encoded_at,
                        offset,
                        len: f.annex_b.len(),
                        picture: f.size,
                    });
                }
                if f.kind == FrameKind::Context {
                    seen += 1;
                }
            })
            .expect("step");
        let after = ALLOCATIONS.load(Ordering::Relaxed);
        steps += 1;
        if steps > WARMUP_STEPS {
            run.steady_allocations += after - before;
            run.steady_steps += 1;
        }
    }
    run
}

/// Every access unit: STIME first and equal to the mark, SPS normalised to
/// the picture's own level and size; IDRs only where an event asked.
fn check_access_units(run: &Run, fps: u32) {
    let mut after_inspect = false;
    let mut first_context = true;
    for r in &run.records {
        let s = summarize(run.au(r));
        assert!(s.stime_first, "seq {}: STIME SEI is not first", r.seq);
        assert_eq!(s.seis, 1, "seq {}: only the STIME SEI is sent", r.seq);
        let stime = s.stime.expect("STIME");
        assert_eq!(stime.ntp_ms().0, r.ntp_ms, "seq {}: STIME NTP time is the mark's", r.seq);
        assert_eq!(stime.capture_us, r.mark_mono.as_us(), "seq {}: STIME capture time is the mark's", r.seq);
        assert_eq!(stime.source_us, r.source.as_us(), "seq {}", r.seq);
        assert_eq!(s.idr, r.idr);
        let level = level_for(r.picture, fps);
        for nal in nal_units(run.au(r)) {
            match nal_type(nal) {
                // Baseline profile, no constraint flags, the lowest level that fits.
                NAL_SPS => assert_eq!(&nal[..4], &[SPS_HEADER, 0x42, 0x00, level], "seq {}: SPS is 4200{level:02x}", r.seq),
                NAL_PPS => assert_eq!(nal[0], PPS_HEADER),
                _ => {}
            }
        }
        if r.idr {
            let sps = s.sps.expect("SPS with the IDR");
            assert_eq!((sps.width, sps.height), (r.picture.width, r.picture.height), "seq {}: the SPS is the fitted picture", r.seq);
        }
        match r.kind {
            FrameKind::Inspect => {
                assert!(r.idr, "seq {}: inspect frames are IDR", r.seq);
                after_inspect = true;
            }
            FrameKind::Context => {
                if first_context || after_inspect {
                    assert!(r.idr, "seq {}: the first context frame and the one after an inspect are IDR", r.seq);
                }
                first_context = false;
                after_inspect = false;
            }
        }
    }
    let marks: Vec<_> = run.records.iter().map(|r| r.mark_mono).collect();
    assert!(marks.windows(2).all(|w| w[0] < w[1]), "capture times rise");
    // Event-driven keyframes: the first context frame and one after each inspect, no more.
    let inspects = run.records.iter().filter(|r| r.kind == FrameKind::Inspect).count();
    let idrs = run.records.iter().filter(|r| r.kind == FrameKind::Context && r.idr).count();
    assert!(idrs <= 1 + inspects, "{idrs} context IDRs for {inspects} inspects: an encoder inserts IDRs of its own");
}

/// Decodes the context stream in order and each inspect frame alone.
fn decode_back(run: &Run) -> (usize, usize) {
    let mut decoder = portos_rtc_receiver::Decoder::new().expect("decoder");
    let mut decoded = 0;
    for r in run.records.iter().filter(|r| r.kind == FrameKind::Context) {
        if let Some(p) = decoder.decode(run.au(r)).expect("decode context") {
            assert_eq!((p.width, p.height), (r.picture.width as usize, r.picture.height as usize));
            decoded += 1;
        }
    }
    let mut inspect_decoded = 0;
    for r in run.records.iter().filter(|r| r.kind == FrameKind::Inspect) {
        let mut d = portos_rtc_receiver::Decoder::new().expect("decoder");
        if let Some(p) = d.decode(run.au(r)).expect("decode inspect") {
            assert_eq!((p.width, p.height), (r.picture.width as usize, r.picture.height as usize));
            inspect_decoded += 1;
        }
    }
    assert!(decoded > 0, "the context stream decodes");
    (decoded, inspect_decoded)
}

fn report(run: &Run, decoded: usize, inspect_decoded: usize) {
    let records = &run.records;
    let ns = |a: MonoTime, b: MonoTime| a.since(b);
    let context = |r: &&Record| r.kind == FrameKind::Context;
    let mut take: Vec<u64> = records.iter().filter(context).map(|r| ns(r.encoded_at, r.taken)).collect();
    let mut fresh: Vec<u64> = records.iter().filter(context).filter(|r| r.fresh).map(|r| ns(r.encoded_at, r.mark_mono)).collect();
    let mut inspect: Vec<u64> = records.iter().filter(|r| r.kind == FrameKind::Inspect).map(|r| ns(r.encoded_at, r.taken)).collect();
    take.sort_unstable();
    fresh.sort_unstable();
    inspect.sort_unstable();
    let contexts = records.iter().filter(context).count();
    let idrs = records.iter().filter(context).filter(|r| r.idr).count();
    let ctx_bytes: usize = records.iter().filter(context).filter(|r| !r.idr).map(|r| r.len).sum();
    let size = |kind| records.iter().find(|r| r.kind == kind).map(|r| format!("{}x{}", r.picture.width, r.picture.height));
    println!("access units: {contexts} context ({idrs} IDR), {} inspect; all carry STIME first", inspect.len());
    println!("pictures: context {:?}, inspect {:?}", size(FrameKind::Context), size(FrameKind::Inspect));
    println!("decoded: {decoded}/{contexts} context, {inspect_decoded}/{} inspect", inspect.len());
    println!("fresh pictures from capture: {}/{contexts}", fresh.len());
    let ahead: Vec<u64> = records.iter().filter(|r| r.fresh && r.source > r.taken).map(|r| r.source.since(r.taken)).collect();
    println!(
        "capture frame time ahead of taking (then clamped): {}/{} frames, max {:.2} ms",
        ahead.len(),
        records.len(),
        ahead.iter().max().map_or(0.0, |&v| v as f64 / 1e6)
    );
    println!(
        "context take->encoded ms: p50 {:.2} p95 {:.2} max {:.2}",
        percentile(&take, 50),
        percentile(&take, 95),
        percentile(&take, 100)
    );
    println!("context marked->encoded ms (fresh only): p50 {:.2} p95 {:.2}", percentile(&fresh, 50), percentile(&fresh, 95));
    println!("inspect take->encoded ms: {:?}", inspect.iter().map(|&v| format!("{:.2}", v as f64 / 1e6)).collect::<Vec<_>>());
    println!("mean context P-frame bytes: {}", ctx_bytes / (contexts - idrs).max(1));
    let per = run.steady_allocations as f64 / run.steady_steps.max(1) as f64;
    println!("Rust heap allocations on the steady path: {} in {} steps ({per:.2}/step)", run.steady_allocations, run.steady_steps);
    assert_eq!(inspect_decoded, inspect.len(), "every inspect frame decodes alone");
}
