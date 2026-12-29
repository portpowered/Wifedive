//! What the model hears: samples the host pushes (a mixer, a robot's microphone, a WebRTC peer).
//!
//! ```no_run
//! # fn next_mic_block() -> Vec<i16> { vec![0; 320] }
//! let (mic, samples) = skydive::audio_in(16_000);
//! // ... Config::builder().audio_in(samples) ...
//! std::thread::spawn(move || loop {
//!     // 20 ms of 16 kHz mono, as the device gives it: this call waits for the next block.
//!     mic.push(&next_mic_block());
//! });
//! ```
//!
//! Push at the audio's own pace, as it is captured: a block when its 20 ms have gone by, not in a
//! loop as fast as you can. What comes faster than real time piles up (and past one second is
//! dropped, see [`AudioIn::dropped`]); a pause, when nothing is pushed for more than 60 ms, is
//! kept as time, so what comes after it is placed when it was captured. A backlog after a stall
//! (in one push or in pieces) counts as audio, not as a pause; to tell the two apart, the first
//! 60 ms after a pause go up that much late.
//!
//! The model has no voice: a call only listens, and nothing comes back down. The samples go up as
//! 48 kHz Opus, 20 ms a packet, on Windows, macOS and Linux; elsewhere the call has no audio.
//! Nothing pushed means nothing sent (silence would read as a quiet user). At most one second
//! waits to be sent; past that the oldest samples go. No audio is kept or logged.

use portos_skydive_audio::{PcmSource, PushedSource, Pusher};

/// The host's end: pushes mono samples at the rate given to [`audio_in`].
#[derive(Debug)]
pub struct AudioIn(Pusher);

/// The call's end: give it to [`ConfigBuilder::audio_in`](crate::ConfigBuilder::audio_in).
#[derive(Debug)]
pub struct Samples(pub(crate) PushedSource);

/// A pair for a call's audio input: the host pushes 16-bit mono samples at `rate` Hz into the
/// [`AudioIn`]; they are resampled to 48 kHz inside.
#[must_use]
pub fn audio_in(rate: u32) -> (AudioIn, Samples) {
    let (pusher, source) = portos_skydive_audio::pushed(rate);
    (AudioIn(pusher), Samples(source))
}

impl Samples {
    /// Takes what was pushed since the last read, for a model that isn't Skydive: 48 kHz mono, added
    /// to `out`. Pauses aren't told, and the first 60 ms after one come that much late.
    pub fn read(&mut self, out: &mut Vec<i16>) {
        let mut samples = Vec::new();
        // Pushed samples can always be read.
        let _ = self.0.read(&mut samples);
        // In range: they came from 16 bits, and the resampler stays between them.
        #[allow(clippy::cast_possible_truncation)]
        out.extend(samples.iter().map(|&s| (s * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16));
    }
}

impl AudioIn {
    /// Queues `samples` (mono, at the rate given) for the model. Never waits for the call; push
    /// blocks of about 20 ms, as they come.
    pub fn push(&self, samples: &[i16]) {
        self.0.push(samples);
    }

    /// 48 kHz samples dropped because more than a second was waiting to be sent (pushed faster
    /// than real time, or before the call connected).
    #[must_use]
    pub fn dropped(&self) -> u64 {
        self.0.dropped()
    }

    /// The rate the host pushes at, Hz.
    #[must_use]
    pub fn rate(&self) -> u32 {
        self.0.rate()
    }
}

/// What the microphone opened by [`microphone`] is doing, for the host to tell its user.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum MicState {
    /// Capturing, from the device named (when known).
    Live(Option<String>),
    /// Opening a device now.
    Reopening,
    /// It failed or went away (unplugged, access denied, a new default); it is opened again as
    /// soon as it can be. The reason, when the system gave one.
    Lost(Option<String>),
    /// There is no microphone at all; one is opened as soon as there is.
    Absent,
    /// The microphone has stopped for good (the reason); nothing more comes.
    Stopped(String),
}

impl MicState {
    /// The state a lane's device status shows; `error` is the lane's last device error.
    #[must_use]
    pub fn from_status(status: &portos_skydive_audio::DeviceStatus, error: Option<String>) -> MicState {
        use portos_skydive_audio::DeviceState;
        match status.state {
            DeviceState::Live => MicState::Live(status.name.clone()),
            DeviceState::Reopening => MicState::Reopening,
            DeviceState::Lost => MicState::Lost(error),
            DeviceState::Absent => MicState::Absent,
        }
    }
}

/// The OS's default microphone, for a host that mixes it with other sources before
/// [`AudioIn::push`] (Windows only). Opened in the communications category, so Windows runs its
/// echo cancellation on it, and followed when Windows switches the default; a missing or
/// unplugged microphone gives nothing until one is there. Dropping it closes the microphone.
#[cfg(windows)]
pub struct Microphone {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    thread: Option<std::thread::JoinHandle<()>>,
}

/// Opens the default microphone and hands its audio to `on_block` from a thread of its own
/// (`skydive-owner-mic`): 48 kHz mono, 20 ms a block, as it is captured. `on_state` hears each
/// change of the device's state (its first state too), so the host can tell its user when the
/// microphone is lost, missing or stopped.
///
/// The engine's capture lane also encodes each block as Opus; those packets are thrown away (50
/// small encodes a second).
///
/// # Errors
/// `Unavailable` when the thread could not start or the microphone's lane could not be built.
#[cfg(windows)]
pub fn microphone(
    mut on_block: impl FnMut(&[i16]) + Send + 'static,
    mut on_state: impl FnMut(MicState) + Send + 'static,
) -> Result<Microphone, crate::Error> {
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, mpsc};
    use std::time::Duration;

    use portos_skydive_audio::AudioCounters;

    let unavailable = |m: String| crate::Error::new(crate::ErrorKind::Unavailable, m);
    let stop = Arc::new(AtomicBool::new(false));
    let (started, result) = mpsc::sync_channel(1);
    let thread = std::thread::Builder::new()
        .name("skydive-owner-mic".into())
        .spawn({
            let stop = Arc::clone(&stop);
            move || {
                // The lane's own capture and resampling; its Opus packets are not used.
                let mut lane = match skydive_sound::microphone(skydive_sound::MicConfig::default(), Arc::new(AudioCounters::default())) {
                    Ok(lane) => {
                        let _ = started.send(Ok(()));
                        lane
                    }
                    Err(e) => {
                        let _ = started.send(Err(e.to_string()));
                        return;
                    }
                };
                let mut block = Vec::new();
                let mut last = None;
                while !stop.load(Ordering::Acquire) {
                    let changes = lane.device_changes();
                    let now = changes.last().cloned().or_else(|| last.is_none().then(|| lane.device_status()).flatten());
                    if let Some(status) = now {
                        let state = MicState::from_status(&status, lane.last_device_error().map(ToString::to_string));
                        if last.as_ref() != Some(&state) {
                            tracing::info!(?state, echo = ?status.echo_cancellation, "the owner's microphone");
                            on_state(state.clone());
                            last = Some(state);
                        }
                    }
                    let polled = lane.poll_with_pcm(&mut |_packet, pcm| {
                        block.clear();
                        // In range: the lane's samples are within -1..1, clamped anyway.
                        #[allow(clippy::cast_possible_truncation)]
                        block.extend(pcm.iter().map(|&x| (x * 32_768.0).round().clamp(-32_768.0, 32_767.0) as i16));
                        on_block(&block);
                        true
                    });
                    if let Err(e) = polled {
                        tracing::warn!(error = %e, "the owner's microphone stopped");
                        on_state(MicState::Stopped(e.to_string()));
                        return;
                    }
                    // Capture pacing (not a wait for state): the lane never blocks.
                    std::thread::sleep(Duration::from_millis(10));
                }
            }
        })
        .map_err(|e| unavailable(format!("the microphone thread: {e}")))?;
    match result.recv() {
        Ok(Ok(())) => Ok(Microphone { stop, thread: Some(thread) }),
        Ok(Err(e)) => {
            let _ = thread.join();
            Err(unavailable(format!("the microphone: {e}")))
        }
        Err(_) => {
            let _ = thread.join();
            Err(unavailable("the microphone thread ended".into()))
        }
    }
}

#[cfg(windows)]
impl Microphone {
    /// Closes the microphone. Twice is fine.
    pub fn stop(&mut self) {
        self.stop.store(true, std::sync::atomic::Ordering::Release);
        if let Some(t) = self.thread.take()
            && t.join().is_err()
        {
            tracing::error!("the microphone thread panicked");
        }
    }
}

#[cfg(windows)]
impl Drop for Microphone {
    fn drop(&mut self) {
        self.stop();
    }
}

#[cfg(windows)]
impl std::fmt::Debug for Microphone {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Microphone").field("stop", &self.stop).field("open", &self.thread.is_some()).finish_non_exhaustive()
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use portos_skydive_audio::{DeviceState, DeviceStatus};

    #[test]
    fn a_device_status_maps_to_a_mic_state() {
        let status = |state, name: Option<&str>| DeviceStatus { state, name: name.map(str::to_owned), echo_cancellation: None };
        assert_eq!(MicState::from_status(&status(DeviceState::Live, Some("Headset")), None), MicState::Live(Some("Headset".into())));
        assert_eq!(MicState::from_status(&status(DeviceState::Lost, None), Some("denied".into())), MicState::Lost(Some("denied".into())));
        assert_eq!(MicState::from_status(&status(DeviceState::Absent, None), None), MicState::Absent);
        assert_eq!(MicState::from_status(&status(DeviceState::Reopening, None), None), MicState::Reopening);
    }

    use super::*;

    #[test]
    fn resampling_16k_to_48k_keeps_length() {
        let (mic, mut samples) = audio_in(16_000);
        // One second at 16 kHz, in 20 ms blocks.
        for _ in 0..50 {
            mic.push(&[8_000; 320]);
        }
        let mut out = Vec::new();
        samples.0.read(&mut out).unwrap();
        // One second at 48 kHz: the resampler holds back at most a sample or so.
        assert!(out.len().abs_diff(48_000) <= 3, "{} samples", out.len());
        assert!(out[100..].iter().all(|&x| (x - 8_000.0 / 32_768.0).abs() < 1e-6), "the level is kept");
    }

    #[test]
    fn samples_are_read_once_and_as_they_were_pushed() {
        let (mic, mut samples) = audio_in(48_000);
        mic.push(&[i16::MIN, 0, 1234, i16::MAX, 0]);
        let mut out = Vec::new();
        samples.read(&mut out);
        assert_eq!(out, [0, i16::MIN, 0, 1234, i16::MAX], "one sample late");
        samples.read(&mut out);
        assert_eq!(out.len(), 5);
    }

    #[test]
    fn the_rate_is_the_hosts() {
        assert_eq!(audio_in(44_100).0.rate(), 44_100);
    }

    #[test]
    fn more_than_a_second_waiting_is_dropped_and_counted() {
        let (mic, _samples) = audio_in(48_000);
        mic.push(&vec![1; 48_000 + 480]);
        assert_eq!(mic.dropped(), 480);
    }
}
