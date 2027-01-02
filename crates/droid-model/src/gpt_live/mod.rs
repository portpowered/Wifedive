//! GPT-Live behind the [`Model`] trait: a model that watches a camera, listens and talks.
//!
//! The call goes straight to `OpenAI` over WebRTC, but this side never holds the key: [`PlaceCall`]
//! hands the offer to whoever does, and they decide the model, its instructions, its greeting and its
//! tools. What is left here is the camera's picture and sound, the voice, hanging up, and seeing to it
//! that the agent says what it is.

mod events;
mod gate;
mod session;

use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};
use std::{fmt, io, path::Path};

use skydive_rtc::{Caller, PacketPath};

use crate::{CallSetup, CallState, Model, ModelCall, ModelError, Stop, Usage};
use session::{Meter, Session, Shared};

/// Opens a network path for one call.
pub type OpenPath = Box<dyn Fn() -> io::Result<Box<dyn PacketPath>> + Send + Sync>;

/// Places a call with the model's service.
pub trait PlaceCall: Send + Sync {
    /// Hands the offer over and waits for the answer, for a limited time.
    ///
    /// # Errors
    /// See [`ModelError`]. [`ModelError::Unavailable`] says that no call exists and one can be placed
    /// a little later: it is asked again after a second, with a new offer, until the call is stopped.
    /// Any other is what [`Model::start`] returns, and it is never asked again: the first call may exist
    /// although no answer came.
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError>;
}

/// A call that the service has taken.
#[derive(Clone, PartialEq, Eq)]
pub struct PlacedCall {
    /// The answer's SDP. Whoever has it can join the call, so it isn't in `Debug`.
    pub answer_sdp: String,
    /// When the call ends at the latest (RFC 3339).
    pub ends_at: String,
}

impl fmt::Debug for PlacedCall {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("PlacedCall").field("answer_sdp", &"<hidden>").field("ends_at", &self.ends_at).finish()
    }
}

/// How long a call waits for things. The defaults are for real calls; tests take shorter ones.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timing {
    /// For the service to take part in a call it has answered.
    pub connect: Duration,
    /// How long after the model's last sound the microphone stays muted: the sound still has to get
    /// to the camera, out of its speaker and back.
    pub echo: Duration,
    /// Without the model's voice for this long, it has finished what it was saying.
    pub quiet: Duration,
    /// The most that a goodbye may take once the model has hung up.
    pub goodbye: Duration,
    /// For the service to confirm the end of the call.
    pub close: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            connect: Duration::from_secs(20),
            echo: Duration::from_millis(800),
            quiet: Duration::from_millis(1500),
            goodbye: Duration::from_secs(20),
            close: Duration::from_secs(2),
        }
    }
}

/// How long after a call could not be placed yet it is tried again.
const ASK_AGAIN: Duration = Duration::from_secs(1);

/// GPT-Live.
pub struct GptLiveModel {
    path: OpenPath,
    place: Arc<dyn PlaceCall>,
    timing: Timing,
    meter: Arc<Mutex<Meter>>,
}

impl GptLiveModel {
    #[must_use]
    pub fn new(path: OpenPath, place: Arc<dyn PlaceCall>) -> GptLiveModel {
        GptLiveModel { path, place, timing: Timing::default(), meter: Arc::default() }
    }

    #[must_use]
    pub fn with_timing(mut self, timing: Timing) -> GptLiveModel {
        self.timing = timing;
        self
    }
}

impl GptLiveModel {
    /// Has the call placed, as soon as that can be done. Each try has an offer of its own: one doesn't
    /// connect any more when it is answered after 40 seconds.
    fn placed(&self, stop: &Stop) -> Result<(Caller, PlacedCall), ModelError> {
        loop {
            let path = (self.path)().map_err(|e| ModelError::Unavailable(format!("no network path: {e}")))?;
            let (caller, offer) = Caller::offer(path).map_err(|e| ModelError::Unavailable(format!("no offer: {e}")))?;
            match self.place.place(&offer) {
                Err(ModelError::Unavailable(why)) => tracing::info!(why, "the call can't be placed yet"),
                placed => return placed.map(|placed| (caller, placed)),
            }
            let asked = Instant::now();
            while asked.elapsed() < ASK_AGAIN {
                if stop.is_stopped() {
                    return Err(ModelError::Ended);
                }
                std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
            }
        }
    }
}

impl Model for GptLiveModel {
    fn runtime(&self) -> &'static str {
        portos_inference::runtime::GPT_LIVE.id
    }

    /// `input`, `writes`, `sent`, `instructions`, `effort` and `memory` are not used: this model
    /// presses nothing, remembers nothing, and is told what to do by whoever places the call.
    fn start(&self, setup: CallSetup) -> Result<Box<dyn ModelCall>, ModelError> {
        let stop = setup.stop.clone();
        if stop.is_stopped() {
            return Err(ModelError::Ended);
        }
        let (caller, PlacedCall { answer_sdp, ends_at }) = self.placed(&stop)?;
        // From here on there is a call on the service. Only a session can end it, so a stop is left to that.
        let unknown = |e: &dyn fmt::Display| ModelError::OutcomeUnknown(e.to_string());
        let connection = caller.accept(&answer_sdp).map_err(|e| unknown(&e))?;
        let shared = Arc::new(Shared::new(ends_at, Arc::clone(&self.meter)));
        let (say, said) = mpsc::sync_channel(SAYINGS);
        let (opened, opening) = mpsc::sync_channel(1);
        let connecting = stop.clone();
        let session = Session::new(connection, setup, said, self.timing, Arc::clone(&shared));
        let thread =
            std::thread::Builder::new().name("gpt-live".into()).spawn(move || session.run(&stop, &opened)).map_err(|e| unknown(&e))?;
        // Dropping it on failure joins the thread.
        let call = GptLiveCall { shared, say, thread: Some(thread) };
        opening.recv().unwrap_or_else(|_| Err(unknown(&"the call's thread ended")))?;
        if connecting.is_stopped() {
            return Err(ModelError::Ended);
        }
        Ok(Box::new(call))
    }

    fn calls_again(&self) -> bool {
        false
    }

    fn usage(&self) -> Usage {
        lock(&self.meter).usage()
    }

    fn export(&self, _memory: &Path) -> io::Result<Option<Vec<u8>>> {
        Ok(None)
    }

    /// Nothing is ever saved, so whatever this is isn't from here.
    fn import(&self, _memory: &Path, _saved: &[u8]) -> io::Result<()> {
        Err(io::Error::new(io::ErrorKind::InvalidData, "GPT-Live saves nothing"))
    }
}

/// Texts waiting for the call's thread, which takes them at once.
const SAYINGS: usize = 16;

struct GptLiveCall {
    shared: Arc<Shared>,
    say: SyncSender<String>,
    thread: Option<JoinHandle<()>>,
}

impl ModelCall for GptLiveCall {
    /// Also refused once the model has hung up: it would start to speak again.
    fn say(&self, text: &str) -> Result<(), ModelError> {
        if self.shared.over() {
            return Err(ModelError::Ended);
        }
        self.say.try_send(text.to_owned()).map_err(|e| match e {
            TrySendError::Full(_) => ModelError::Unavailable("the call is behind".into()),
            TrySendError::Disconnected(_) => ModelError::Ended,
        })
    }

    fn state(&self) -> CallState {
        self.shared.state().clone()
    }

    fn end(self: Box<Self>) {}
}

impl Drop for GptLiveCall {
    fn drop(&mut self) {
        self.shared.stop();
        if let Some(thread) = self.thread.take()
            && thread.join().is_err()
        {
            tracing::error!("the GPT-Live call's thread panicked");
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_placed_call_never_shows_its_answer() {
        let call = PlacedCall { answer_sdp: "s3cret".into(), ends_at: "2026-12-29T20:03:00Z".into() };
        let shown = format!("{call:?}");
        assert!(!shown.contains("s3cret") && shown.contains("20:03"), "{shown}");
    }
}
