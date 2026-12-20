//! The microphones: the robot's, gated, and the owner's, on its way to the mixer.
//!
//! The robot's microphone reaches the agent only while the robot plays nothing, so the agent never
//! hears the droid sounds back through it (echo is the host's job, design 5.6; this is the
//! simplest host answer). [`MicGate`] decides; [`MicPump`] moves the camera session's microphone
//! audio through the gate into a sink: the mixer's `robot` source (`crate::mixer`).
//!
//! The owner's microphone (`--owner-mic`) goes through an [`OwnerFeed`]: everything (`on`), only
//! while the talk key is held (`hold`, [`TalkKey`]) or nothing (`off`).

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive_rtc::AudioChunk;

use crate::mixer::SourceHandle;

/// How long the microphone stays shut after the robot stops playing: the robot's own playout
/// buffer and the room's echo.
pub const DEFAULT_TAIL: Duration = Duration::from_millis(300);
/// How long the pump waits before it looks at its stop flag again.
const POLL: Duration = Duration::from_millis(100);

/// Whether the robot's microphone may reach the agent now.
pub struct MicGate {
    playing: Box<dyn Fn() -> bool + Send + Sync>,
    tail: Duration,
    /// The last time the robot was seen playing.
    last_playing: Mutex<Option<Instant>>,
}

impl MicGate {
    /// A gate shut while `playing()` holds and for `tail` after.
    pub fn new(playing: impl Fn() -> bool + Send + Sync + 'static, tail: Duration) -> MicGate {
        MicGate { playing: Box::new(playing), tail, last_playing: Mutex::new(None) }
    }

    /// Whether audio arriving at `now` passes.
    pub fn admit(&self, now: Instant) -> bool {
        let mut last = self.last_playing.lock().unwrap_or_else(PoisonError::into_inner);
        if (self.playing)() {
            *last = Some(now);
            return false;
        }
        last.is_none_or(|at| now.saturating_duration_since(at) >= self.tail)
    }
}

/// Counters of a [`MicPump`].
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
pub struct MicStats {
    /// Samples handed to the sink.
    pub passed: u64,
    /// Samples dropped because the robot was playing.
    pub gated: u64,
}

/// A thread (`skydive-mic`) that hands the microphone audio the gate admits to a sink. Dropping it
/// stops and joins the thread.
pub struct MicPump {
    stop: Arc<AtomicBool>,
    passed: Arc<AtomicU64>,
    gated: Arc<AtomicU64>,
    thread: Option<JoinHandle<()>>,
}

impl MicPump {
    /// Starts moving `mic` through `gate` into `sink` (48 kHz mono, 20 ms chunks).
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn start(mic: Receiver<AudioChunk>, gate: Arc<MicGate>, mut sink: impl FnMut(&[i16]) + Send + 'static) -> std::io::Result<MicPump> {
        let stop = Arc::new(AtomicBool::new(false));
        let passed = Arc::new(AtomicU64::new(0));
        let gated = Arc::new(AtomicU64::new(0));
        let thread = std::thread::Builder::new().name("skydive-mic".into()).spawn({
            let (stop, passed, gated) = (Arc::clone(&stop), Arc::clone(&passed), Arc::clone(&gated));
            move || {
                while !stop.load(Ordering::Acquire) {
                    match mic.recv_timeout(POLL) {
                        Ok(chunk) => {
                            let n = u64::try_from(chunk.pcm.len()).unwrap_or(0);
                            if gate.admit(Instant::now()) {
                                sink(&chunk.pcm);
                                passed.fetch_add(n, Ordering::Relaxed);
                            } else {
                                gated.fetch_add(n, Ordering::Relaxed);
                            }
                        }
                        Err(RecvTimeoutError::Timeout) => {}
                        Err(RecvTimeoutError::Disconnected) => return,
                    }
                }
            }
        })?;
        Ok(MicPump { stop, passed, gated, thread: Some(thread) })
    }

    #[must_use]
    pub fn stats(&self) -> MicStats {
        MicStats { passed: self.passed.load(Ordering::Relaxed), gated: self.gated.load(Ordering::Relaxed) }
    }

    /// Stops and joins the thread. Twice is fine.
    pub fn stop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::error!("the microphone thread panicked");
        }
    }
}

impl Drop for MicPump {
    fn drop(&mut self) {
        self.stop();
    }
}

/// How the owner's microphone reaches the agent (`--owner-mic`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OwnerMic {
    /// Always.
    On,
    /// Only while the talk key is held: no feedback while the owner hears the robot.
    Hold,
    /// Never: the microphone is not opened.
    Off,
}

/// Push-to-talk: whether the talk key is held now. Clones share one key.
#[derive(Debug, Clone, Default)]
pub struct TalkKey(Arc<AtomicBool>);

impl TalkKey {
    pub fn set(&self, held: bool) {
        self.0.store(held, Ordering::Release);
    }

    #[must_use]
    pub fn held(&self) -> bool {
        self.0.load(Ordering::Acquire)
    }
}

/// The owner's microphone on its way to the mixer.
pub struct OwnerFeed {
    mode: OwnerMic,
    key: TalkKey,
    sink: SourceHandle,
    passed: AtomicU64,
    held_back: AtomicU64,
}

impl OwnerFeed {
    #[must_use]
    pub fn new(mode: OwnerMic, key: TalkKey, sink: SourceHandle) -> OwnerFeed {
        OwnerFeed { mode, key, sink, passed: AtomicU64::new(0), held_back: AtomicU64::new(0) }
    }

    /// Hands a captured block on, or holds it back (`off`, or `hold` with the key up).
    pub fn push(&self, samples: &[i16]) {
        let pass = match self.mode {
            OwnerMic::On => true,
            OwnerMic::Hold => self.key.held(),
            OwnerMic::Off => false,
        };
        let n = samples.len() as u64;
        if pass {
            self.sink.push(samples);
            self.passed.fetch_add(n, Ordering::Relaxed);
        } else {
            self.held_back.fetch_add(n, Ordering::Relaxed);
        }
    }

    /// Samples handed on, and held back.
    #[must_use]
    pub fn counts(&self) -> (u64, u64) {
        (self.passed.load(Ordering::Relaxed), self.held_back.load(Ordering::Relaxed))
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;

    fn switch() -> (Arc<AtomicBool>, impl Fn() -> bool + Send + Sync + 'static) {
        let on = Arc::new(AtomicBool::new(false));
        let read = Arc::clone(&on);
        (on, move || read.load(Ordering::SeqCst))
    }

    #[test]
    fn hold_sends_only_while_the_key_is_held() {
        use crate::mixer::{BLOCK, Mixer};
        let blocks = Arc::new(Mutex::new(Vec::<Vec<i16>>::new()));
        let sink = Arc::clone(&blocks);
        let mixer = Mixer::new(move |b| sink.lock().unwrap_or_else(PoisonError::into_inner).push(b.to_vec()));
        let key = TalkKey::default();
        let feed = OwnerFeed::new(OwnerMic::Hold, key.clone(), mixer.source("owner"));
        let heard = |mixer: &Mixer| {
            let any = mixer.mix_block();
            let got = blocks.lock().unwrap_or_else(PoisonError::into_inner).pop();
            assert_eq!(any, got.is_some());
            got
        };

        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), None, "key up: nothing reaches the mixer");
        key.set(true);
        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), Some(vec![1200; BLOCK]), "key held: the owner is heard");
        key.set(false);
        feed.push(&[1200; BLOCK]);
        assert_eq!(heard(&mixer), None, "released: nothing again");
        assert_eq!(feed.counts(), (960, 1920));

        // `on` always passes; `off` never does.
        let on = OwnerFeed::new(OwnerMic::On, key.clone(), mixer.source("on"));
        on.push(&[5; BLOCK]);
        assert_eq!(heard(&mixer), Some(vec![5; BLOCK]));
        key.set(true);
        let off = OwnerFeed::new(OwnerMic::Off, key, mixer.source("off"));
        off.push(&[5; BLOCK]);
        assert_eq!(heard(&mixer), None);
    }

    #[test]
    fn the_gate_shuts_while_playing_and_for_the_tail_after() {
        let (playing, f) = switch();
        let gate = MicGate::new(f, Duration::from_millis(300));
        let t0 = Instant::now();
        assert!(gate.admit(t0), "open before anything plays");
        playing.store(true, Ordering::SeqCst);
        assert!(!gate.admit(t0 + Duration::from_millis(10)));
        assert!(!gate.admit(t0 + Duration::from_millis(500)));
        playing.store(false, Ordering::SeqCst);
        assert!(!gate.admit(t0 + Duration::from_millis(700)), "still in the tail");
        assert!(gate.admit(t0 + Duration::from_millis(800)), "open once the tail has passed");
    }

    #[test]
    fn the_pump_passes_audio_only_while_nothing_plays() {
        let (playing, f) = switch();
        let gate = Arc::new(MicGate::new(f, Duration::ZERO));
        let (tx, rx) = sync_channel(16);
        let heard = Arc::new(AtomicU64::new(0));
        let sink_heard = Arc::clone(&heard);
        let mut pump = MicPump::start(rx, gate, move |pcm| {
            sink_heard.fetch_add(u64::try_from(pcm.len()).unwrap_or(0), Ordering::SeqCst);
        })
        .unwrap();
        let chunk = || AudioChunk { pcm: vec![100; 960], received: Instant::now() };
        let until = |what: &str, done: &dyn Fn() -> bool| {
            let deadline = Instant::now() + Duration::from_secs(10);
            while !done() {
                assert!(Instant::now() < deadline, "timed out waiting for {what}");
                std::thread::sleep(Duration::from_millis(5));
            }
        };

        tx.send(chunk()).unwrap();
        until("the first chunk to pass", &|| pump.stats().passed == 960);
        playing.store(true, Ordering::SeqCst);
        tx.send(chunk()).unwrap();
        until("the second chunk to be gated", &|| pump.stats().gated == 960);
        playing.store(false, Ordering::SeqCst);
        tx.send(chunk()).unwrap();
        until("the third chunk to pass", &|| pump.stats().passed == 1920);
        assert_eq!(heard.load(Ordering::SeqCst), 1920, "the sink got exactly what passed");
        pump.stop();
        pump.stop();
    }
}
