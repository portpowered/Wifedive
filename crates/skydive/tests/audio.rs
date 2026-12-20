//! R4: what the host pushes into [`skydive::audio_in`] reaches the model as the call's audio
//! (Opus on the call's audio track), here the fake Skydive server on loopback. The model has no
//! voice: nothing comes back down.

// The up lane and its Opus coder are built on these systems only.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]
#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::cast_possible_truncation, clippy::cast_precision_loss)]

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use portos_testkit::skydive::{FakeSkydive, Script};
use skydive::{Button, Config, Credentials, Frame, InputError, InputSink, Key, Size};

const LIMIT: Duration = Duration::from_secs(30);
/// The host's microphone rate: the mixer's sources come at their own rates.
const RATE: u32 = 16_000;
/// 20 ms at [`RATE`].
const BLOCK: usize = 320;
/// Bigger than any Opus packet of silence from the up lane's encoder (32 kbps with in-band FEC:
/// about 21 bytes), smaller than 20 ms of a half-scale tone (70 to 120 bytes).
const LOUD: usize = 50;

struct Nothing;

impl InputSink for Nothing {
    fn pointer(&mut self, _: u32, _: u32) -> Result<(), InputError> {
        Ok(())
    }
    fn button(&mut self, _: Button, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }
    fn key(&mut self, _: Key, _: bool) -> Result<(), InputError> {
        Ok(())
    }
    fn text(&mut self, _: &str) -> Result<(), InputError> {
        Ok(())
    }
}

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
    }
}

/// 20 ms of a 440 Hz sine at half scale, from sample `at` on.
fn tone(at: usize) -> Vec<i16> {
    (at..at + BLOCK).map(|i| (16_000.0 * (std::f32::consts::TAU * 440.0 * i as f32 / RATE as f32).sin()) as i16).collect()
}

/// Draws a still picture every 20 ms until told to stop.
fn painter(frames: skydive::Frames, drawing: Arc<AtomicBool>) -> thread::JoinHandle<()> {
    thread::spawn(move || {
        let px: Vec<u8> = [40, 80, 160, 255].iter().copied().cycle().take(640 * 360 * 4).collect();
        while drawing.load(Ordering::Acquire) {
            frames.push(Frame::Rgba { width: 640, height: 360, stride: 640 * 4, pixels: &px });
            thread::sleep(Duration::from_millis(20)); // the host's own drawing pace
        }
    })
}

#[test]
fn pushed_samples_reach_the_fake_server_as_audio() {
    let fake = FakeSkydive::start(Script::press_a());
    let (surface, frames) = skydive::surface(Size::new(640, 360));
    let drawing = Arc::new(AtomicBool::new(true));
    let painter = painter(frames, drawing.clone());
    let (mic, samples) = skydive::audio_in(RATE);
    let config = Config::builder()
        .surface(surface)
        .input(Nothing)
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(LIMIT)
        .audio_in(samples)
        .build()
        .unwrap();
    let call = skydive::start(config).unwrap();

    // The host pushes 20 ms blocks at its own pace, as a mixer does, until the server has heard a
    // second of loud audio.
    let mut blocks = 0usize;
    let deadline = Instant::now() + LIMIT;
    let mut at = 0;
    while fake.audio().iter().filter(|p| p.len > LOUD).count() < 50 {
        assert!(Instant::now() < deadline, "timed out waiting for loud audio at the server: {:?}", fake.audio());
        mic.push(&tone(at));
        at += BLOCK;
        blocks += 1;
        thread::sleep(Duration::from_millis(20)); // the host's own pace: one block every 20 ms
    }

    let audio = fake.audio();
    let rtp: Vec<u64> = audio.iter().map(|p| p.rtp_time).collect();
    assert!(rtp.windows(2).all(|w| w[1] > w[0]), "RTP time goes up: {rtp:?}");
    assert!(audio.windows(2).all(|w| w[1].seq == w[0].seq + 1), "sequence numbers are contiguous");
    // 16 kHz in, 48 kHz out: no more packets than the time pushed (a packet is 20 ms either way).
    assert!(audio.len() <= blocks, "{} packets from {blocks} pushed blocks", audio.len());

    let status = call.status();
    assert!(status.open && !status.ended, "{status:?}");
    let report = call.end();
    assert_eq!(report.reason.as_deref(), Some("user_stop"), "{report:?}");
    drawing.store(false, Ordering::Release);
    painter.join().unwrap();
}

#[test]
fn nothing_pushed_sends_no_audio() {
    let fake = FakeSkydive::start(Script::press_a());
    let (surface, frames) = skydive::surface(Size::new(640, 360));
    let drawing = Arc::new(AtomicBool::new(true));
    let painter = painter(frames, drawing.clone());
    let (_mic, samples) = skydive::audio_in(RATE);
    let config = Config::builder()
        .surface(surface)
        .input(Nothing)
        .credentials(Credentials::Fake)
        .endpoint(fake.endpoint())
        .loopback()
        .connect_timeout(LIMIT)
        .audio_in(samples)
        .build()
        .unwrap();
    let call = skydive::start(config).unwrap();
    // Silence would read as a quiet user: a host that pushes nothing sends nothing.
    wait_until("pictures at the server", || fake.video_frames().len() > 10);
    assert_eq!(fake.audio().len(), 0, "{:?}", fake.audio());
    drop(call.end());
    drawing.store(false, Ordering::Release);
    painter.join().unwrap();
}
