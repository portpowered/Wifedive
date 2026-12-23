//! The lanes on this computer's own devices (Windows).
//!
//! - The microphone sends 50 packets a second, numbered and 960 apart, and
//!   reports its echo cancellation. Opens the default communications
//!   microphone; plays nothing.
//!
//!   ```text
//!   PORTOS_SKYDIVE_AUDIO_DEVICES=1 cargo test -p skydive-sound --test devices -- --ignored --nocapture --test-threads=1
//!   ```
//!
//! - The echo left after cancellation: a known WAV file (noise bursts) plays
//!   through the down lane on the default communications speaker while the
//!   up lane captures, once with a plain capture stream and once with echo
//!   cancellation pointed at that speaker. **Plays sound out loud.** Say
//!   what is plugged in: `headset` (no acoustic path: the echo is only
//!   reported) or `speakers` (the echo without cancellation must stand
//!   12 dB over its floor, so muted speakers or the wrong endpoint fail
//!   loudly, and the cancelled echo must come back near the floor).
//!
//!   ```text
//!   PORTOS_SKYDIVE_AUDIO_ECHO=speakers cargo test -p skydive-sound --test devices -- --ignored --nocapture --test-threads=1
//!   ```
//!
//! - Hot-plug, by hand: 30 s with both lanes on the default communications
//!   devices; unplug the headset and plug it back (or switch the default
//!   device) while it runs. Prints every state change and the counters; both
//!   lanes must end live.
//!
//!   ```text
//!   PORTOS_SKYDIVE_AUDIO_HOTPLUG=1 cargo test -p skydive-sound --test devices hot -- --ignored --nocapture
//!   ```
//!
//! All print levels, counts, states and timings only, never audio.
#![cfg(windows)]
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

use portos_skydive_audio::source::noise_bursts;
use portos_skydive_audio::{AudioCounters, AudioUp, DeviceState, FRAME, RATE, WavEnd, WavSource, wav};
use skydive_sound::{MicConfig, SpeakerConfig};

/// The worker's loop tick: how often the test polls the lanes.
const TICK: Duration = Duration::from_millis(5);

/// With cancellation on, the echo left may be at most this far above the
/// capture noise floor (dB). Good cancellers leave the residual within a few
/// dB of the floor; with a headset there is no acoustic path and the two
/// match. **Provisional:** the first run on the reference machine could not
/// measure an echo (its only microphone, a wireless headset's, captured
/// digital silence; see the task report). The floor with cancellation on is
/// measured after the system's noise suppression and gain control
/// (communications mode), so it can sit lower than the plain stream's.
const ECHO_ABOVE_FLOOR_DB: f32 = 6.0;
/// With speakers, the echo without cancellation must stand at least this far
/// above its floor (dB): proof there was an echo to cancel. Provisional.
const RAW_ECHO_ABOVE_FLOOR_DB: f32 = 12.0;
/// A capture floor below this is digital silence: a microphone muted in
/// hardware or a headset that is off, not a quiet room.
const SILENT_DBFS: f32 = -100.0;

fn gate(var: &str) -> bool {
    let on = std::env::var(var).is_ok_and(|v| v == "1");
    if !on {
        println!("{var} is not 1: skipped");
    }
    on
}

/// What plays the echo test's sound.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Output {
    Headset,
    Speakers,
}

fn echo_gate() -> Option<Output> {
    match std::env::var("PORTOS_SKYDIVE_AUDIO_ECHO").as_deref() {
        Ok("headset") => Some(Output::Headset),
        Ok("speakers") => Some(Output::Speakers),
        Ok(other) => panic!("PORTOS_SKYDIVE_AUDIO_ECHO={other}: say headset or speakers"),
        Err(_) => {
            println!("PORTOS_SKYDIVE_AUDIO_ECHO is not headset or speakers: skipped");
            None
        }
    }
}

fn dbfs(x: &[f32]) -> f32 {
    let rms = (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt();
    20.0 * rms.max(1e-7).log10()
}

#[test]
#[ignore = "opens the microphone: PORTOS_SKYDIVE_AUDIO_DEVICES=1"]
fn the_microphone_sends_fifty_packets_a_second_numbered_and_960_apart() {
    if !gate("PORTOS_SKYDIVE_AUDIO_DEVICES") {
        return;
    }
    let counters = Arc::new(AudioCounters::default());
    let mut up = skydive_sound::microphone(MicConfig::default(), counters.clone()).unwrap();
    println!("{:?}", up.device_status().unwrap());
    println!("{:?}", up.microphone_report().expect("a live microphone"));
    let level = up.level();
    let mut packets: Vec<(u64, u64, Instant)> = Vec::new();
    let deadline = Instant::now() + Duration::from_secs(10);
    // From the first packet (the device's start-up burst aside), two seconds.
    let mut first: Option<Instant> = None;
    while first.is_none_or(|f| f.elapsed() < Duration::from_secs(2)) {
        assert!(Instant::now() < deadline, "the microphone sent nothing");
        up.poll(&mut |p| {
            let now = Instant::now();
            first.get_or_insert(now);
            packets.push((p.frame_index, p.rtp_time, now));
            true
        })
        .unwrap();
        std::thread::sleep(TICK);
    }
    let start = first.unwrap();
    let in_window = packets.iter().filter(|p| p.2.duration_since(start) < Duration::from_secs(2)).count();
    println!(
        "{} packets, {in_window} in the 2 s after the first; level {:.4} after {} updates",
        packets.len(),
        level.get(),
        level.updates()
    );
    println!("{:?}", counters.snapshot());
    for (i, &(frame_index, rtp_time, _)) in packets.iter().enumerate() {
        assert_eq!((frame_index, rtp_time), (i as u64, i as u64 * 960));
    }
    assert!(in_window.abs_diff(100) <= 5, "{in_window} packets in 2 s");
    assert!(level.updates().abs_diff(packets.len() as u32 / 4) <= 1, "one level every 4 packets");
}

/// What one run captured: the up lane's packets decoded back, at 48 kHz.
struct Run {
    captured: Vec<f32>,
    echo: String,
}

/// Plays `signal` through the down lane in real time while the up lane
/// captures, and returns what was captured.
fn play_and_capture(signal: &[f32], cancel: bool) -> Run {
    let counters = Arc::new(AudioCounters::default());
    let mut down = skydive_sound::speaker(SpeakerConfig::default(), counters.clone()).unwrap();
    let config = MicConfig { echo_cancellation: cancel, echo_reference: down.endpoint_id().map(str::to_owned), ..MicConfig::default() };
    let mut up = skydive_sound::microphone(config, counters.clone()).unwrap();
    let echo =
        format!("speaker {:?} {:?}, {:?}", down.endpoint_id(), down.device_status(), up.microphone_report().expect("a live microphone"));
    // The "server": the known file, decoded, as Opus packets.
    let file = wav::write_mono16(RATE, signal);
    let mut server = AudioUp::new(Box::new(WavSource::from_wav(&file, WavEnd::Stop, false).unwrap()), Arc::default()).unwrap();
    let mut packets = Vec::new();
    server
        .poll(&mut |p| {
            packets.push(p.opus.to_vec());
            true
        })
        .unwrap();
    let mut decoder = opus::Decoder::new(RATE, opus::Channels::Mono).unwrap();
    let mut captured = Vec::new();
    let mut pcm = vec![0.0f32; 5760];
    let start = Instant::now();
    let total = Duration::from_secs_f32(signal.len() as f32 / RATE as f32 + 0.5);
    let mut pushed = 0;
    while start.elapsed() < total {
        // The packets due by now, 50 a second.
        let due = ((start.elapsed().as_secs_f64() * 50.0) as usize).min(packets.len());
        for packet in &packets[pushed..due] {
            let _ = down.push(packet);
        }
        pushed = due;
        up.poll(&mut |p| {
            let n = decoder.decode_float(p.opus, &mut pcm, false).unwrap();
            captured.extend_from_slice(&pcm[..n]);
            true
        })
        .unwrap();
        std::thread::sleep(TICK);
    }
    let c = counters.snapshot();
    println!("  counters: {c:?}");
    assert_eq!(c.decoded, packets.len() as u64, "the speaker lane decoded the whole file");
    assert!(c.rendered + 3 >= c.decoded, "the speaker played it: {c:?}");
    Run { captured, echo }
}

#[test]
#[ignore = "plays sound out loud: PORTOS_SKYDIVE_AUDIO_ECHO=headset|speakers"]
fn the_echo_left_after_cancellation_stays_under_the_limit() {
    let Some(output) = echo_gate() else { return };
    // One second of silence (the noise floor), then 5 s of noise bursts
    // (0.4 s on, 0.1 s off) at -20 dBFS.
    let mut signal = vec![0.0; RATE as usize];
    signal.extend(noise_bursts(5.0, 0.4, 0.1, 0.1));
    let window = |x: &[f32], from: f32, to: f32| -> Vec<f32> {
        let at = |s: f32| ((s * RATE as f32) as usize).min(x.len());
        x[at(from)..at(to)].to_vec()
    };
    let mut results = Vec::new();
    for cancel in [false, true] {
        println!("echo cancellation {}:", if cancel { "on" } else { "off" });
        let run = play_and_capture(&signal, cancel);
        println!("  {}", run.echo);
        // The floor before the speaker starts; the echo once the canceller
        // has had 2.5 s to adapt.
        let floor = dbfs(&window(&run.captured, 0.2, 0.9));
        let echo = dbfs(&window(&run.captured, 3.5, 6.0));
        println!(
            "  played {:.1} dBFS, captured {:.2} s, floor {floor:.1} dBFS, echo {echo:.1} dBFS",
            dbfs(&signal[RATE as usize..]),
            run.captured.len() as f32 / RATE as f32
        );
        results.push((floor, echo));
        assert!(run.captured.len() >= 6 * RATE as usize - 10 * FRAME, "captured the whole run");
    }
    let ((raw_floor, raw), (floor, left)) = (results[0], results[1]);
    println!(
        "{output:?}: echo without cancellation {raw:.1} dBFS ({:.1} dB above its floor), with {left:.1} dBFS ({:.1} dB above its floor {floor:.1} dBFS); echo reduction {:.1} dB",
        raw - raw_floor,
        left - floor,
        raw - left
    );
    assert!(
        raw_floor > SILENT_DBFS && floor > SILENT_DBFS,
        "the microphone captured digital silence ({raw_floor:.1} / {floor:.1} dBFS): muted in hardware or switched off; no echo can be measured"
    );
    if output == Output::Speakers {
        assert!(
            raw - raw_floor >= RAW_ECHO_ABOVE_FLOOR_DB,
            "no echo to cancel: without cancellation the speakers came back only {:.1} dB over the floor (< {RAW_ECHO_ABOVE_FLOOR_DB} dB): muted speakers, or the sound went to another endpoint",
            raw - raw_floor
        );
    }
    assert!(left - floor <= ECHO_ABOVE_FLOOR_DB, "echo left {:.1} dB above the floor > {ECHO_ABOVE_FLOOR_DB} dB", left - floor);
}

#[test]
#[ignore = "by hand, unplug and replug a headset while it runs: PORTOS_SKYDIVE_AUDIO_HOTPLUG=1"]
fn hot_plugging_a_headset_during_a_call() {
    if !gate("PORTOS_SKYDIVE_AUDIO_HOTPLUG") {
        return;
    }
    let counters = Arc::new(AudioCounters::default());
    let mut down = skydive_sound::speaker(SpeakerConfig::default(), counters.clone()).unwrap();
    let mut up = skydive_sound::microphone(MicConfig::default(), counters.clone()).unwrap();
    // The "server": noise bursts, looped, 50 packets a second.
    let file = wav::write_mono16(RATE, &noise_bursts(2.0, 0.4, 0.6, 0.05));
    let mut server = AudioUp::new(Box::new(WavSource::from_wav(&file, WavEnd::Loop, true).unwrap()), Arc::default()).unwrap();
    println!("unplug the headset and plug it back in (or switch the default device) in the next 30 s");
    let start = Instant::now();
    let mut last = None;
    let mut gaps = 0;
    while start.elapsed() < Duration::from_secs(30) {
        server
            .poll(&mut |p| {
                let _ = down.push(p.opus);
                true
            })
            .unwrap();
        down.poll();
        up.poll(&mut |p| {
            if let Some((index, time)) = last {
                assert_eq!(p.frame_index, index + 1, "frame indices stay contiguous");
                if p.rtp_time != time + 960 {
                    gaps += 1;
                    println!("{:6.2} s  RTP time moved on {:.0} ms", start.elapsed().as_secs_f32(), (p.rtp_time - time) as f32 / 48.0);
                }
            }
            last = Some((p.frame_index, p.rtp_time));
            true
        })
        .unwrap();
        for (lane, changes) in [("microphone", up.device_changes()), ("speaker", down.device_changes())] {
            for change in changes {
                println!(
                    "{:6.2} s  {lane}: {:?} {:?} {:?}",
                    start.elapsed().as_secs_f32(),
                    change.state,
                    change.name,
                    change.echo_cancellation
                );
            }
        }
        std::thread::sleep(TICK);
    }
    println!("{:?}", counters.snapshot());
    println!("RTP gaps: {gaps}; last errors: microphone {:?}, speaker {:?}", up.last_device_error(), down.last_device_error());
    assert_eq!(up.device_status().unwrap().state, DeviceState::Live, "the microphone ends live");
    assert_eq!(down.device_status().unwrap().state, DeviceState::Live, "the speaker ends live");
}
