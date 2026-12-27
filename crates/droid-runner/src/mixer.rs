//! What the model hears: several sources (the robot's microphone, the owner's microphone, the
//! sounds we play) summed into one 48 kHz mono stream, 20 ms a block, into the call's
//! [`skydive::AudioIn`] (design 5.2).
//!
//! Each source has its own queue, gain, mute and, optionally, a level gate. Every 20 ms the mixer
//! takes one block from each source that has samples, sums them, runs the sum through a soft
//! limiter and hands the block on. A tick where no source has anything hands on nothing: the
//! model hears a pause, never made-up silence.
//!
//! **Limiter:** below 3/4 of full scale a sample passes unchanged; above, it bends smoothly
//! (`tanh`) towards full scale and never reaches it, so two loud sources never wrap or clip.
//!
//! **Gate:** a gated source passes a block only when its peak reaches the gate's level, and for
//! [`GATE_HOLD`] after, so the end of a word is not cut off; otherwise the block is silent. It
//! keeps motor noise away from the model's turn-taking (design 5.2: about 4000 of 32767).
//!
//! **Queues:** a live source keeps at most [`LIVE_BACKLOG`]; past that the oldest samples go, so a
//! source whose clock runs a little fast never builds up delay. A source made with
//! [`Mixer::source_with_backlog`] can queue a whole sound at once and is played out in real time.
//! Less than a block waits for the rest, so a source's audio is never split by made-up silence;
//! only when a tick found it short and nothing more came by the next does the short end go out,
//! filled with silence.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};

use crate::robot::{RobotError, Speaker};

/// Samples a second, in and out.
pub const RATE: u32 = 48_000;
/// Samples in one block: 20 ms.
pub const BLOCK: usize = RATE as usize / 50;
/// One block's length.
pub const BLOCK_TIME: Duration = Duration::from_millis(20);
/// The most a live source queues: 100 ms.
pub const LIVE_BACKLOG: Duration = Duration::from_millis(100);
/// How long a gate stays open after the last block that reached its level.
pub const GATE_HOLD: Duration = Duration::from_millis(200);
/// Where the limiter starts to bend, as a fraction of full scale.
const KNEE: f32 = 0.75;
const FULL_SCALE: f32 = 32_768.0;
/// The mixer catches up at most this far behind before it starts its clock again.
const MAX_LATE: Duration = Duration::from_millis(100);

/// Blocks in `d`, at least one.
fn blocks_in(d: Duration) -> u32 {
    u32::try_from(d.as_millis() / BLOCK_TIME.as_millis()).unwrap_or(u32::MAX).max(1)
}

/// Samples in `d`.
fn samples_in(d: Duration) -> usize {
    usize::try_from(d.as_millis() * u128::from(RATE) / 1000).unwrap_or(usize::MAX)
}

/// The soft limiter: unchanged up to [`KNEE`], then bent towards full scale (`x` and the result
/// in full-scale units).
fn limit(x: f32) -> f32 {
    let a = x.abs();
    if a <= KNEE {
        return x;
    }
    let room = 1.0 - KNEE;
    (KNEE + room * ((a - KNEE) / room).tanh()).copysign(x)
}

struct Source {
    name: String,
    queue: Mutex<VecDeque<i16>>,
    backlog: usize,
    /// The gain's `f32` bits.
    gain: AtomicU32,
    mute: AtomicBool,
    /// The gate's level; 0 is no gate.
    gate: AtomicU32,
    /// Blocks the gate stays open for.
    open_for: AtomicU32,
    pushed: AtomicU64,
    dropped: AtomicU64,
    gated: AtomicU64,
    /// Samples came since the last tick that found less than a block (a whole block taken does
    /// not clear it, so what is left of a big push still waits one tick for more).
    fresh: AtomicBool,
}

impl Source {
    fn queue(&self) -> std::sync::MutexGuard<'_, VecDeque<i16>> {
        self.queue.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Takes this source's next block into `acc` (summed, gain and gate applied). False when it
    /// had nothing, is muted, or has less than a block and more may come (it waits for the rest).
    fn take(&self, acc: &mut [f32]) -> bool {
        let mut block = [0_i16; BLOCK];
        let n = {
            let mut q = self.queue();
            let n = match q.len() {
                len if len >= BLOCK => BLOCK,
                // A short block that is still coming: carried over to the next tick.
                _ if self.fresh.swap(false, Ordering::Relaxed) => 0,
                // Nothing came since the last short tick: the short end goes out now.
                len => len,
            };
            for (d, s) in block.iter_mut().zip(q.drain(..n)) {
                *d = s;
            }
            n
        };
        if n == 0 || self.mute.load(Ordering::Relaxed) {
            return false;
        }
        let level = self.gate.load(Ordering::Relaxed);
        if level > 0 {
            let peak = block[..n].iter().map(|s| u32::from(s.unsigned_abs())).max().unwrap_or(0);
            if peak >= level {
                self.open_for.store(blocks_in(GATE_HOLD), Ordering::Relaxed);
            } else if self.open_for.load(Ordering::Relaxed) > 0 {
                self.open_for.fetch_sub(1, Ordering::Relaxed);
            } else {
                self.gated.fetch_add(n as u64, Ordering::Relaxed);
                return true;
            }
        }
        let gain = f32::from_bits(self.gain.load(Ordering::Relaxed));
        for (a, &s) in acc.iter_mut().zip(&block[..n]) {
            *a += f32::from(s) / FULL_SCALE * gain;
        }
        true
    }
}

/// One source of a [`Mixer`]. Clones push into the same source.
#[derive(Clone)]
pub struct SourceHandle(Arc<Source>);

impl SourceHandle {
    /// Queues 48 kHz mono samples, as they come.
    pub fn push(&self, samples: &[i16]) {
        let s = &self.0;
        let mut q = s.queue();
        q.extend(samples);
        s.fresh.store(true, Ordering::Relaxed);
        let over = q.len().saturating_sub(s.backlog);
        if over > 0 {
            q.drain(..over);
            s.dropped.fetch_add(over as u64, Ordering::Relaxed);
        }
        s.pushed.fetch_add(samples.len() as u64, Ordering::Relaxed);
    }

    /// Multiplies this source (1.0 is as it comes).
    pub fn set_gain(&self, gain: f32) {
        self.0.gain.store(gain.max(0.0).to_bits(), Ordering::Relaxed);
    }

    /// A muted source is taken and thrown away.
    pub fn set_mute(&self, mute: bool) {
        self.0.mute.store(mute, Ordering::Relaxed);
    }

    /// Passes only blocks whose peak reaches `level` (of 32767), and [`GATE_HOLD`] after; 0 is no
    /// gate.
    pub fn set_gate(&self, level: i16) {
        self.0.gate.store(u32::from(level.unsigned_abs()), Ordering::Relaxed);
    }

    #[must_use]
    pub fn name(&self) -> &str {
        &self.0.name
    }
}

/// Where mixed blocks go.
type Sink = Box<dyn FnMut(&[i16]) + Send>;

struct Inner {
    sources: Mutex<Vec<Arc<Source>>>,
    sink: Mutex<Sink>,
    stop: AtomicBool,
    blocks: AtomicU64,
}

/// The mixer. Dropping it stops its thread.
pub struct Mixer {
    inner: Arc<Inner>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl Mixer {
    /// A mixer handing each block to `sink`. Nothing is mixed until [`Mixer::start`] (or
    /// [`Mixer::mix_block`]).
    pub fn new(sink: impl FnMut(&[i16]) + Send + 'static) -> Mixer {
        Mixer {
            inner: Arc::new(Inner {
                sources: Mutex::new(Vec::new()),
                sink: Mutex::new(Box::new(sink)),
                stop: AtomicBool::new(false),
                blocks: AtomicU64::new(0),
            }),
            thread: Mutex::new(None),
        }
    }

    /// A mixer feeding the call's audio input (made with `skydive::audio_in(RATE)`).
    #[must_use]
    pub fn into_audio_in(audio: skydive::AudioIn) -> Mixer {
        Mixer::new(move |block| audio.push(block))
    }

    /// A live source named `name` (at most [`LIVE_BACKLOG`] queued).
    #[must_use]
    pub fn source(&self, name: &str) -> SourceHandle {
        self.source_with_backlog(name, LIVE_BACKLOG)
    }

    /// A source that may queue up to `backlog` (a whole sound pushed at once).
    #[must_use]
    pub fn source_with_backlog(&self, name: &str, backlog: Duration) -> SourceHandle {
        let source = Arc::new(Source {
            name: name.to_owned(),
            queue: Mutex::new(VecDeque::new()),
            backlog: samples_in(backlog).max(BLOCK),
            gain: AtomicU32::new(1.0_f32.to_bits()),
            mute: AtomicBool::new(false),
            gate: AtomicU32::new(0),
            open_for: AtomicU32::new(0),
            pushed: AtomicU64::new(0),
            dropped: AtomicU64::new(0),
            gated: AtomicU64::new(0),
            fresh: AtomicBool::new(false),
        });
        self.inner.sources.lock().unwrap_or_else(PoisonError::into_inner).push(Arc::clone(&source));
        SourceHandle(source)
    }

    /// Mixes one block now and hands it on. False when no source had anything (nothing handed on).
    pub fn mix_block(&self) -> bool {
        mix_block(&self.inner)
    }

    /// Blocks handed on so far.
    #[must_use]
    pub fn blocks(&self) -> u64 {
        self.inner.blocks.load(Ordering::Relaxed)
    }

    /// Per source: samples pushed, dropped (queue full) and gated, for the timeline.
    #[must_use]
    pub fn stats(&self) -> Value {
        let sources = self.inner.sources.lock().unwrap_or_else(PoisonError::into_inner);
        let per: serde_json::Map<String, Value> = sources
            .iter()
            .map(|s| {
                let v = json!({
                    "pushed": s.pushed.load(Ordering::Relaxed),
                    "dropped": s.dropped.load(Ordering::Relaxed),
                    "gated": s.gated.load(Ordering::Relaxed),
                });
                (s.name.clone(), v)
            })
            .collect();
        json!({ "blocks": self.blocks(), "sources": per })
    }

    /// Starts the thread (`skydive-mixer`) that mixes a block every 20 ms. Twice is fine, and so is
    /// starting again after [`Mixer::stop`].
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn start(&self) -> std::io::Result<()> {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        if thread.is_some() {
            return Ok(());
        }
        self.inner.stop.store(false, Ordering::Release);
        let inner = Arc::clone(&self.inner);
        *thread = Some(std::thread::Builder::new().name("skydive-mixer".into()).spawn(move || {
            let mut next = Instant::now();
            while !inner.stop.load(Ordering::Acquire) {
                mix_block(&inner);
                // Block pacing (not a wait for state).
                next += BLOCK_TIME;
                let now = Instant::now();
                if next + MAX_LATE < now {
                    next = now;
                }
                if next > now {
                    std::thread::sleep(next - now);
                }
            }
        })?);
        Ok(())
    }

    /// Stops and joins the thread. Twice is fine.
    pub fn stop(&self) {
        let mut thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner);
        self.inner.stop.store(true, Ordering::Release);
        let thread = thread.take();
        if let Some(t) = thread
            && t.join().is_err()
        {
            tracing::error!("the mixer thread panicked");
        }
    }
}

impl Drop for Mixer {
    fn drop(&mut self) {
        self.stop();
    }
}

fn mix_block(inner: &Inner) -> bool {
    let sources: Vec<Arc<Source>> = inner.sources.lock().unwrap_or_else(PoisonError::into_inner).clone();
    let mut acc = [0.0_f32; BLOCK];
    let mut any = false;
    for s in &sources {
        any |= s.take(&mut acc);
    }
    if !any {
        return false;
    }
    let mut out = [0_i16; BLOCK];
    for (o, &a) in out.iter_mut().zip(&acc) {
        // In range by the limiter: |limit(a)| < 1.
        #[allow(clippy::cast_possible_truncation)]
        let s = (limit(a) * FULL_SCALE).round().clamp(-32_767.0, 32_767.0) as i16;
        *o = s;
    }
    (inner.sink.lock().unwrap_or_else(PoisonError::into_inner))(&out);
    inner.blocks.fetch_add(1, Ordering::Relaxed);
    true
}

/// A speaker whose sounds the model also hears (`--hear ours`): what plays is queued into a
/// mixer source as well.
pub struct HeardSpeaker {
    inner: Arc<dyn Speaker>,
    source: SourceHandle,
}

impl HeardSpeaker {
    /// `source` should hold a whole sound: [`Mixer::source_with_backlog`] with a long backlog.
    #[must_use]
    pub fn new(inner: Arc<dyn Speaker>, source: SourceHandle) -> HeardSpeaker {
        HeardSpeaker { inner, source }
    }
}

impl Speaker for HeardSpeaker {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.inner.play(pcm)?;
        self.source.push(pcm);
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::TAU;

    use droid_devices::{Line, SOUND_FRAME};

    use super::*;

    /// A mixer whose blocks land in the returned list.
    fn mixer() -> (Mixer, Arc<Mutex<Vec<Vec<i16>>>>) {
        let out = Arc::new(Mutex::new(Vec::new()));
        let sink = Arc::clone(&out);
        (Mixer::new(move |b| sink.lock().unwrap_or_else(PoisonError::into_inner).push(b.to_vec())), out)
    }

    fn taken(out: &Arc<Mutex<Vec<Vec<i16>>>>) -> Vec<Vec<i16>> {
        std::mem::take(&mut *out.lock().unwrap_or_else(PoisonError::into_inner))
    }

    /// `n` samples of a sine at `fraction` of full scale.
    fn sine(fraction: f64, hz: f64, n: usize) -> Vec<i16> {
        // In range: |fraction| <= 1; a test block's index is far below 2^52.
        #[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)]
        (0..n).map(|i| (fraction * 32_767.0 * (TAU * hz * i as f64 / f64::from(RATE)).sin()).round() as i16).collect()
    }

    fn peak(b: &[i16]) -> i32 {
        b.iter().map(|&s| i32::from(s).abs()).max().unwrap_or(0)
    }

    #[test]
    fn two_sources_sum_and_limit() {
        let (m, out) = mixer();
        let (a, b) = (m.source("robot"), m.source("owner"));
        // Quiet sources sum as they are.
        a.push(&[1000; BLOCK]);
        b.push(&[2000; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 3000));
        // A 0.9-full sine plus another in phase: louder than one, never at or past full scale.
        a.push(&sine(0.9, 440.0, BLOCK));
        b.push(&sine(0.9, 440.0, BLOCK));
        assert!(m.mix_block());
        let block = taken(&out).remove(0);
        assert!(peak(&block) < 32_767, "peak {}", peak(&block));
        assert!(peak(&block) > 31_000, "the sum is louder than one source: {}", peak(&block));
        // Even far past full scale, nothing wraps round.
        for _ in 0..4 {
            m.source("loud").push(&[32_767; BLOCK]);
        }
        a.push(&[-32_768; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s > 32_000), "near full scale, not wrapped");
    }

    #[test]
    fn mute_and_gain() {
        let (m, out) = mixer();
        let (a, b) = (m.source("robot"), m.source("owner"));
        a.set_gain(0.5);
        a.push(&[4000; BLOCK]);
        b.push(&[1000; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 3000), "half of 4000 plus 1000");
        b.set_mute(true);
        a.push(&[4000; BLOCK]);
        b.push(&[1000; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 2000), "the muted source is left out");
        // Only a muted source has anything: nothing is handed on.
        b.push(&[1000; BLOCK]);
        assert!(!m.mix_block());
        assert_eq!(taken(&out).len(), 0);
        b.set_mute(false);
        b.push(&[1000; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 1000), "unmuted: what was thrown away stays gone");
    }

    #[test]
    fn gate_passes_only_above_the_level() {
        let (m, out) = mixer();
        let robot = m.source("robot");
        robot.set_gate(4000);
        // Motor noise under the level: a silent block (the source is live, so time goes on).
        robot.push(&sine(3000.0 / 32_767.0, 200.0, BLOCK));
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 0), "under the level is silent");
        // A voice over the level passes.
        let loud = sine(8000.0 / 32_767.0, 300.0, BLOCK);
        robot.push(&loud);
        assert!(m.mix_block());
        assert_eq!(taken(&out)[0], loud);
        // The gate holds open for GATE_HOLD after, then shuts.
        let quiet = sine(3000.0 / 32_767.0, 200.0, BLOCK);
        for _ in 0..blocks_in(GATE_HOLD) {
            robot.push(&quiet);
            assert!(m.mix_block());
            assert_eq!(taken(&out)[0], quiet, "held open");
        }
        robot.push(&quiet);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 0), "shut again");
        // Another source is not gated.
        let owner = m.source("owner");
        owner.push(&quiet);
        assert!(m.mix_block());
        assert_eq!(taken(&out)[0], quiet);
        // Level 0 is no gate.
        robot.set_gate(0);
        robot.push(&quiet);
        assert!(m.mix_block());
        assert_eq!(taken(&out)[0], quiet);
    }

    #[test]
    fn blocks_are_20_ms() {
        assert_eq!(BLOCK, 960);
        let (m, out) = mixer();
        let ours = m.source_with_backlog("ours", Duration::from_secs(12));
        // 2.5 blocks: two whole and a short last one, which waits one tick for more and then goes
        // out filled with silence.
        ours.push(&[500; 2400]);
        assert!(m.mix_block() && m.mix_block());
        assert!(!m.mix_block(), "the short end waits a tick");
        assert!(m.mix_block());
        assert!(!m.mix_block(), "nothing left: nothing handed on");
        let blocks = taken(&out);
        assert!(blocks.iter().all(|b| b.len() == BLOCK));
        assert!(blocks[2][..480].iter().all(|&s| s == 500) && blocks[2][480..].iter().all(|&s| s == 0));

        // A live source keeps at most LIVE_BACKLOG; the oldest goes.
        let (live_mixer, live_out) = mixer();
        let live = live_mixer.source("robot");
        let mut samples = vec![1; BLOCK];
        samples.extend(vec![2; samples_in(LIVE_BACKLOG)]);
        live.push(&samples);
        assert!(live_mixer.mix_block());
        assert!(taken(&live_out)[0].iter().all(|&s| s == 2), "the oldest block was dropped");

        // Running, the thread hands on one block every 20 ms.
        ours.push(&vec![700; BLOCK * 10]);
        let started = Instant::now();
        m.start().unwrap_or_else(|e| unreachable!("mixer thread: {e}"));
        let deadline = started + Duration::from_secs(10);
        while m.blocks() < 3 + 10 {
            assert!(Instant::now() < deadline, "timed out waiting for blocks");
            std::thread::sleep(Duration::from_millis(5));
        }
        let elapsed = started.elapsed();
        m.stop();
        m.stop();
        let blocks = taken(&out);
        assert_eq!(blocks.len(), 10, "every block once, then nothing");
        assert!(blocks.iter().all(|b| b.len() == BLOCK && b.iter().all(|&s| s == 700)));
        assert!(elapsed >= BLOCK_TIME * 8, "paced: {elapsed:?} for ten blocks");
    }

    #[test]
    fn a_short_block_waits_for_the_rest_instead_of_silence_mid_stream() {
        let (m, out) = mixer();
        let owner = m.source("owner");
        // Half a block now, the other half by the next tick: one whole block, no silence inside.
        owner.push(&[300; BLOCK / 2]);
        assert!(!m.mix_block(), "half a block waits");
        owner.push(&[400; BLOCK / 2]);
        assert!(m.mix_block());
        let block = taken(&out).remove(0);
        assert!(block[..BLOCK / 2].iter().all(|&s| s == 300) && block[BLOCK / 2..].iter().all(|&s| s == 400));
        // 1.5 blocks: one now, the rest carried over and joined by what comes next.
        owner.push(&[1; BLOCK + BLOCK / 2]);
        assert!(m.mix_block());
        owner.push(&[2; BLOCK / 2]);
        assert!(m.mix_block());
        let blocks = taken(&out);
        assert!(blocks[1][..BLOCK / 2].iter().all(|&s| s == 1) && blocks[1][BLOCK / 2..].iter().all(|&s| s == 2));
        // 1.5 blocks, two ticks, then the rest: the second tick waits, so the remainder is joined
        // by the next push and not filled with silence.
        owner.push(&[3; BLOCK + BLOCK / 2]);
        assert!(m.mix_block(), "a whole block");
        assert!(!m.mix_block(), "the half block left waits, though the tick before took a whole one");
        owner.push(&[4; BLOCK / 2]);
        assert!(m.mix_block());
        let blocks = taken(&out);
        assert_eq!(blocks.len(), 2);
        assert!(blocks[1][..BLOCK / 2].iter().all(|&s| s == 3) && blocks[1][BLOCK / 2..].iter().all(|&s| s == 4), "no silence inside");
        // While a source waits, another one is still mixed.
        owner.push(&[5; BLOCK / 2]);
        let robot = m.source("robot");
        robot.push(&[7; BLOCK]);
        assert!(m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 7), "the owner's half block waits; the robot's goes");
        // Nothing more came: the short end goes out, filled with silence.
        assert!(m.mix_block());
        let end = taken(&out).remove(0);
        assert!(end[..BLOCK / 2].iter().all(|&s| s == 5) && end[BLOCK / 2..].iter().all(|&s| s == 0));
    }

    #[test]
    fn the_mixer_starts_again_after_stop() {
        let (m, out) = mixer();
        let ours = m.source_with_backlog("ours", Duration::from_secs(2));
        let wait_for = |n: u64| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while m.blocks() < n {
                assert!(Instant::now() < deadline, "timed out waiting for {n} blocks");
                std::thread::sleep(Duration::from_millis(5));
            }
        };
        ours.push(&vec![10; BLOCK * 2]);
        m.start().unwrap_or_else(|e| unreachable!("{e}"));
        wait_for(2);
        m.stop();
        ours.push(&vec![20; BLOCK * 2]);
        m.start().unwrap_or_else(|e| unreachable!("{e}"));
        wait_for(4);
        m.stop();
        let blocks = taken(&out);
        assert_eq!(blocks.len(), 4);
        assert!(blocks[2..].iter().all(|b| b.iter().all(|&s| s == 20)), "mixed again after the restart");
    }

    #[test]
    fn the_limiter_is_transparent_below_the_knee_and_never_reaches_full_scale() {
        assert!((limit(0.5) - 0.5).abs() < f32::EPSILON);
        assert!((limit(-0.75) + 0.75).abs() < f32::EPSILON);
        assert!(limit(1.8) < 1.0 && limit(1.8) > 0.99);
        assert!(limit(-1.8) > -1.0);
        let mut last = 0.0;
        for i in 0..400 {
            let y = limit(f32::from(u16::try_from(i).unwrap_or(0)) / 100.0);
            assert!(y >= last, "rising");
            last = y;
        }
    }

    struct CountingSpeaker(AtomicU64);

    impl Speaker for CountingSpeaker {
        fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
            if self.0.fetch_add(1, Ordering::SeqCst) > 0 {
                return Err(RobotError::SoundBusy);
            }
            assert_ne!(pcm.len(), 0);
            Ok(())
        }
    }

    #[test]
    fn a_heard_speaker_queues_what_plays_and_not_what_is_refused() {
        let (m, out) = mixer();
        let speaker =
            HeardSpeaker::new(Arc::new(CountingSpeaker(AtomicU64::new(0))), m.source_with_backlog("ours", Duration::from_secs(12)));
        assert!(speaker.play(&[900; BLOCK]).is_ok());
        assert!(speaker.play(&[100; BLOCK]).is_err());
        assert!(m.mix_block());
        assert!(!m.mix_block());
        assert!(taken(&out)[0].iter().all(|&s| s == 900));
    }

    /// A speaker that takes sound frame by frame and never a whole one.
    #[derive(Default)]
    struct Streaming(AtomicU64);

    impl Line for Streaming {
        fn connected(&self) -> bool {
            true
        }
        fn send(&self, _: &[i16; SOUND_FRAME]) -> bool {
            self.0.fetch_add(1, Ordering::SeqCst);
            true
        }
        fn sent(&self) -> u64 {
            self.0.load(Ordering::SeqCst)
        }
    }

    impl Speaker for Streaming {
        fn line(&self) -> Option<&dyn Line> {
            Some(self)
        }
        fn play(&self, _: &[i16]) -> Result<(), RobotError> {
            Err(RobotError::SoundBusy)
        }
    }

    #[test]
    fn a_heard_desk_queues_a_sound_once() {
        let (m, out) = mixer();
        let desk = droid_sound::Desk::new(Arc::new(Streaming::default()));
        let speaker = HeardSpeaker::new(Arc::new(desk), m.source_with_backlog("ours", Duration::from_secs(12)));
        assert!(speaker.play(&vec![900; 200 * BLOCK]).is_ok());
        assert!(speaker.play(&[100; BLOCK]).is_err());
        for _ in 0..200 {
            assert!(m.mix_block());
        }
        assert!(!m.mix_block());
        assert!(taken(&out).iter().flatten().all(|&s| s == 900));
    }
}
