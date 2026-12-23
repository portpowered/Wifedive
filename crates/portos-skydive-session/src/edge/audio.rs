//! The audio edge (`skydive-audio`, wire Task 24b): the session's microphone (or a WAV replay, or
//! samples the host pushes) up to the transport's audio track, and the server's audio track down
//! to the speaker when there is a down lane (a call that only listens has none).
//!
//! One thread runs both lanes of `portos-skydive-audio` every [`TICK`]. It opens them first (each
//! device may take up to 5 s, so the session never waits for it), then waits for the transport to
//! connect, throwing away what the microphone captured meanwhile (nothing could be sent). From then
//! every 20 ms packet goes to the link with `try_send`: a full link drops it (`dropped_up`), never
//! waits. The pump hands the server's packets to the [`AudioInbox`], a bounded queue; when the lane
//! is behind, the pump drops the packet (`inbox_dropped`) rather than wait.
//!
//! **RTP time is on the session clock.** RTP time 0 is the session clock's origin
//! (`SessionClock::core.mono0`), at 48 kHz: the first packet after connecting is stamped with the
//! samples from the origin to now, and every later one with that plus the up lane's own RTP time,
//! which goes up 960 a packet and moves on by the time the microphone was gone, so it keeps
//! following capture time.
//!
//! What the lanes show ([`AudioStats`]): whether they opened, each device's state, every stage's
//! counter and both levels. Counts, states and levels only: no audio is kept or logged, and no
//! device id. The microphone's availability is also published for the droid's in-call card (C8).

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU8, AtomicU32, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};

use portos_skydive_audio::{AudioCounters, AudioCounts, AudioError, DeviceState};

use portos_skydive_media::clock::NS_PER_S;
use portos_skydive_transport::transport::Outbound;

use super::{LoopClock, MediaSignals};
use crate::clock::SessionClock;

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
pub use lanes::AudioLanes;
#[cfg(windows)]
pub use lanes::SystemAudio;

/// The audio thread's name.
pub const THREAD_NAME: &str = "skydive-audio";
/// How often the lanes run: a quarter of a packet, so a packet waits at most 5 ms.
pub const TICK_NS: u64 = 5_000_000;
/// The server's packets waiting for the lane: 1.28 s.
pub const INBOX_CAPACITY: usize = 64;
/// The Opus clock.
const RATE: u64 = 48_000;

/// The audio devices a session's audio edge runs on (`SessionDeps::audio`): the system's
/// microphone and speaker ([`SystemAudio`], Windows), samples the host pushes with no down lane
/// ([`SourceAudio`], Windows, macOS and Linux), or a test's (a WAV replay, fake devices).
pub trait AudioStart: Send {
    /// Opens both lanes, counting into `counters`. Runs on the audio thread, so it may wait for the
    /// devices, as `wait` allows: [`START_TIMEOUT`](portos_skydive_audio::START_TIMEOUT) for the two
    /// together, cut short when the session stops. An error leaves the call without audio
    /// ([`AudioStats::failed`]); the call goes on.
    ///
    /// # Errors
    /// The codec could not start, or the test's source could not be read.
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, wait: &portos_skydive_audio::StartWait) -> Result<AudioLanes, AudioError>;
}

/// Samples the host gives (a [`PushedSource`](portos_skydive_audio::PushedSource), a replay) as
/// the up lane, and no down lane: the model hears, and has no voice. Opens no device, so it works
/// where there is none (the container). Where the lanes are not built, the call has no audio
/// ([`AudioStats::failed`]).
pub struct SourceAudio(pub Box<dyn portos_skydive_audio::PcmSource>);

impl AudioStart for SourceAudio {
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    fn open(self: Box<Self>, counters: Arc<AudioCounters>, _wait: &portos_skydive_audio::StartWait) -> Result<AudioLanes, AudioError> {
        Ok(AudioLanes { up: portos_skydive_audio::AudioUp::new(self.0, counters)?, down: None })
    }
}

/// What the session gives the audio edge when it starts it.
pub struct AudioCtx {
    pub(crate) recording: Option<crate::trace::Tap>,
    /// A clone of the link's outbound queue: `try_send` only.
    pub link: SyncSender<Outbound>,
    /// RTP time 0 is this clock's origin.
    pub clock: SessionClock,
    /// The loop's clock: the lane ticks on it.
    pub time: Arc<dyn LoopClock>,
    /// `connected`: nothing is sent before the transport is up.
    pub signals: MediaSignals,
    /// Set when the session stops the lane.
    pub stop: Arc<AtomicBool>,
    #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
    pub(crate) speech: Option<portos_skydive_transport::timing::ObservationSender<crate::latency::speech::Audio>>,
}

impl AudioCtx {
    /// A context with its own stop flag.
    #[must_use]
    pub fn new(link: SyncSender<Outbound>, clock: SessionClock, time: Arc<dyn LoopClock>, signals: MediaSignals) -> Self {
        Self {
            link,
            clock,
            time,
            signals,
            stop: Arc::new(AtomicBool::new(false)),
            #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
            speech: None,
            recording: None,
        }
    }

    pub(crate) fn with_speech(self, tx: portos_skydive_transport::timing::ObservationSender<crate::latency::speech::Audio>) -> Self {
        #[cfg(any(windows, target_os = "macos", target_os = "linux"))]
        return Self { speech: Some(tx), ..self };
        #[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
        {
            drop(tx);
            self
        }
    }
}

/// What the audio lanes show, at one moment.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct AudioStats {
    /// Both lanes are open (they may still be waiting for a device).
    pub opened: bool,
    /// They could not open: the call has no audio (the log says why).
    pub failed: bool,
    /// The up lane stopped for good (its source or the encoder failed; the log says why).
    pub up_stopped: bool,
    /// The microphone's state; `None` for a WAV replay or before the lanes opened.
    pub microphone: Option<DeviceState>,
    /// The speaker's state; `None` for a test's tap or before the lanes opened.
    pub speaker: Option<DeviceState>,
    /// Every stage, both ways.
    pub counts: AudioCounts,
    /// Server packets the pump dropped because the lane was behind.
    pub inbox_dropped: u64,
    /// Server packets thrown away because the call has no down lane (it only listens).
    pub unheard: u64,
    /// The microphone's level and the model's voice's level as it arrives: RMS, 0..1.
    pub up_level: f32,
    pub down_level: f32,
    /// Times the levels were updated (a reader tells a new value from a repeat).
    pub up_level_updates: u32,
    pub down_level_updates: u32,
}

/// The microphone availability exposed through the call's attributes.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum Microphone {
    Live,
    Lost,
    #[default]
    Absent,
}

impl Microphone {
    /// The state's name in the call's status (`mic_state`).
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Live => "live",
            Self::Lost => "lost",
            Self::Absent => "absent",
        }
    }
}

impl AudioStats {
    /// Reopening keeps the microphone lost until capture resumes. A missing lane reports absent.
    #[must_use]
    pub fn microphone_state(&self) -> Microphone {
        match self.microphone {
            Some(DeviceState::Live) if !self.up_stopped => Microphone::Live,
            Some(DeviceState::Live | DeviceState::Lost | DeviceState::Reopening) => Microphone::Lost,
            Some(DeviceState::Absent) | None => Microphone::Absent,
        }
    }
}

/// The lanes' state as the audio thread publishes it: atomics, read from any thread.
#[derive(Debug, Default)]
pub struct AudioView {
    counters: Arc<AudioCounters>,
    opened: AtomicBool,
    failed: AtomicBool,
    up_stopped: AtomicBool,
    microphone: AtomicU8,
    speaker: AtomicU8,
    inbox_dropped: AtomicU64,
    unheard: AtomicU64,
    levels: [AtomicU32; 2],
    level_updates: [AtomicU32; 2],
}

/// [`DeviceState`]'s codes in an atomic; 0 is "none".
const LIVE: u8 = 1;
const LOST: u8 = 2;
const REOPENING: u8 = 3;
const ABSENT: u8 = 4;

/// [`DeviceState`] in an atomic: 0 is "none".
#[cfg_attr(
    not(any(windows, target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "the lanes, which store it, are built on Windows, macOS and Linux only")
)]
const fn state_code(s: Option<DeviceState>) -> u8 {
    match s {
        None => 0,
        Some(DeviceState::Live) => LIVE,
        Some(DeviceState::Lost) => LOST,
        Some(DeviceState::Reopening) => REOPENING,
        Some(DeviceState::Absent) => ABSENT,
    }
}

const fn state_of(code: u8) -> Option<DeviceState> {
    match code {
        LIVE => Some(DeviceState::Live),
        LOST => Some(DeviceState::Lost),
        REOPENING => Some(DeviceState::Reopening),
        ABSENT => Some(DeviceState::Absent),
        _ => None,
    }
}

impl AudioView {
    /// What the lanes show now.
    #[must_use]
    pub fn snapshot(&self) -> AudioStats {
        let level = |i: usize| f32::from_bits(self.levels[i].load(Ordering::Relaxed));
        AudioStats {
            opened: self.opened.load(Ordering::Acquire),
            failed: self.failed.load(Ordering::Acquire),
            up_stopped: self.up_stopped.load(Ordering::Acquire),
            microphone: state_of(self.microphone.load(Ordering::Relaxed)),
            speaker: state_of(self.speaker.load(Ordering::Relaxed)),
            counts: self.counters.snapshot(),
            inbox_dropped: self.inbox_dropped.load(Ordering::Relaxed),
            unheard: self.unheard.load(Ordering::Relaxed),
            up_level: level(0),
            down_level: level(1),
            up_level_updates: self.level_updates[0].load(Ordering::Relaxed),
            down_level_updates: self.level_updates[1].load(Ordering::Relaxed),
        }
    }
}

/// Where the pump puts the server's audio packets for the lane. Never blocks.
pub struct AudioInbox {
    tx: SyncSender<Vec<u8>>,
    view: Arc<AudioView>,
}

impl AudioInbox {
    /// Queues one Opus packet; drops it (counted) when the lane is behind or gone.
    pub fn offer(&self, opus: Vec<u8>) {
        if self.tx.try_send(opus).is_err() {
            self.view.inbox_dropped.fetch_add(1, Ordering::Relaxed);
        }
    }
}

/// A started audio edge: its thread, its view and the pump's inbox.
pub struct AudioEdge {
    pub thread: JoinHandle<()>,
    pub view: Arc<AudioView>,
    pub inbox: AudioInbox,
}

impl AudioEdge {
    /// Starts the audio thread on `start`'s devices.
    ///
    /// # Errors
    /// The OS could not start the thread.
    pub fn spawn(start: Box<dyn AudioStart>, ctx: AudioCtx) -> std::io::Result<Self> {
        let view = Arc::new(AudioView::default());
        let (tx, rx) = sync_channel(INBOX_CAPACITY);
        let shared = view.clone();
        let thread = thread::Builder::new().name(THREAD_NAME.into()).spawn(move || run(start, ctx, &shared, &rx))?;
        Ok(Self { thread, inbox: AudioInbox { tx, view: view.clone() }, view })
    }
}

/// RTP time (48 kHz) of `now` on the session clock: the samples since its origin.
#[must_use]
pub fn rtp_at(clock: &SessionClock, now: portos_skydive_core::time::MonoTime) -> u64 {
    let ns = now.saturating_since(clock.core.mono0);
    u64::try_from(u128::from(ns) * u128::from(RATE) / u128::from(NS_PER_S)).unwrap_or(u64::MAX)
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
fn run(start: Box<dyn AudioStart>, ctx: AudioCtx, view: &Arc<AudioView>, inbox: &Receiver<Vec<u8>>) {
    let wait = portos_skydive_audio::StartWait::until_stopped(ctx.stop.clone());
    match start.open(view.counters.clone(), &wait) {
        Ok(lanes) => lanes::Running::new(lanes, ctx, view.clone()).run(inbox),
        Err(e) => {
            view.failed.store(true, Ordering::Release);
            tracing::warn!("skydive audio: the lanes did not open: {}", what(&e));
        }
    }
}

/// What failed, for the log: the kind only (an OS message or a path never reaches a log line).
#[cfg_attr(
    not(any(windows, target_os = "macos", target_os = "linux")),
    allow(dead_code, reason = "the lanes, which log it, are built on Windows, macOS and Linux only")
)]
const fn what(e: &AudioError) -> &'static str {
    match e {
        AudioError::Codec(_) => "the Opus codec failed",
        AudioError::Wav(_) => "the WAV source failed",
        AudioError::Os { .. } => "an audio device call failed",
        AudioError::Unsupported(_) => "the audio device's format is not supported",
        AudioError::Timeout(_) => "an audio device did not open in time",
        AudioError::NoDevice => "no audio device",
        AudioError::Panicked(_) => "an audio device thread panicked",
        AudioError::Stopped => "the audio stopped",
    }
}

/// No audio lanes here (libopus is built for Windows, macOS and Linux only).
#[cfg(not(any(windows, target_os = "macos", target_os = "linux")))]
fn run(_start: Box<dyn AudioStart>, _ctx: AudioCtx, view: &Arc<AudioView>, _inbox: &Receiver<Vec<u8>>) {
    view.failed.store(true, Ordering::Release);
    tracing::warn!("skydive audio: no audio lanes on this system");
}

#[cfg(any(windows, target_os = "macos", target_os = "linux"))]
mod lanes;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn device_states_survive_the_atomic() {
        for s in [None, Some(DeviceState::Live), Some(DeviceState::Lost), Some(DeviceState::Reopening), Some(DeviceState::Absent)] {
            assert_eq!(state_of(state_code(s)), s);
        }
    }

    #[test]
    fn a_full_inbox_drops_and_counts_never_waits() {
        let view = Arc::new(AudioView::default());
        let (tx, rx) = sync_channel(INBOX_CAPACITY);
        let inbox = AudioInbox { tx, view: view.clone() };
        for _ in 0..INBOX_CAPACITY + 3 {
            inbox.offer(vec![0xf8, 0xff, 0xfe]);
        }
        assert_eq!(view.snapshot().inbox_dropped, 3);
        drop(rx);
        inbox.offer(vec![1]);
        assert_eq!(view.snapshot().inbox_dropped, 4, "a lane that is gone: dropped too");
    }
}
