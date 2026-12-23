//! A fake device layer for the lanes' tests: microphones and speakers the
//! test plugs in, unplugs (the device thread fails as WASAPI's does with
//! `AUDCLNT_E_DEVICE_INVALIDATED`) or crashes (the thread panics), with the
//! notifications Windows would send. A fake microphone captures and a fake
//! speaker plays in real time on device threads, as real ones do.
//!
//! Public with the `test-util` feature, for the session's tests: a
//! [`microphone_lane`] and a [`speaker_lane`] on the fake devices.
#![allow(clippy::unwrap_used, clippy::panic, clippy::cast_possible_truncation, clippy::cast_sign_loss)]

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};

use std::time::{Duration, Instant};

use crate::device::{CaptureQueue, Ready, StartWait, failed, lock};
pub use crate::lane::Flow;
use crate::lane::{Attempt, DeviceEvents, Open, Opened, Supervisor};
use crate::play::PlayQueue;
use crate::{AecEffect, AudioCounters, AudioDown, AudioError, AudioUp, EchoCancellation, MicReport, RATE};

/// The fake microphone's constant sample: quiet, but not silence.
const MIC_SAMPLE: f32 = 0.1;

/// How a device's thread ends.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Doom {
    Invalidated,
    Panic,
}

#[derive(Debug, Default)]
struct World {
    /// The plugged-in device of each direction: (id, name).
    plugged: [Option<(String, String)>; 2],
    /// Devices whose threads must end now, and how.
    doomed: Vec<(String, Doom)>,
    /// Directions whose devices hang in their open until released (or stopped).
    stalled: [bool; 2],
}

/// The fake system's devices.
#[derive(Debug, Default)]
pub struct FakeDevices {
    world: Mutex<World>,
    wake: Condvar,
    events: Arc<DeviceEvents>,
    /// Device threads running now.
    running: AtomicUsize,
}

/// Counts a running device thread, until it ends (a panic too).
struct Alive<'a>(&'a AtomicUsize);

impl<'a> Alive<'a> {
    fn new(running: &'a AtomicUsize) -> Self {
        running.fetch_add(1, Ordering::SeqCst);
        Self(running)
    }
}

impl Drop for Alive<'_> {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

impl FakeDevices {
    #[must_use]
    pub fn new() -> Arc<Self> {
        Arc::default()
    }

    /// Plugs in a device that becomes the default for `flow`.
    pub fn plug(&self, flow: Flow, id: &str, name: &str) {
        lock(&self.world).plugged[flow as usize] = Some((id.into(), name.into()));
        self.events.device_changed();
        self.events.default_changed(flow, Some(id.into()));
        self.wake.notify_all();
    }

    /// Unplugs the device of `flow`: its thread fails as WASAPI's does.
    pub fn unplug(&self, flow: Flow) {
        let mut world = lock(&self.world);
        if let Some((id, _)) = world.plugged[flow as usize].take() {
            world.doomed.push((id, Doom::Invalidated));
        }
        drop(world);
        self.events.device_changed();
        self.events.default_changed(flow, None);
        self.wake.notify_all();
    }

    /// The device of `flow` stays, but its thread panics.
    pub fn crash(&self, flow: Flow) {
        let mut world = lock(&self.world);
        if let Some((id, _)) = world.plugged[flow as usize].clone() {
            world.doomed.push((id, Doom::Panic));
        }
        drop(world);
        self.wake.notify_all();
    }

    /// Makes the device of `flow` hang in its open (`true`) until released (`false`) or stopped.
    pub fn stall(&self, flow: Flow, stalled: bool) {
        lock(&self.world).stalled[flow as usize] = stalled;
        self.wake.notify_all();
    }

    /// Device threads still running.
    #[must_use]
    pub fn running(&self) -> usize {
        self.running.load(Ordering::SeqCst)
    }

    /// One device thread: open what is plugged in, then `work` the samples
    /// due by the clock until stopped or doomed.
    fn run<R>(
        &self,
        flow: Flow,
        stop: &AtomicBool,
        ready: &Ready<Opened<R>>,
        report: impl FnOnce(&str, &str) -> R,
        work: &mut dyn FnMut(usize),
    ) -> Result<(), AudioError> {
        let _alive = Alive::new(&self.running);
        let Some((id, name)) = lock(&self.world).plugged[flow as usize].clone() else {
            return Err(failed(ready, AudioError::NoDevice));
        };
        let mut world = lock(&self.world);
        while world.stalled[flow as usize] && !stop.load(Ordering::Relaxed) {
            world = self.wake.wait_timeout(world, Duration::from_millis(2)).map_or_else(|p| p.into_inner().0, |w| w.0);
        }
        drop(world);
        if stop.load(Ordering::Relaxed) {
            return Err(AudioError::Stopped);
        }
        let aec = (flow == Flow::Capture).then_some(AecEffect::On);
        let _ = ready.send(Ok(Opened { report: report(&id, &name), id: id.clone(), name: Some(name), aec }));
        let start = Instant::now();
        let mut done = 0;
        loop {
            let mut world = lock(&self.world);
            if let Some(at) = world.doomed.iter().position(|(d, _)| *d == id) {
                let (_, doom) = world.doomed.remove(at);
                drop(world);
                assert!(doom != Doom::Panic, "the fake device {id} panics");
                return Err(AudioError::Os { what: "IAudioClient::GetCurrentPadding", message: "AUDCLNT_E_DEVICE_INVALIDATED".into() });
            }
            if stop.load(Ordering::Relaxed) {
                return Ok(());
            }
            drop(self.wake.wait_timeout(world, Duration::from_millis(2)));
            let due = (start.elapsed().as_secs_f64() * f64::from(RATE)) as usize;
            work(due - done);
            done = due;
        }
    }

    /// A microphone lane's device: captures a steady level into `queue`.
    pub(crate) fn microphone(self: &Arc<Self>, queue: Arc<CaptureQueue>) -> Supervisor<MicReport> {
        let devices = self.clone();
        let open: Open<MicReport> = Box::new(move || {
            let (devices, queue) = (devices.clone(), queue.clone());
            Attempt::start("fake-mic", move |stop, ready| {
                devices.run(Flow::Capture, stop, ready, mic_report, &mut |n| queue.push(&vec![MIC_SAMPLE; n]))
            })
        });
        Supervisor::new(Flow::Capture, true, self.events.clone(), None, open)
    }

    /// A speaker lane's device: plays from `queue`.
    pub(crate) fn speaker(self: &Arc<Self>, queue: Arc<PlayQueue>) -> Supervisor<()> {
        let devices = self.clone();
        let open: Open<()> = Box::new(move || {
            let (devices, queue) = (devices.clone(), queue.clone());
            Attempt::start("fake-speaker", move |stop, ready| {
                devices.run(Flow::Render, stop, ready, |_, _| (), &mut |n| {
                    queue.pop(n, |_| {});
                })
            })
        });
        Supervisor::new(Flow::Render, true, self.events.clone(), None, open)
    }
}

/// An up lane on the fake microphone (a steady level of 0.1), waiting up
/// to 5 s for it to open, as `skydive_sound::microphone` does.
pub fn microphone_lane(devices: &Arc<FakeDevices>, counters: Arc<AudioCounters>) -> Result<AudioUp, AudioError> {
    microphone_lane_within(devices, counters, &StartWait::new())
}

/// [`microphone_lane`], waiting only as `wait` allows.
pub fn microphone_lane_within(devices: &Arc<FakeDevices>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioUp, AudioError> {
    let queue = CaptureQueue::new(counters.clone());
    AudioUp::with_microphone(devices.microphone(queue.clone()), queue, counters, wait)
}

/// A down lane on the fake speaker, waiting up to 5 s for it to open.
pub fn speaker_lane(devices: &Arc<FakeDevices>, counters: Arc<AudioCounters>) -> Result<AudioDown, AudioError> {
    speaker_lane_within(devices, counters, &StartWait::new())
}

/// [`speaker_lane`], waiting only as `wait` allows.
pub fn speaker_lane_within(devices: &Arc<FakeDevices>, counters: Arc<AudioCounters>, wait: &StartWait) -> Result<AudioDown, AudioError> {
    AudioDown::with_speaker(counters, wait, |q| devices.speaker(q))
}

fn mic_report(id: &str, name: &str) -> MicReport {
    let echo = EchoCancellation { communications: true, effect: AecEffect::On, reference_set: true, effects: vec!["AEC+".into()] };
    MicReport { endpoint_id: id.into(), name: Some(name.into()), device_format: (RATE, 1), muted: Some(false), echo }
}

/// Polls `step` until it says done, for up to 5 s.
#[cfg(test)]
pub(crate) fn wait_for(what: &str, mut step: impl FnMut() -> bool) {
    let deadline = Instant::now() + Duration::from_secs(5);
    while !step() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

#[cfg(test)]
#[allow(clippy::cast_precision_loss, clippy::cast_sign_loss)]
mod tests {
    use super::*;
    use crate::{DeviceState, DeviceStatus, FRAME, Pushed};

    /// A 20 ms Opus packet of silence.
    const OPUS_SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];

    struct Lanes {
        devices: Arc<FakeDevices>,
        counters: Arc<AudioCounters>,
        up: AudioUp,
        down: AudioDown,
        /// (frame index, RTP time, when) of every packet sent.
        packets: Vec<(u64, u64, Instant)>,
    }

    impl Lanes {
        fn new() -> Self {
            let devices = FakeDevices::new();
            devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
            devices.plug(Flow::Render, "speaker-a", "Fake Speaker A");
            let counters = Arc::new(AudioCounters::default());
            let up = microphone_lane(&devices, counters.clone()).unwrap();
            let down = speaker_lane(&devices, counters.clone()).unwrap();
            Self { devices, counters, up, down, packets: Vec::new() }
        }

        fn poll(&mut self) {
            let packets = &mut self.packets;
            self.up
                .poll(&mut |p| {
                    packets.push((p.frame_index, p.rtp_time, Instant::now()));
                    true
                })
                .unwrap();
            self.down.poll();
        }

        fn mic(&self) -> DeviceState {
            self.up.device_status().unwrap().state
        }

        fn speaker(&self) -> DeviceState {
            self.down.device_status().unwrap().state
        }

        /// Ends both lanes; every device thread has ended with them.
        fn end(self) {
            let devices = self.devices.clone();
            drop(self);
            assert_eq!(devices.running(), 0, "no device thread outlives its lane");
        }
    }

    #[test]
    fn the_microphone_and_the_speaker_share_one_start_up_wait() {
        let devices = FakeDevices::new();
        devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
        devices.plug(Flow::Render, "speaker-a", "Fake Speaker A");
        devices.stall(Flow::Capture, true);
        devices.stall(Flow::Render, true);
        let counters = Arc::new(AudioCounters::default());
        let wait = StartWait::within(Duration::from_millis(400));
        let started = Instant::now();
        let down = speaker_lane_within(&devices, counters.clone(), &wait).unwrap();
        let up = microphone_lane_within(&devices, counters, &wait).unwrap();
        let took = started.elapsed();
        // One 400 ms wait for the two, not 400 ms each.
        assert!(took >= Duration::from_millis(380) && took < Duration::from_millis(700), "{took:?}");
        // Not open in time: neither lane is live (each opens on its own later).
        assert_ne!(up.device_status().unwrap().state, DeviceState::Live);
        assert_ne!(down.device_status().unwrap().state, DeviceState::Live);
        drop((up, down));
        devices.stall(Flow::Capture, false);
        devices.stall(Flow::Render, false);
        wait_for("the stalled device threads to end", || devices.running() == 0);
    }

    #[test]
    fn a_stop_cuts_the_start_up_wait_short() {
        let devices = FakeDevices::new();
        devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
        devices.stall(Flow::Capture, true);
        let wait = StartWait::within(Duration::from_secs(5));
        wait.stop.store(true, Ordering::Relaxed);
        let started = Instant::now();
        let up = microphone_lane_within(&devices, Arc::default(), &wait).unwrap();
        assert!(started.elapsed() < Duration::from_secs(1), "{:?}", started.elapsed());
        assert_ne!(up.device_status().unwrap().state, DeviceState::Live);
        drop(up);
        wait_for("the stalled device thread to end", || devices.running() == 0);
    }

    fn states(changes: &[DeviceStatus]) -> Vec<DeviceState> {
        changes.iter().map(|s| s.state).collect()
    }

    fn assert_changes_are_changes(changes: &[DeviceStatus]) {
        assert!(changes.windows(2).all(|w| w[0].state != w[1].state), "{changes:?}");
    }

    #[test]
    fn an_unplugged_microphone_comes_back_on_a_new_device_and_time_moves_on() {
        let mut lanes = Lanes::new();
        wait_for("10 packets", || {
            lanes.poll();
            lanes.packets.len() >= 10
        });
        let unplugged = Instant::now();
        lanes.devices.unplug(Flow::Capture);
        wait_for("the microphone to go", || {
            lanes.poll();
            lanes.mic() != DeviceState::Live
        });
        let sent = lanes.packets.len();
        wait_for("no microphone for 300 ms", || {
            lanes.poll();
            lanes.mic() == DeviceState::Absent && unplugged.elapsed() > Duration::from_millis(300)
        });
        assert_eq!(lanes.packets.len(), sent, "nothing (not even silence) is sent while the microphone is gone");
        assert_eq!(lanes.speaker(), DeviceState::Live, "the speaker carries on");
        let plugged = Instant::now();
        lanes.devices.plug(Flow::Capture, "mic-b", "Fake Mic B");
        wait_for("packets from the new microphone", || {
            lanes.poll();
            lanes.packets.len() >= sent + 5
        });
        for (i, p) in lanes.packets.iter().enumerate() {
            assert_eq!(p.0, i as u64, "frame indices stay contiguous");
            if i > 0 && i != sent {
                assert_eq!(p.1, lanes.packets[i - 1].1 + FRAME as u64, "RTP time +960");
            }
        }
        // The RTP time jumps by the absence and by what was captured before
        // the loss and never sent (under a frame, plus a poll's worth): at
        // least the time it was surely gone, at most the time from unplugging
        // to the first new packet (which spent 20 ms filling its frame), give
        // or take a poll either way (10 ms: a slow runner's polls drift).
        let jump = lanes.packets[sent].1 - (lanes.packets[sent - 1].1 + FRAME as u64);
        let ms = |samples: u64| samples as f64 * 1000.0 / f64::from(RATE);
        let (least, most) = (plugged.duration_since(unplugged), lanes.packets[sent].2.duration_since(unplugged));
        println!("gap {:.1} ms; gone at least {least:?}, at most {most:?}", ms(jump));
        let (least, most) = (least.as_secs_f64() * 1000.0, most.as_secs_f64() * 1000.0);
        assert!(ms(jump) >= least - 10.0 && ms(jump) <= most + 10.0, "{:.1} ms", ms(jump));
        let mic = lanes.up.device_changes();
        assert_changes_are_changes(&mic);
        let mic_states = states(&mic);
        assert_eq!(mic_states[..4], [DeviceState::Reopening, DeviceState::Live, DeviceState::Lost, DeviceState::Reopening]);
        assert_eq!(mic_states[mic_states.len() - 2..], [DeviceState::Reopening, DeviceState::Live]);
        assert_eq!(mic[1].name.as_deref(), Some("Fake Mic A"));
        assert_eq!(mic[2].name.as_deref(), Some("Fake Mic A"), "Lost names what was lost");
        let back = mic.last().unwrap();
        assert_eq!((back.name.as_deref(), back.echo_cancellation), (Some("Fake Mic B"), Some(AecEffect::On)));
        assert_eq!(lanes.up.microphone_report().unwrap().endpoint_id, "mic-b");
        assert_eq!(states(&lanes.down.device_changes()), [DeviceState::Reopening, DeviceState::Live], "the speaker never moved");
        lanes.end();
    }

    #[test]
    fn an_unplugged_speaker_drops_its_audio_and_comes_back_while_the_microphone_carries_on() {
        let mut lanes = Lanes::new();
        let _ = lanes.up.device_changes();
        assert_eq!(lanes.down.push(&OPUS_SILENCE), Pushed::Queued);
        lanes.devices.unplug(Flow::Render);
        wait_for("the speaker to go", || {
            lanes.poll();
            lanes.speaker() != DeviceState::Live
        });
        for _ in 0..5 {
            assert_eq!(lanes.down.push(&OPUS_SILENCE), Pushed::NoDevice);
        }
        let c = lanes.counters.snapshot();
        assert_eq!((c.decoded, c.dropped_down), (6, 0));
        assert!(c.dropped_no_device >= 5, "decoded and dropped: {c:?}");
        lanes.devices.plug(Flow::Render, "speaker-b", "Fake Speaker B");
        wait_for("the new speaker", || {
            lanes.poll();
            lanes.speaker() == DeviceState::Live
        });
        assert_eq!(lanes.down.endpoint_id(), Some("speaker-b"));
        let rendered = lanes.counters.snapshot().rendered;
        for _ in 0..5 {
            assert_eq!(lanes.down.push(&OPUS_SILENCE), Pushed::Queued);
        }
        wait_for("the new speaker to play", || {
            lanes.poll();
            lanes.counters.snapshot().rendered >= rendered + 5
        });
        assert!(lanes.packets.windows(2).all(|w| w[1].0 == w[0].0 + 1 && w[1].1 == w[0].1 + FRAME as u64), "the microphone never stopped");
        assert!(lanes.up.device_changes().is_empty(), "the microphone never changed state");
        assert_eq!(lanes.up.device_status().unwrap().name.as_deref(), Some("Fake Mic A"));
        assert_changes_are_changes(&lanes.down.device_changes());
        lanes.end();
    }

    #[test]
    fn a_panicking_device_thread_is_lost_not_silent_and_reopens() {
        let mut lanes = Lanes::new();
        lanes.devices.crash(Flow::Capture);
        wait_for("the microphone to go", || {
            lanes.poll();
            lanes.mic() != DeviceState::Live
        });
        assert_eq!(lanes.up.last_device_error(), Some(&AudioError::Panicked("fake-mic")));
        // Still plugged in: the backoff alone brings it back.
        wait_for("the microphone to come back", || {
            lanes.poll();
            lanes.mic() == DeviceState::Live
        });
        lanes.devices.crash(Flow::Render);
        wait_for("the speaker to go", || {
            lanes.poll();
            lanes.speaker() != DeviceState::Live
        });
        assert_eq!(lanes.down.last_device_error(), Some(&AudioError::Panicked("fake-speaker")));
        wait_for("the speaker to come back", || {
            lanes.poll();
            lanes.speaker() == DeviceState::Live
        });
        lanes.end();
    }

    #[test]
    fn with_no_microphone_at_all_the_lane_starts_absent_and_sends_nothing() {
        let devices = FakeDevices::new();
        let mut up = microphone_lane(&devices, Arc::new(AudioCounters::default())).unwrap();
        assert_eq!(up.device_status().unwrap().state, DeviceState::Absent);
        assert_eq!(up.poll(&mut |_| true).unwrap(), 0);
        devices.plug(Flow::Capture, "mic-a", "Fake Mic A");
        wait_for("the microphone", || {
            up.poll(&mut |_| true).unwrap();
            up.device_status().unwrap().state == DeviceState::Live
        });
        drop(up);
        assert_eq!(devices.running(), 0);
    }
}
