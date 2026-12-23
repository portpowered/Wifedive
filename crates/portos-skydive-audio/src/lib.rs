//! Skydive's audio lanes (Skydive Windows plan §5.2, W7 and W8): Opus and host-pushed samples on
//! Windows, macOS and Linux, and the supervisor that keeps a lane on a device. The devices
//! themselves are `skydive-sound`'s (WASAPI on Windows).
//!
//! **Up (W7):** the microphone (on Windows captured by WASAPI in the communications
//! category so Windows runs its echo cancellation on it), or a WAV file
//! replayed in real time for tests ([`source`]); resampled to 48 kHz mono and
//! encoded as Opus, one packet every 20 ms ([`AudioUp`]). Frame indices are
//! contiguous and the RTP time goes up by 960 a packet; it also moves on by
//! what [`AudioUp::discard`] threw away and by the time the microphone was
//! gone, so it follows capture time.
//!
//! **Down (W8):** the model's Opus packets, decoded and played through the
//! speaker (on Windows a WASAPI render stream) ([`AudioDown`]). That stream is the echo reference:
//! the microphone's echo canceller is pointed at the same (default
//! communications) endpoint, and pointed again when Windows switches it.
//!
//! **Devices come and go; the call goes on.** Each lane keeps its device on
//! its own ([`DeviceState`]): a headset unplugged (`AUDCLNT_E_DEVICE_INVALIDATED`)
//! or a new default communications device moves the lane to `Lost`, then
//! `Reopening` on the next device notification or on a backoff (250 ms,
//! 500 ms, 1 s, then every 2 s), and back to `Live` on whatever the default
//! communications device is then. `Absent` means there is no device at all.
//! While the microphone is gone the up lane sends nothing (not silence: the
//! server would take it for a quiet user); while the speaker is gone the down
//! lane decodes and drops (`dropped_no_device`). The worker shows `Lost` and
//! `Absent` as the "Couldn't use the microphone" card and takes typed input;
//! `Live` clears it. [`AudioError`] is kept for failures that are not about
//! the device (the codec, a WAV file).
//!
//! **Echo cancellation:** [`DeviceStatus::echo_cancellation`] says whether
//! Windows is cancelling echo on the microphone ([`AecEffect`]). `Off` or
//! `Absent` means the model hears itself through speakers: the worker
//! should suggest a headset. `Unknown` is a system older than Windows 11
//! 22H2, which cannot say.
//!
//! **Counters:** [`AudioCounters`] counts each stage (captured, encoded,
//! sent, received, decoded, rendered, drops per lane, underruns, cleared,
//! capture glitches), so a missing reply can be told apart from silence, a
//! drop or a dead speaker. Counts only: no audio content is kept or logged.
//!
//! **Barge-in budget.** [`AudioDown::clear`] empties the play queue and the
//! samples the speaker thread had resampled but not written. What the
//! device already holds still plays: up to its 40 ms shared-mode buffer,
//! plus the endpoint's own latency (a few ms wired, 100 ms or more over
//! Bluetooth). Count both in any barge-in timing.
//!
//! The worker owns the threads that call the lanes: [`AudioUp::poll`] from
//! its loop (it never blocks), [`AudioDown::push`] for each packet the
//! transport hands over and [`AudioDown::poll`] from its loop (the speaker
//! is reopened from there). The devices run on threads of their own and meet
//! the lanes at bounded sample queues.
//!
//! **Host-pushed samples (Skydive part 2, 5.2):** [`pushed`] gives a host
//! (a mixer, a robot's microphone, a WebRTC peer) a [`Pusher`] for 16-bit
//! mono at its own rate; the up lane reads them at 48 kHz from the
//! [`PushedSource`]. This is how the container, which has no sound devices,
//! gives the model something to hear.
//!
//! The pure parts build and test on every system: [`counters`], [`level`],
//! [`resample`], [`wav`], [`source`] (the WAV replay), [`pushed`], the play
//! queue and the device supervisor. The Opus lanes need libopus, built from
//! its bundled source (Windows, macOS and Linux, as in `skydive-rtc`).
//!
//! **The devices are their own package**, `skydive-sound` (WASAPI on Windows;
//! platform plan P1 step 5): it builds them on the device supervisor and the
//! sample queues in [`backend`], and the lanes on them with
//! [`AudioUp::with_microphone`] and [`AudioDown::with_speaker`]. This crate
//! has no system calls and no `unsafe`.

// Without libopus (other systems) the lanes are left out: the parts only they
// use would warn as unused.
#![cfg_attr(not(any(windows, target_os = "macos", target_os = "linux")), allow(dead_code))]

mod anchor;
pub use anchor::{CapturePacket, Continuity, SampleAnchor};
pub mod counters;
mod device;
#[cfg(all(any(test, feature = "test-util"), any(windows, target_os = "macos", target_os = "linux")))]
pub mod fake;
mod lane;
pub mod level;
mod play;
pub mod pushed;
pub mod resample;
pub mod source;
mod status;
pub mod wav;

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod down;
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod up;

/// What a sound device package builds its devices from: the supervisor that keeps a lane on a
/// device ([`Supervisor`], one attempt at a time on a device thread of its own), the device
/// notifications it follows ([`DeviceEvents`]), and the queues a device thread meets the lanes at
/// ([`CaptureQueue`] up, [`PlayQueue`] down). `skydive-sound` and the tests' fakes use it.
pub mod backend {
    pub use crate::device::{CaptureQueue, DeviceThread, Ready, failed};
    pub use crate::lane::{Attempt, DeviceEvents, Flow, Open, Opened, Supervisor};
    pub use crate::play::{PlayQueue, Popped};
}

pub use counters::{AudioCounters, AudioCounts};
pub use device::{START_TIMEOUT, StartWait};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use down::{AudioDown, Pushed};
pub use level::LevelReader;
pub use play::PlayTap;
pub use pushed::{PushedSource, Pusher, pushed};
pub use source::{PcmSource, WavEnd, WavSource};
pub use status::{AecEffect, DeviceState, DeviceStatus, EchoCancellation, MicReport};
#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use up::AudioUp;

/// The Opus clock, and the rate of every sample queue in the crate.
pub const RATE: u32 = 48_000;
/// Samples a millisecond at [`RATE`].
pub const SAMPLES_PER_MS: u32 = RATE / 1_000;
/// Nanoseconds in a second.
pub const NS_PER_S: u64 = 1_000_000_000;
/// Samples in one packet: 20 ms at 48 kHz, also the RTP time step.
pub const FRAME: usize = 960;
/// Packets a second each way.
pub const PACKETS_PER_SECOND: u32 = 50;
/// The microphone bitrate, bits a second: clear speech.
pub const BITRATE: i32 = 32_000;

/// One Opus packet of the up lane, as it goes to the RTP packetizer.
#[derive(Clone, Copy, PartialEq, Eq)]
pub struct AudioPacket<'a> {
    /// The packet's place in the lane, from 0, one more for every packet
    /// encoded. **Not the RTP sequence number:** the transport (Task 7)
    /// numbers only the packets it actually sends, so a packet it refuses
    /// leaves a gap here and none there.
    pub frame_index: u64,
    /// On the 48 kHz clock, from 0: 960 more a packet, plus what
    /// [`AudioUp::discard`] dropped and the time the microphone was gone.
    pub rtp_time: u64,
    /// The Opus packet (20 ms, mono). Valid during the callback.
    pub opus: &'a [u8],
}

/// Lengths only: never the audio.
impl std::fmt::Debug for AudioPacket<'_> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AudioPacket")
            .field("frame_index", &self.frame_index)
            .field("rtp_time", &self.rtp_time)
            .field("opus_len", &self.opus.len())
            .finish()
    }
}

/// What went wrong in the audio crate. A lane's own call fails only for
/// what is not about a device: the codec (`Codec`, from [`AudioUp::new`],
/// [`AudioUp::poll`] and the down lane's constructors) or a WAV file
/// (`Wav`, from the replay source). A device that fails, is missing or does
/// not open in time (`Os`, `Unsupported`, `Timeout`, `NoDevice`, `Panicked`,
/// `Stopped`) never fails a call: the lane goes on in another
/// [`DeviceState`] and keeps the reason as its `last_device_error`, for the log.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum AudioError {
    /// A Windows call failed: which one, and the system's message.
    #[error("{what}: {message}")]
    Os { what: &'static str, message: String },
    /// No such device, or a device format the lane cannot use.
    #[error("{0}")]
    Unsupported(&'static str),
    /// The Opus encoder or decoder failed.
    #[error("opus: {0}")]
    Codec(String),
    /// A WAV file the replay source cannot read.
    #[error("wav: {0}")]
    Wav(&'static str),
    /// A device thread did not start in time.
    #[error("{0}")]
    Timeout(&'static str),
    /// There is no device for that direction (none plugged in, or the one
    /// asked for is gone).
    #[error("no audio device")]
    NoDevice,
    /// A device thread panicked (its name).
    #[error("the {0} thread panicked")]
    Panicked(&'static str),
    /// A device thread stopped without saying why.
    #[error("the audio device thread stopped")]
    Stopped,
}
