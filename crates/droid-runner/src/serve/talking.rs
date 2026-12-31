//! Play a talking agent's voice, pass camera frames to authorized viewers and
//! connect video models via Port OS. A direct voice call gets no continuous video.

use std::io;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_devices::Camera as _;
use droid_model::{Frame, Frames, ModelError, PlaceCall, PlacedCall, Size, Speaker, Surface, surface};
use portos_cloud::agent_runs::{ControlPlane, RunCallError};

use super::device::DeviceSlot;
use super::folder::EventKind;
use super::journal::Journal;
use crate::viewers::Viewers;

/// How often the camera is looked at. The model is sent no more than eight pictures a second.
const LOOK_EVERY: Duration = Duration::from_millis(100);
/// The loudest sample from which sound is a voice. The model's sound goes on while it says nothing.
const VOICE: u16 = 100;
/// How much quiet belongs to the voice before it, in samples: half a second, for the pauses between words.
const PAUSE: usize = 24_000;

/// How much later than here the voice sounds on a viewer's page: the relay, what a browser holds back against
/// jitter, and a television's own delay. The microphone stays off for that much longer.
const PAGE_LATER: Duration = Duration::from_millis(500);

/// Has Port OS place the call, which keeps the key for it.
pub struct ThroughPortOs(pub Arc<dyn ControlPlane>);

impl PlaceCall for ThroughPortOs {
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError> {
        match self.0.place_model_call(offer_sdp) {
            Ok(placed) => Ok(PlacedCall { answer_sdp: placed.answer_sdp, ends_at: placed.session_expires_at }),
            Err(RunCallError::Rejected(502)) => Err(ModelError::Refused("its service did not take it".into())),
            // It has placed none, and will soon be ready to.
            Err(RunCallError::Rejected(503)) => Err(ModelError::Unavailable("Port OS is not ready".into())),
            // The call may have been placed all the same.
            Err(e @ RunCallError::Unavailable(_)) => Err(ModelError::OutcomeUnknown(e.to_string())),
            Err(e) => Err(ModelError::Setup(e.to_string())),
        }
    }
}

/// The model's voice without the silence between what it says: a camera that plays silence may hear worse meanwhile,
/// and what has come late catches up in each pause.
#[derive(Default)]
struct Phrases {
    /// The piece before a voice begins, which may have the start of it.
    before: Vec<i16>,
    /// How much quiet still belongs to the voice.
    left: usize,
}

impl Phrases {
    /// What of the voice there is to play now that `pcm` has come.
    fn take(&mut self, pcm: &[i16]) -> Option<Vec<i16>> {
        if pcm.iter().any(|x| x.unsigned_abs() >= VOICE) {
            self.left = PAUSE;
        } else if self.left == 0 {
            self.before = pcm.to_vec();
            return None;
        } else {
            self.left = self.left.saturating_sub(pcm.len());
        }
        let mut piece = std::mem::take(&mut self.before);
        piece.extend_from_slice(pcm);
        Some(piece)
    }
}

/// An audio-only visit has no device tools.
pub(super) struct Talkback(pub Arc<DeviceSlot>);

impl droid_model::VoiceDevice for Talkback {
    fn permit(&self) -> Option<u64> {
        self.0.permit()
    }

    fn response_permit(&self, started: Instant) -> Option<u64> {
        self.0.response_permit(started)
    }

    fn accepting_tasks(&self, since: Option<Instant>) {
        self.0.accepting_voice_tasks(since);
    }

    fn clear_audio(&self) {
        self.0.barge_in();
    }

    fn greeting_drained(&self) -> Option<bool> {
        self.0.greeting_drained()
    }
}

/// A connected screen can take the voice after the device has delivered the
/// greeting. Use only the negotiated RTC speaker. A media-player clip would
/// open a second camera session on some vacuums.
pub fn speaker(slot: Arc<DeviceSlot>, viewers: Arc<Viewers>, journal: Journal) -> Speaker {
    let mut phrases = Phrases::default();
    let mut failed = false;
    Box::new(move |pcm| {
        if !slot.silenced() && viewers.push_voice(pcm) {
            return Some(PAGE_LATER);
        }
        let Some(piece) = phrases.take(pcm) else { return Some(Duration::ZERO) };
        slot.talk(&piece)
            .inspect_err(|_| {
                if slot.held().is_none() && !std::mem::replace(&mut failed, true) {
                    tracing::warn!("the speaker does not take the agent's voice");
                    journal.note(EventKind::Error, "The agent could not be heard: the device's speaker did not take its voice", None);
                }
            })
            .ok()
    })
}

/// Shows the model and everybody who watches what the camera sees, until it is dropped.
pub struct Eyes {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Eyes {
    /// The surface has the shape of the camera's picture, which has to be there.
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn open(slot: Arc<DeviceSlot>, viewers: Arc<Viewers>) -> io::Result<(Eyes, Surface)> {
        let size = slot.latest().map_or(super::PANEL, |picture| Size::new(picture.width.max(2), picture.height.max(2)));
        let (surface, frames) = surface(size);
        Ok((Self::watch(slot, viewers, Some(frames))?, surface))
    }

    /// In a voice visit, only the viewers need a continuous stream. The
    /// background agent obtains its own snapshots on request.
    pub(super) fn watch(slot: Arc<DeviceSlot>, viewers: Arc<Viewers>, frames: Option<Frames>) -> io::Result<Self> {
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::Builder::new().name("droid-eyes".into()).spawn(move || {
            let mut shown = None;
            while !stopped.load(Ordering::Acquire) {
                show(&slot, frames.as_ref(), &viewers, &mut shown);
                std::thread::park_timeout(LOOK_EVERY);
            }
        })?;
        Ok(Eyes { stop, thread: Some(thread) })
    }
}

/// Passes on the camera's picture if it is newer than the one `shown`.
fn show(slot: &DeviceSlot, frames: Option<&Frames>, viewers: &Viewers, shown: &mut Option<Instant>) {
    let Some(picture) = slot.latest().filter(|picture| picture.is_complete() && Some(picture.captured) != *shown) else { return };
    *shown = Some(picture.captured);
    let (width, height) = (picture.width, picture.height);
    if let Some(frames) = frames {
        frames.push_at(Frame::Rgba { width, height, stride: width as usize * 4, pixels: &picture.rgba }, picture.captured);
    }
    viewers.push_frame(width, height, &picture.rgba);
}

impl Drop for Eyes {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            thread.thread().unpark();
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_voice_is_played_with_its_start_and_its_pauses_and_silence_is_not() {
        let mut phrases = Phrases::default();
        let (quiet, voice) = ([3; 960], [900; 960]);
        assert_eq!((phrases.take(&quiet), phrases.take(&quiet)), (None, None));
        assert_eq!(phrases.take(&voice).map(|p| (p.len(), p[0])), Some((1920, 3)), "with the piece before it");
        for _ in 0..25 {
            assert_eq!(phrases.take(&quiet).map(|p| p.len()), Some(960), "a pause between words");
        }
        assert_eq!(phrases.take(&quiet), None);
        assert_eq!(phrases.take(&voice).map(|p| p.len()), Some(1920));
    }
}
