//! The device's microphone on its way to whoever listens: a [`MicPump`] carries it, and a [`MicGate`]
//! can shut it while the device's own speaker plays.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive_rtc::AudioChunk;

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

    /// A gate that never shuts, for a device that cancels its own echo.
    #[must_use]
    pub fn open() -> MicGate {
        MicGate::new(|| false, Duration::ZERO)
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

/// Is given what a device hears: 48 kHz mono, as it comes. Return quickly.
pub type MicSink = Box<dyn FnMut(&[i16]) + Send>;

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
                            if stop.load(Ordering::Acquire) {
                                return;
                            }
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

    /// Lets nothing more through, without waiting for the thread.
    pub fn shut(&self) {
        self.stop.store(true, Ordering::Release);
    }

    /// Stops and joins the thread. Twice is fine.
    pub fn stop(&mut self) {
        self.shut();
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

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::mpsc::sync_channel;

    use super::*;

    fn switch() -> (Arc<AtomicBool>, impl Fn() -> bool + Send + Sync + 'static) {
        let on = Arc::new(AtomicBool::new(false));
        let read = Arc::clone(&on);
        (on, move || read.load(Ordering::SeqCst))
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

        pump.shut();
        let _ = tx.send(chunk()); // refused when the thread has gone already
        pump.stop();
        assert_eq!(heard.load(Ordering::SeqCst), 1920, "nothing passes once it is shut");
        pump.stop();
    }
}
