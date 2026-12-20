//! G2 checks of both audio lanes with no server and no device: the up lane
//! replays a WAV file in real time and must send 50 packets a second with
//! contiguous numbers and RTP times 960 apart; the down lane must play what
//! a fake server sends it, with every stage counted.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_skydive_audio::resample::ToMono48k;
use portos_skydive_audio::source::noise_bursts;
use portos_skydive_audio::{AudioCounters, AudioDown, AudioError, AudioUp, FRAME, PcmSource, Pushed, RATE, WavEnd, WavSource, wav};

/// The worker's loop tick: how often the test polls the lane.
const TICK: Duration = Duration::from_millis(5);

/// `seconds` of a sine at `hz`, amplitude `amp`, at `rate`.
fn tone(hz: f32, amp: f32, seconds: f32, rate: u32) -> Vec<f32> {
    let n = (seconds * rate as f32) as usize;
    (0..n).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / rate as f32).sin()).collect()
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// The strength of `hz` in `x` (48 kHz): the Goertzel magnitude, normalised
/// so a sine of amplitude `a` gives about `a`.
fn strength(x: &[f32], hz: f32) -> f32 {
    let w = std::f32::consts::TAU * hz / RATE as f32;
    let coeff = 2.0 * w.cos();
    let (mut s1, mut s2) = (0.0f32, 0.0f32);
    for &v in x {
        let s0 = v + coeff * s1 - s2;
        s2 = s1;
        s1 = s0;
    }
    (s1 * s1 + s2 * s2 - coeff * s1 * s2).max(0.0).sqrt() * 2.0 / x.len() as f32
}

/// Every packet of `pcm` (48 kHz mono) as the up lane encodes it.
fn encode_all(pcm: Vec<f32>) -> Vec<Vec<u8>> {
    let source = WavSource::new(pcm, WavEnd::Stop, false);
    let mut up = AudioUp::new(Box::new(source), Arc::new(AudioCounters::default())).unwrap();
    let mut packets = Vec::new();
    up.poll(&mut |p| {
        packets.push(p.opus.to_vec());
        true
    })
    .unwrap();
    packets
}

#[test]
fn the_wav_source_sends_fifty_packets_a_second_numbered_and_960_apart() {
    // A 16 kHz file: the source resamples it to 48 kHz.
    let file = wav::write_mono16(16_000, &tone(300.0, 0.3, 1.0, 16_000));
    let source = WavSource::from_wav(&file, WavEnd::Silence, true).unwrap();
    let counters = Arc::new(AudioCounters::default());
    let mut up = AudioUp::new(Box::new(source), counters.clone()).unwrap();
    let mut packets = Vec::new();
    let window = Duration::from_secs(2);
    // The replay's clock starts inside the first poll: between `start` and
    // `first_done`.
    let start = Instant::now();
    let mut first_done = None;
    // Polled every tick until the window is over; the last poll is bracketed
    // by `before` and `after`.
    let (before, after) = loop {
        let before = start.elapsed();
        up.poll(&mut |p| {
            packets.push((p.frame_index, p.rtp_time, p.opus.len()));
            true
        })
        .unwrap();
        let after = start.elapsed();
        first_done.get_or_insert(after);
        if before >= window {
            break (before, after);
        }
        std::thread::sleep(TICK);
    };
    let first_done = first_done.unwrap();
    // Whole frames due when the last poll read: at least by `before` from
    // the latest clock start, at most by `after` from the earliest.
    let least = ((before.saturating_sub(first_done)).as_secs_f64() * 50.0).floor() as usize;
    let most = (after.as_secs_f64() * 50.0).floor() as usize;
    println!("{} packets in {:.3}..{:.3} s (allowed {least}..={most})", packets.len(), before.as_secs_f64(), after.as_secs_f64());
    assert!((least..=most).contains(&packets.len()), "{} packets, expected {least}..={most}", packets.len());
    for (i, &(frame_index, rtp_time, len)) in packets.iter().enumerate() {
        assert_eq!(frame_index, i as u64, "contiguous frame indices");
        assert_eq!(rtp_time, i as u64 * 960, "RTP time +960 a packet");
        assert!(len > 0);
    }
    // One second of tone, then silence: the file ran out and packets kept coming.
    assert!(packets.len() > 60);
    let c = counters.snapshot();
    let n = packets.len() as u64;
    assert_eq!((c.captured, c.encoded, c.sent, c.dropped_up), (n, n, n, 0));
    assert_eq!((c.received, c.decoded, c.rendered, c.underruns), (0, 0, 0, 0), "the down lane saw nothing");
}

/// A device at 44.1 kHz stereo, as WASAPI hands it over: in chunks of
/// uneven size, each converted to 48 kHz mono as the microphone does.
struct UnevenDevice {
    interleaved: Vec<f32>,
    at: usize,
    chunks: std::iter::Cycle<std::vec::IntoIter<usize>>,
    convert: ToMono48k,
}

impl PcmSource for UnevenDevice {
    fn read(&mut self, out: &mut Vec<f32>) -> Result<(), AudioError> {
        let frames = self.chunks.next().unwrap_or(0);
        let end = (self.at + frames * 2).min(self.interleaved.len());
        self.convert.push(&self.interleaved[self.at..end], out);
        self.at = end;
        Ok(())
    }
}

#[test]
fn a_44_1_khz_stereo_device_in_uneven_chunks_gives_48_khz_packets_in_order() {
    // Two seconds of a 1 kHz tone, left and right alike.
    let mono = tone(1000.0, 0.3, 2.0, 44_100);
    let interleaved: Vec<f32> = mono.iter().flat_map(|&x| [x, x]).collect();
    let chunks = vec![441, 7, 1000, 1, 4410, 333, 96, 2205, 13];
    let source = UnevenDevice { interleaved, at: 0, chunks: chunks.into_iter().cycle(), convert: ToMono48k::new(44_100, 2) };
    let counters = Arc::new(AudioCounters::default());
    let mut up = AudioUp::new(Box::new(source), counters.clone()).unwrap();
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
    let (mut indices, mut times, mut decoded) = (Vec::new(), Vec::new(), Vec::new());
    let mut pcm = vec![0.0f32; 5760];
    for _ in 0..400 {
        up.poll(&mut |p| {
            indices.push(p.frame_index);
            times.push(p.rtp_time);
            let n = decoder.decode_float(p.opus, &mut pcm, false).unwrap();
            decoded.extend_from_slice(&pcm[..n]);
            true
        })
        .unwrap();
    }
    // 88 200 samples at 44.1 kHz are 96 000 at 48 kHz: 100 frames, give or
    // take the resampler's one-sample delay.
    assert!((99..=100).contains(&indices.len()), "{} packets", indices.len());
    assert!(indices.iter().enumerate().all(|(i, &f)| f == i as u64), "contiguous frame indices");
    assert!(times.iter().enumerate().all(|(i, &t)| t == i as u64 * 960), "RTP time +960 a packet");
    // The tone is still 1 kHz at 48 kHz: the rate was converted, not just relabelled.
    let body = &decoded[10 * FRAME..90 * FRAME];
    let (at_1k, at_918) = (strength(body, 1000.0), strength(body, 918.75));
    println!("1 kHz at {at_1k:.3}, 918.75 Hz (a 44.1 kHz stream played at 48 kHz) at {at_918:.4}");
    assert!((at_1k - 0.3).abs() < 0.05, "1 kHz strength {at_1k}");
    assert!(at_918 < 0.02, "no pitch shift: {at_918}");
    assert_eq!(counters.snapshot().dropped_up, 0);
}

#[test]
fn the_down_lane_plays_what_a_fake_server_sends() {
    let sent = tone(440.0, 0.3, 1.0, RATE);
    // The fake server: the tone as Opus, 20 ms a packet.
    let packets = encode_all(sent.clone());
    assert_eq!(packets.len(), 50);
    let counters = Arc::new(AudioCounters::default());
    let (mut down, speaker) = AudioDown::with_tap(counters.clone()).unwrap();
    // Packets arrive in real-time order; the fake speaker takes 20 ms after each.
    let mut played = Vec::new();
    for packet in &packets {
        assert_eq!(down.push(packet), Pushed::Queued);
        played.extend(speaker.pull(FRAME));
    }
    while speaker.queued() > 0 {
        played.extend(speaker.pull(FRAME));
    }
    let c = counters.snapshot();
    println!("{c:?}");
    assert_eq!((c.received, c.decoded, c.rendered), (50, 50, 50), "every packet decoded and played");
    assert_eq!((c.dropped_down, c.dropped_no_device, c.underruns, c.cleared), (0, 0, 0, 0));
    assert_eq!((c.captured, c.encoded, c.sent), (0, 0, 0), "the up lane saw nothing");
    // What played is the tone: same level, same pitch, nothing else.
    let start = played.iter().position(|v| v.abs() > 0.01).expect("something played");
    let body = &played[start + FRAME..start + 40 * FRAME];
    let (level, pitch) = (rms(body), strength(body, 440.0));
    println!("played rms {level:.3} (sent {:.3}), 440 Hz at {pitch:.3}, 1 kHz at {:.4}", rms(&sent), strength(body, 1000.0));
    assert!((level - rms(&sent)).abs() < 0.03, "level {level}");
    assert!((pitch - 0.3).abs() < 0.05, "440 Hz strength {pitch}");
    assert!(strength(body, 1000.0) < 0.01, "no other tone");
}

#[test]
fn a_clear_stops_the_reply_at_once() {
    let packets = encode_all(noise_bursts(1.0, 1.0, 0.0, 0.1));
    let counters = Arc::new(AudioCounters::default());
    let (mut down, speaker) = AudioDown::with_tap(counters.clone()).unwrap();
    // 200 ms queued: under the 250 ms where the queue skips ahead.
    for packet in &packets[..10] {
        assert_eq!(down.push(packet), Pushed::Queued);
    }
    let _ = speaker.pull(FRAME * 5);
    // Barge-in: what is queued goes, the speaker is silent at once.
    assert_eq!(down.clear(), 100);
    assert!(speaker.pull(FRAME).iter().all(|&v| v == 0.0));
    let c = counters.snapshot();
    assert_eq!((c.decoded, c.rendered, c.cleared, c.dropped_down), (10, 5, 5, 0));
}
