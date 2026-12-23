//! G2, wire Task 24b: the session's audio edge against the fake Skydive server on loopback.
//!
//! - Up: 50 packets a second, sequence numbers contiguous, RTP times 960 apart and on the session
//!   clock, from a WAV replay and from a (fake) microphone.
//! - Down: what the fake server sends is decoded and played, the same tone at the same level.
//! - Every thread ends with the session (the audio thread and the device threads), and the log
//!   carries no secret (I13).
//!
//! The tests take turns (one lock): each checks that no session thread outlives it.
#![cfg(any(windows, target_os = "macos", target_os = "linux"))]
#![allow(
    clippy::unwrap_used,
    clippy::expect_used,
    clippy::panic,
    clippy::cast_precision_loss,
    clippy::cast_possible_truncation,
    clippy::cast_sign_loss
)]

use std::io::Write;
use std::sync::mpsc::{SyncSender, sync_channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant};

use portos_skydive::worker::CallStatus;
use portos_skydive_audio::fake::{FakeDevices, Flow, microphone_lane_within, speaker_lane_within};
use portos_skydive_audio::{
    AudioCounters, AudioDown, AudioError, AudioUp, DeviceState, FRAME, PlayTap, RATE, StartWait, WavEnd, WavSource,
};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::wire::types::TextSource;
use portos_skydive_session::edge::audio::{AudioLanes, AudioStart, AudioStats, SourceAudio, rtp_at};
use portos_skydive_session::session::{Session, SessionHandle, unjoined_threads};
use portos_skydive_transport::transport::LinkStats;
use portos_testkit::skydive::{AudioSeen, FAKE_SECRETS, FakeSkydive, Script};
use tracing_subscriber::util::SubscriberInitExt;

#[path = "../../portos-skydive-session/tests/call/mod.rs"]
mod call;
use call::LIMIT;

/// 25 ms at 48 kHz: 11 whole cycles of 440 Hz.
const TONE_PIECE: usize = 1200;

/// One test at a time: each counts the session threads left over.
static TURN: Mutex<()> = Mutex::new(());

#[derive(Clone, Default)]
struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

/// The log, through the worker's own filter at `info`, for the whole binary.
fn log() -> &'static Capture {
    static LOG: OnceLock<Capture> = OnceLock::new();
    LOG.get_or_init(|| {
        let capture = Capture::default();
        let writer = capture.clone();
        let spec = portos_skydive_transport::log::spec_from(None, Some("info".into()));
        portos_skydive_transport::log::subscriber(&spec, move || writer.clone()).try_init().unwrap();
        capture
    })
}

fn turn() -> MutexGuard<'static, ()> {
    let _ = log();
    TURN.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// A WAV replay up; down, a tap the test plays from (it is handed back once the lanes open).
struct Replay {
    pcm: Vec<f32>,
    tap: SyncSender<PlayTap>,
}

impl AudioStart for Replay {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, _wait: &StartWait) -> Result<AudioLanes, AudioError> {
        let up = AudioUp::new(Box::new(WavSource::new(self.pcm, WavEnd::Silence, true)), counters.clone())?;
        let (down, tap) = AudioDown::with_tap(counters)?;
        self.tap.try_send(tap).unwrap();
        Ok(AudioLanes { up, down: Some(down) })
    }
}

/// The fake system's microphone and speaker.
struct Devices(Arc<FakeDevices>);

impl AudioStart for Devices {
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioLanes, AudioError> {
        Ok(AudioLanes {
            down: Some(speaker_lane_within(&self.0, counters.clone(), wait)?),
            up: microphone_lane_within(&self.0, counters, wait)?,
        })
    }
}

/// `seconds` of a sine at `hz`, amplitude `amp`, 48 kHz.
fn tone(hz: f32, amp: f32, seconds: f32) -> Vec<f32> {
    let n = (seconds * RATE as f32) as usize;
    (0..n).map(|i| amp * (std::f32::consts::TAU * hz * i as f32 / RATE as f32).sin()).collect()
}

fn rms(x: &[f32]) -> f32 {
    (x.iter().map(|v| v * v).sum::<f32>() / x.len().max(1) as f32).sqrt()
}

/// The strength of `hz` in `x` (48 kHz): the Goertzel magnitude, normalised so a sine of amplitude
/// `a` gives about `a`.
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

/// Every packet of `pcm` as the up lane encodes it: what the fake server sends down.
fn encode(pcm: Vec<f32>) -> Vec<Vec<u8>> {
    let mut up = AudioUp::new(Box::new(WavSource::new(pcm, WavEnd::Stop, false)), Arc::default()).unwrap();
    let mut packets = Vec::new();
    up.poll(&mut |p| {
        packets.push(p.opus.to_vec());
        true
    })
    .unwrap();
    packets
}

/// A fake speaker on a tap: takes what is due by the clock, as a device would.
struct Speaker {
    tap: PlayTap,
    start: Instant,
    pulled: usize,
    played: Vec<f32>,
    /// The longest the speaker went without pulling (the test thread stalled).
    late: Duration,
    last: Option<Instant>,
}

impl Speaker {
    fn new(tap: PlayTap) -> Self {
        Self { tap, start: Instant::now(), pulled: 0, played: Vec::new(), late: Duration::ZERO, last: None }
    }

    fn play(&mut self) {
        let now = Instant::now();
        if let Some(last) = self.last.replace(now) {
            self.late = self.late.max(now.saturating_duration_since(last));
        }
        let due = (self.start.elapsed().as_secs_f64() * f64::from(RATE)) as usize;
        if due > self.pulled {
            self.played.extend(self.tap.pull(due - self.pulled));
            self.pulled = due;
        }
    }
}

fn audio(session: &SessionHandle) -> AudioStats {
    session.status().audio.expect("the session has audio")
}

fn microphone_attribute(session: &SessionHandle) -> serde_json::Value {
    let status = session.status();
    assert_eq!(status.phase, Phase::Open);
    CallStatus { call_state: "open", session: Some(status) }.attributes().attributes().remove("microphone").unwrap()
}

/// Polls `done` until it holds; panics with `what` after [`LIMIT`].
fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + LIMIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(2)); // a poll interval inside a deadline loop
    }
}

fn start(fake: &FakeSkydive, audio: Box<dyn AudioStart>) -> (SessionHandle, Instant) {
    let mut deps = call::deps(&fake.endpoint()).0;
    deps.audio = Some(audio);
    let before = Instant::now();
    let session = Session::start(deps).unwrap();
    wait_until("the session to open", || {
        let s = session.status();
        assert!(!s.ended, "the session ended before it opened: {s:?}");
        s.phase == Phase::Open
    });
    (session, before)
}

/// The up lane's packets at the fake server, from the first one: two seconds' worth (and more).
fn two_seconds_up(fake: &FakeSkydive) -> Vec<AudioSeen> {
    let mut seen = Vec::new();
    wait_until("two seconds of audio at the server", || {
        seen = fake.audio();
        seen.last().zip(seen.first()).is_some_and(|(last, first)| last.at.saturating_sub(first.at) >= Duration::from_secs(2))
    });
    seen
}

/// The gaps in what reached the server ([`assert_accounted`]): none lost on the way, and frames
/// the RTP time steps over only as many as the up lane counted dropped.
#[derive(Debug, Default)]
struct Gaps {
    /// Sequence numbers the server never saw: packets the link numbered and sent that did not
    /// arrive (the RTP time moves with them).
    lost: u64,
    /// Frames the RTP time stepped over with no sequence gap: packets the up lane made and the
    /// link never took (`dropped_up`).
    dropped: u64,
}

/// Walks the packets: sequence numbers only go up, and the RTP time moves by one frame per
/// sequence number plus whole frames for packets the link never took. `swap`: the one step that
/// spans a microphone swap (RTP time moves by the wall time the microphone was gone), left out.
fn gaps(seen: &[AudioSeen], swap: Option<usize>) -> Gaps {
    let mut g = Gaps::default();
    for (i, w) in seen.windows(2).enumerate() {
        let (seq, step) = (w[1].seq - w[0].seq, w[1].rtp_time - w[0].rtp_time);
        assert!(seq >= 1 && w[1].len > 0, "sequence numbers go up: {w:?}");
        if swap == Some(i) {
            continue;
        }
        assert!(step % FRAME as u64 == 0 && step / FRAME as u64 >= seq, "RTP time moves by a frame per number, or more: {w:?}");
        g.lost += seq - 1;
        g.dropped += step / FRAME as u64 - seq;
    }
    g
}

/// No packet is lost on the way up (the link sent what the server got, and the socket refused
/// none); frames the RTP time steps over are counted by the up lane (`dropped_up`).
fn assert_accounted(gaps: &Gaps, end: &AudioStats, link: &LinkStats, fake: &FakeSkydive) {
    let received = fake.seen().audio_packets;
    let in_transit = link.audio_packets_sent.saturating_sub(received);
    println!(
        "gaps: {gaps:?}; link sent {} and the server got {received}; dropped_up {}; datagrams the socket refused {}",
        link.audio_packets_sent, end.counts.dropped_up, link.datagrams_send_failed
    );
    assert_eq!(link.datagrams_send_failed, 0, "the socket refused no datagram");
    // None lost on the way up: the fake server reads without a timeout (see `Peer::receive`). The
    // link counts a packet sent when str0m takes it; the last few it took as the call stopped may
    // never go out before the close, and only those.
    assert_eq!(gaps.lost, 0, "sequence numbers missing at the server");
    assert!(in_transit <= STOP_TAIL, "{in_transit} packets sent up never reached the server");
    assert!(gaps.dropped <= end.counts.dropped_up, "{} frames skipped, {} dropped_up", gaps.dropped, end.counts.dropped_up);
}

/// Of the packets the fake server sends down, at most this many may be lost on the way: none, as
/// the link reads its socket with no timeout (W7b; on Windows a read that times out can lose a
/// datagram that arrives at that moment). Each is counted ([`assert_down_accounted`]).
const DOWN_LOSS: u64 = 0;
/// Packets the link took as the call stopped that may not go out before the close.
const STOP_TAIL: u64 = 3;
/// Frames one play-queue resync drops: from just over 250 ms (12 000 samples, plus a packet) down
/// to 60 ms (2 880).
const ONE_RESYNC: u64 = ((12_000 + FRAME - 2_880) / FRAME + 1) as u64;
/// Nothing more decoded for this long: no packet is still on its way.
const SETTLED: Duration = Duration::from_millis(300);

/// Waits until the down lane has decoded all `sent` packets, or all but [`DOWN_LOSS`] with nothing
/// more coming for [`SETTLED`]; and `also` holds.
fn wait_for_down(session: &SessionHandle, sent: u64, mut also: impl FnMut() -> bool) {
    let (mut last, mut since) = (0, Instant::now());
    wait_until("the server's audio to be played", || {
        let decoded = audio(session).counts.decoded;
        if decoded != last {
            (last, since) = (decoded, Instant::now());
        }
        let settled = decoded + DOWN_LOSS >= sent && since.elapsed() >= SETTLED;
        also() && (decoded >= sent || settled)
    });
}

/// Every packet the link received reached the down lane (or was counted as dropped there), and the
/// ones the server sent that never arrived are few: `sent` minus the link's count.
fn assert_down_accounted(sent: u64, end: &AudioStats, link: &LinkStats) {
    let lost = sent.saturating_sub(link.audio_packets_received);
    println!("down: the server sent {sent}, the link got {}, {lost} lost on the way", link.audio_packets_received);
    assert_eq!(link.audio_packets_received, end.counts.received + end.inbox_dropped, "{end:?}");
    assert_eq!(lost, 0, "{lost} of {sent} packets lost on the way down, none allowed");
}

/// 50 a second, RTP 960 apart per packet and following arrival time; its gaps, to account for.
fn assert_fifty_a_second(seen: &[AudioSeen]) -> Gaps {
    let g = gaps(seen, None);
    let first = &seen[0];
    let in_two_seconds = seen.iter().filter(|p| p.at.saturating_sub(first.at) < Duration::from_secs(2)).count();
    let last = seen.last().unwrap();
    let span = (last.rtp_time - first.rtp_time) as f64 / f64::from(RATE);
    let arrived = last.at.saturating_sub(first.at).as_secs_f64();
    println!("{in_two_seconds} packets in the first 2 s; RTP span {span:.3} s over {arrived:.3} s of arrivals");
    assert!((97..=103).contains(&in_two_seconds), "{in_two_seconds} packets in 2 s");
    assert!((span - arrived).abs() < 0.06, "RTP time follows capture time: {span:.3} s of RTP in {arrived:.3} s");
    g
}

/// RTP time 0 is the session clock's origin: the first packet was stamped after DTLS came up and
/// before the test saw it.
fn assert_on_the_session_clock(session: &SessionHandle, first: &AudioSeen, before: Instant, seen_by: Instant) {
    let dtls = session.status().timings.dtls_connected.expect("DTLS is up");
    let stamped_ms = first.rtp_time as f64 * 1000.0 / f64::from(RATE);
    let latest_ms = seen_by.duration_since(before).as_secs_f64() * 1000.0;
    println!("first packet stamped {stamped_ms:.1} ms into the session; DTLS at {} ms", dtls.as_millis());
    assert!(stamped_ms >= dtls.as_secs_f64() * 1000.0 - 25.0 && stamped_ms <= latest_ms, "{stamped_ms:.1} ms");
}

/// Stops the session; its threads are gone and the log said nothing secret.
fn stop(session: SessionHandle) -> (AudioStats, LinkStats) {
    let report = session.stop();
    assert_eq!(report.close_reason, Some(CloseReason::UserStop), "{report:?}");
    let audio = report.audio.expect("the report has audio");
    assert_eq!(unjoined_threads(), 0, "every session thread was joined");
    let output = String::from_utf8_lossy(&log().0.lock().unwrap()).into_owned();
    assert!(output.contains("skydive audio ended: "), "the audio lane's end line");
    for secret in FAKE_SECRETS.into_iter().chain(["Bearer"]) {
        assert!(!output.contains(secret) && !format!("{audio:?}").contains(secret), "a secret leaked");
    }
    (audio, report.link)
}

#[test]
fn the_wav_replay_goes_up_fifty_a_second_and_the_servers_audio_comes_down() {
    let _turn = turn();
    let fake = FakeSkydive::start(Script::input_text());
    let (tap_tx, tap_rx) = sync_channel(1);
    let (session, before) = start(&fake, Box::new(Replay { pcm: tone(300.0, 0.3, 4.0), tap: tap_tx }));
    let mut speaker = Speaker::new(tap_rx.recv_timeout(LIMIT).unwrap());
    let seen = two_seconds_up(&fake);
    assert_on_the_session_clock(&session, &seen[0], before, Instant::now());
    let gaps = assert_fifty_a_second(&seen);
    let s = audio(&session);
    assert!(s.opened && !s.failed && !s.up_stopped, "{s:?}");
    assert_eq!((s.microphone, s.speaker), (None, None), "a WAV replay and a tap: no devices");
    assert!(s.up_level > 0.15, "the tone's level (0.21): {}", s.up_level);

    // Down: one second of a 440 Hz tone from the server, played in real time.
    let sent = tone(440.0, 0.3, 1.0);
    let packets = encode(sent.clone());
    assert_eq!(packets.len(), 50);
    fake.send_audio(packets);
    wait_for_down(&session, 50, || {
        speaker.play();
        speaker.tap.queued() == 0
    });
    let s = audio(&session);
    println!("{:?}, {} behind", s.counts, s.inbox_dropped);
    assert_eq!((s.counts.decoded, s.inbox_dropped), (s.counts.received, 0));
    // The play queue skips ahead (a resync, `dropped_down`) when more than 250 ms is queued: on a
    // loaded machine a stall of the speaker (this thread) or the decoder that long does it once.
    // More than one resync's worth is a down-lane bug.
    println!("dropped down {} frames; the speaker was late by up to {:?}", s.counts.dropped_down, speaker.late);
    assert!(s.counts.dropped_down <= ONE_RESYNC, "dropped {} frames down, more than one resync", s.counts.dropped_down);
    assert_eq!(fake.seen().audio_sent, 50);
    // In 25 ms pieces (11 cycles of 440 Hz): a piece the fake speaker pulled while the packets
    // were late (an underrun, on a loaded machine) is silent and left out; the rest is the tone.
    let pieces: Vec<&[f32]> = speaker.played.as_chunks::<TONE_PIECE>().0.iter().map(|p| &p[..]).filter(|p| rms(p) > 0.15).collect();
    let level = pieces.iter().map(|p| rms(p)).sum::<f32>() / pieces.len() as f32;
    let pitch = pieces.iter().map(|p| strength(p, 440.0)).sum::<f32>() / pieces.len() as f32;
    println!(
        "{} tone pieces: rms {level:.3} (sent {:.3}), 440 Hz at {pitch:.3}; underruns {}; down level {:.3}",
        pieces.len(),
        rms(&sent),
        s.counts.underruns,
        s.down_level
    );
    // Few underruns (0 on an idle machine, up to 4 seen under a parallel release build), so the
    // silent pieces left out are few too: the filter cannot hide drift.
    assert!(s.counts.underruns <= 6, "the speaker starved {} times", s.counts.underruns);
    assert!(pieces.len() >= 30, "most of the second played as the tone: {} of 40 pieces", pieces.len());
    assert!((level - rms(&sent)).abs() < 0.03, "level {level}");
    assert!((pitch - 0.3).abs() < 0.05, "440 Hz strength {pitch}");
    assert!(s.down_level_updates > 0, "the down level was published");
    let (end, link) = stop(session);
    assert!(end.counts.sent >= seen.len() as u64, "{end:?}");
    assert_accounted(&gaps, &end, &link, &fake);
    assert_down_accounted(50, &end, &link);
}

/// 20 ms of a 440 Hz tone at 16 kHz.
fn block_16k() -> Vec<i16> {
    (0..320).map(|i| (9_000.0 * (std::f32::consts::TAU * 440.0 * i as f32 / 16_000.0).sin()) as i16).collect()
}

/// A host pushing 20 ms blocks at the audio's own pace (by the clock from `from`, catching up
/// after a late wake-up) until `done`; returns the blocks pushed.
fn push_paced(pusher: &portos_skydive_audio::Pusher, from: Instant, mut done: impl FnMut() -> bool) -> u64 {
    let (block, deadline) = (block_16k(), Instant::now() + LIMIT);
    let mut pushed = 0u64;
    while !done() {
        assert!(Instant::now() < deadline, "timed out pushing audio");
        while u128::from(pushed) * 20 < from.elapsed().as_millis() {
            pusher.push(&block);
            pushed += 1;
        }
        std::thread::sleep(Duration::from_millis(2)); // the host's own pace: a look at its clock
    }
    pushed
}

/// The host does nothing until `until` (its own pause, by its clock).
fn host_pause(until: Instant) {
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(2)); // the host's own pace: a look at its clock
    }
}

/// Skydive part 2, 5.2: the host pushes samples and the call only listens. They go up like a
/// microphone's; what the server sends down is thrown away (no down lane, no speaker).
#[test]
fn pushed_samples_go_up_and_nothing_comes_down() {
    let _turn = turn();
    let fake = FakeSkydive::start(Script::input_text());
    let (pusher, source) = portos_skydive_audio::pushed(16_000);
    let (session, _) = start(&fake, Box::new(SourceAudio(Box::new(source))));
    let pushed = push_paced(&pusher, Instant::now(), || fake.audio().len() >= 25);
    let s = audio(&session);
    assert!(s.opened && !s.failed && !s.up_stopped, "{s:?}");
    assert_eq!((s.microphone, s.speaker), (None, None), "pushed samples, no down lane: no devices");
    assert!(s.up_level > 0.1, "the tone's level: {}", s.up_level);
    let seen = fake.audio();
    assert!(seen.windows(2).all(|w| w[1].seq == w[0].seq + 1 && w[1].rtp_time > w[0].rtp_time), "{seen:?}");

    fake.send_audio(encode(tone(440.0, 0.3, 0.2)));
    wait_until("the server's 10 packets at the audio thread", || audio(&session).unheard == 10);
    let (end, link) = stop(session);
    assert_eq!(pusher.dropped(), 0, "the lane kept up with {pushed} blocks");
    assert_eq!(link.audio_packets_received, 10, "{link:?}");
    assert_eq!((end.counts.received, end.counts.decoded, end.counts.rendered), (0, 0, 0), "nothing played: {end:?}");
    assert_eq!((end.unheard, end.inbox_dropped), (10, 0), "all 10 thrown away, none behind: {end:?}");
}

/// A host that starts late and pauses keeps the stream on the session clock: the RTP time of what
/// it pushes after a pause (or after starting late) is where that audio was captured, not run on
/// from before.
#[test]
fn a_late_start_and_a_pause_keep_pushed_audio_on_the_session_clock() {
    let _turn = turn();
    let fake = FakeSkydive::start(Script::input_text());
    let (pusher, source) = portos_skydive_audio::pushed(16_000);
    let mut deps = call::deps(&fake.endpoint()).0;
    deps.audio = Some(Box::new(SourceAudio(Box::new(source))));
    // The session clock's origin is between these two.
    let before = Instant::now();
    let session = Session::start(deps).unwrap();
    let started = Instant::now();
    wait_until("the session to open", || {
        let s = session.status();
        assert!(!s.ended, "the session ended before it opened: {s:?}");
        s.phase == Phase::Open
    });

    // The host starts 300 ms after the call opened, pushes until 25 packets are in, pauses
    // 200 ms, then pushes until 25 more are in.
    host_pause(Instant::now() + Duration::from_millis(300));
    let first_push = Instant::now();
    push_paced(&pusher, first_push, || fake.audio().len() >= 25);
    let paused = Instant::now();
    host_pause(paused + Duration::from_millis(200));
    let resumed = Instant::now();
    push_paced(&pusher, resumed, || fake.audio().len() >= 50);
    let seen = fake.audio();
    let (end, _) = stop(session);
    assert_eq!(pusher.dropped(), 0, "{end:?}");

    // The first packet is stamped when its audio was pushed, not when the call connected: the
    // host's first block was pushed `first_push` and read within a tick, so its first sample is
    // about 20 ms before that, on a clock whose origin is between `before` and `started`.
    let ms = |rtp: u64| rtp as f64 * 1000.0 / f64::from(RATE);
    let stamped = ms(seen[0].rtp_time);
    let (low, high) = (first_push.duration_since(started), first_push.duration_since(before));
    let (low, high) = (low.as_secs_f64() * 1000.0 - 30.0, high.as_secs_f64() * 1000.0 + 10.0);
    println!("first packet stamped {stamped:.1} ms; expected {low:.1} to {high:.1} ms");
    assert!((low..=high).contains(&stamped), "stamped {stamped:.1} ms, not in {low:.1}..{high:.1}");

    // A jump the length of the pause (a busy machine may add a short one of its own).
    let steps: Vec<u64> = seen.windows(2).map(|w| w[1].rtp_time - w[0].rtp_time).collect();
    let jumps: Vec<f64> = steps.iter().filter(|&&s| s != FRAME as u64).map(|&s| ms(s)).collect();
    let pause = resumed.duration_since(paused).as_secs_f64() * 1000.0;
    println!("RTP steps other than 20 ms: {jumps:?}; the host paused {pause:.1} ms");
    assert!(jumps.iter().any(|j| (j - 20.0 - pause).abs() < 40.0), "no jump for the {pause:.1} ms pause: {steps:?}");
    // And the whole stream follows arrival time: RTP span against wall span, from the tenth
    // packet (the first ones were held while the source told the late start from a backlog).
    let (first, last) = (&seen[10], &seen[seen.len() - 1]);
    let span = ms(last.rtp_time - first.rtp_time);
    let arrived = last.at.saturating_sub(first.at).as_secs_f64() * 1000.0;
    println!("RTP span {span:.1} ms over {arrived:.1} ms of arrivals");
    assert!((span - arrived).abs() < 60.0, "RTP time follows capture time: {span:.1} ms of RTP in {arrived:.1} ms");
}

#[test]
fn the_microphone_goes_up_fifty_a_second_and_the_speaker_plays() {
    let _turn = turn();
    let devices = FakeDevices::new();
    devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
    devices.plug(Flow::Render, "speaker-a", "Fake Speaker A");
    let fake = FakeSkydive::start(Script::input_text());
    let (session, before) = start(&fake, Box::new(Devices(devices.clone())));
    let seen = two_seconds_up(&fake);
    assert_on_the_session_clock(&session, &seen[0], before, Instant::now());
    let gaps = assert_fifty_a_second(&seen);
    wait_until("both devices live", || {
        let s = audio(&session);
        (s.microphone, s.speaker) == (Some(DeviceState::Live), Some(DeviceState::Live))
    });
    fake.send_audio(encode(tone(440.0, 0.3, 0.5)));
    wait_for_down(&session, 25, || audio(&session).counts.rendered >= 20);
    let s = audio(&session);
    assert_eq!((s.counts.decoded, s.counts.dropped_no_device), (s.counts.received, 0), "{s:?}");
    let (end, link) = stop(session);
    assert_accounted(&gaps, &end, &link, &fake);
    assert_down_accounted(25, &end, &link);
    assert_eq!(devices.running(), 0, "no device thread outlives the session");
}

#[test]
fn an_unplugged_microphone_is_lost_then_live_and_the_stream_moves_on_in_time() {
    let _turn = turn();
    let devices = FakeDevices::new();
    devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
    devices.plug(Flow::Render, "speaker-a", "Fake Speaker A");
    let fake = FakeSkydive::start(Script::input_text());
    let (session, _) = start(&fake, Box::new(Devices(devices.clone())));
    wait_until("packets at the server", || fake.audio().len() >= 10);
    assert_eq!(microphone_attribute(&session), "live");
    let logged = log().0.lock().unwrap().len();

    // Hold the replacement in Reopening (reported as lost) until the test has seen the
    // notice. With no replacement, a delayed observer could see Absent instead.
    devices.unplug(Flow::Capture);
    wait_until("the first microphone to be gone", || microphone_attribute(&session) == "absent");
    devices.stall(Flow::Capture, true);
    devices.plug(Flow::Capture, "mic-b", "Fake Mic B");
    wait_until("the replacement to start opening", || audio(&session).microphone == Some(DeviceState::Reopening));
    assert_eq!(microphone_attribute(&session), "lost");
    let sent_while_gone = fake.audio().len();
    let gone = Instant::now();
    session.say("typing while unplugged".into(), TextSource::Typed).unwrap();
    wait_until("the server to take the text", || fake.received().iter().any(|m| m["text"] == "typing while unplugged"));
    wait_until("a gap of 300 ms", || gone.elapsed() >= Duration::from_millis(300));
    devices.stall(Flow::Capture, false);
    wait_until("the new microphone live", || audio(&session).microphone == Some(DeviceState::Live));
    assert_eq!(microphone_attribute(&session), "live");
    wait_until("packets after the swap", || fake.audio().len() >= sent_while_gone + 20);

    let seen = fake.audio();
    // The swap: the one step over 200 ms of RTP time (a packet lost or dropped steps a frame or two).
    let long = |w: &[AudioSeen]| w[1].rtp_time - w[0].rtp_time > u64::from(RATE) / 5;
    let swaps: Vec<usize> = seen.windows(2).enumerate().filter(|(_, w)| long(w)).map(|(i, _)| i).collect();
    // Nothing went up while the microphone was gone, and the RTP time moved by the time it was gone.
    assert_eq!(swaps.len(), 1, "one gap: {swaps:?}");
    let w = &seen[swaps[0]..swaps[0] + 2];
    assert_eq!(w[1].seq, w[0].seq + 1, "nothing was sent while the microphone was gone: {w:?}");
    let gaps = gaps(&seen, Some(swaps[0]));
    let (step, arrived) = (w[1].rtp_time - w[0].rtp_time, w[1].at.saturating_sub(w[0].at));
    let rtp_ms = step as f64 * 1000.0 / f64::from(RATE);
    let gap_ms = arrived.as_secs_f64() * 1000.0;
    println!("the gap: {rtp_ms:.0} ms of RTP time over {gap_ms:.0} ms between arrivals");
    assert!(rtp_ms >= 300.0 && (rtp_ms - gap_ms).abs() < 60.0, "RTP {rtp_ms:.0} ms over a {gap_ms:.0} ms gap");

    let output = String::from_utf8_lossy(&log().0.lock().unwrap()[logged..]).into_owned();
    let lost = output.find("the microphone is Lost").expect("the loss was logged");
    let live = output.rfind("the microphone is Live").expect("the new microphone was logged");
    assert!(lost < live, "Lost, then Live");
    assert!(!output.contains("mic-b") && !output.contains("Fake Mic"), "no device id or name in the log");
    let (end, link) = stop(session);
    assert_accounted(&gaps, &end, &link, &fake);
    wait_until("no device thread left", || devices.running() == 0);
}

#[test]
fn rtp_time_counts_samples_from_the_session_clocks_origin() {
    use portos_skydive_core::time::MonoTime;
    use portos_skydive_session::clock::SessionClock;
    let clock = SessionClock::sample();
    let at = |ms: u64| MonoTime(clock.core.mono0.0 + ms * 1_000_000);
    assert_eq!(rtp_at(&clock, at(0)), 0);
    assert_eq!(rtp_at(&clock, at(20)), 960);
    assert_eq!(rtp_at(&clock, at(1000)), 48_000);
    assert_eq!(rtp_at(&clock, MonoTime(0)), 0, "never before the origin");
}
