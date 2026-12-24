//! The people watching a run. Each sends an offer to receive the panel's picture and gets an answer;
//! they come and go while the run goes on, and a viewer that comes back is a new one.
//!
//! Every viewer has a relay connection and an encoder of its own, so one on a bad network slows
//! nobody else. Watching is all a viewer can do: nothing it sends reaches the model or the device.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::relay::{AnswerSession, Answerer, Link, RelayConfig, RelayError, SWAP_TIMEOUT};

/// The most people who can watch at once.
pub const MAX_VIEWERS: usize = 4;
/// How often viewers get a picture. The panel is drawn three times as often for the model, but four
/// more encoders at that rate would not leave the run's one core enough time.
const PICTURE_EVERY: Duration = Duration::from_millis(95);

/// Why a viewer got no answer.
#[derive(Debug, thiserror::Error)]
pub enum ViewerError {
    #[error("{MAX_VIEWERS} people are watching already")]
    Full,
    #[error("this run has no relay to reach a viewer through")]
    NoRelay,
    #[error(transparent)]
    Relay(#[from] RelayError),
}

struct Watching {
    id: String,
    session: Arc<AnswerSession>,
    since: Instant,
}

#[derive(Default)]
struct State {
    watching: Vec<Watching>,
    /// Offers being answered: they count towards [`MAX_VIEWERS`].
    joining: usize,
    last_picture: Option<Instant>,
}

/// The viewers of one run.
pub struct Viewers {
    relay: Option<RelayConfig>,
    state: Mutex<State>,
}

impl Viewers {
    /// Viewers reached through `relay`; without one every offer is refused.
    #[must_use]
    pub fn new(relay: Option<RelayConfig>) -> Viewers {
        Viewers { relay, state: Mutex::new(State::default()) }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Answers viewer `id`'s offer and returns the SDP answer; the viewer gets pictures once it has
    /// connected. A second offer of the same viewer replaces its first. Blocks for as long as the
    /// relay takes, up to a few seconds.
    ///
    /// # Errors
    /// Too many viewers, no relay, a relay that refused or did not answer, or an unusable offer.
    pub fn answer(&self, id: &str, offer_sdp: &str) -> Result<String, ViewerError> {
        let relay = self.relay.as_ref().ok_or(ViewerError::NoRelay)?;
        self.leave(id);
        self.tidy();
        {
            let mut state = self.state();
            if state.watching.len() + state.joining >= MAX_VIEWERS {
                return Err(ViewerError::Full);
            }
            state.joining += 1;
        }
        let answered = Answerer::answer_sdp(relay, offer_sdp);
        let mut state = self.state();
        state.joining -= 1;
        let (session, sdp) = answered?;
        state.watching.push(Watching { id: id.to_owned(), session: Arc::new(session), since: Instant::now() });
        Ok(sdp)
    }

    /// Lets viewer `id` go, if it is watching.
    pub fn leave(&self, id: &str) {
        self.remove(|w| w.id == id);
    }

    /// Lets go of viewers that left without a word, or never connected.
    pub fn tidy(&self) {
        self.remove(|w| match w.session.link() {
            Link::Connecting => w.since.elapsed() >= SWAP_TIMEOUT,
            Link::Up => false,
            Link::Lost => true,
        });
    }

    fn remove(&self, gone: impl Fn(&Watching) -> bool) {
        let removed: Vec<Watching> = self.state().watching.extract_if(.., |w| gone(w)).collect();
        // Closing a session waits for its threads: not while the painter may want the lock.
        drop(removed);
    }

    /// Sends a panel picture (RGBA) to everyone watching. Pictures that come too soon after the last
    /// one are left out. Returns quickly: it is called by the painter.
    pub fn push_frame(&self, width: u32, height: u32, rgba: &[u8]) {
        let now = Instant::now();
        let sessions: Vec<Arc<AnswerSession>> = {
            let mut state = self.state();
            if state.watching.is_empty() || state.last_picture.is_some_and(|at| now.duration_since(at) < PICTURE_EVERY) {
                return;
            }
            state.last_picture = Some(now);
            state.watching.iter().map(|w| Arc::clone(&w.session)).collect()
        };
        for session in sessions {
            session.push_frame(width, height, rgba);
        }
    }

    /// How many people are connected.
    #[must_use]
    pub fn count(&self) -> usize {
        self.state().watching.iter().filter(|w| w.session.link() == Link::Up).count()
    }
}

#[cfg(test)]
mod tests {
    use skydive_rtc::{Viewer, ViewerOptions, ViewerSession};
    use skydive_turn::fake::FakeTurnServer;

    use super::*;
    use crate::relay::{RelayTransport, TurnCredentials, TurnPath};

    const DEADLINE: Duration = Duration::from_secs(30);
    const W: u32 = 320;
    const H: u32 = 240;

    fn relay(fake: &FakeTurnServer) -> RelayConfig {
        RelayConfig {
            server: fake.addr(),
            transport: RelayTransport::Tcp,
            credentials: TurnCredentials { username: "user".into(), password: "pass".into() },
        }
    }

    fn offer(relay: &RelayConfig) -> (Viewer, String) {
        let path = TurnPath::allocate(relay).unwrap_or_else(|e| unreachable!("{e}"));
        // As a browser that only watches: no microphone.
        Viewer::offer(Box::new(path), ViewerOptions { video: true, audio: false }).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn join(viewers: &Viewers, relay: &RelayConfig, id: &str) -> ViewerSession {
        let (viewer, sdp) = offer(relay);
        let answer = viewers.answer(id, &sdp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(answer.contains("typ relay") && !answer.contains("typ host"), "only the relayed address is given out");
        viewer.accept(&answer).unwrap_or_else(|e| unreachable!("{e}"))
    }

    fn sees_pictures(viewers: &Viewers, session: &ViewerSession) {
        let picture = vec![120u8; (W * H * 4) as usize];
        let frames = session.frames();
        let deadline = Instant::now() + DEADLINE;
        loop {
            assert!(Instant::now() < deadline, "no picture came");
            viewers.push_frame(W, H, &picture);
            if let Ok(f) = frames.recv_timeout(Duration::from_millis(20)) {
                assert_eq!((f.width, f.height), (W, H));
                return;
            }
        }
    }

    #[test]
    fn viewers_join_leave_and_rejoin_a_run_that_started_without_one() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        viewers.push_frame(W, H, &[]);
        assert_eq!(viewers.count(), 0, "a run nobody watches");

        let first = join(&viewers, &relay, "v1");
        sees_pictures(&viewers, &first);
        let second = join(&viewers, &relay, "v2");
        sees_pictures(&viewers, &second);
        assert_eq!(viewers.count(), 2);

        viewers.leave("v1");
        drop(first);
        assert_eq!(viewers.count(), 1);
        let back = join(&viewers, &relay, "v3");
        sees_pictures(&viewers, &back);
        assert_eq!(viewers.count(), 2, "the other viewer was not disturbed");
    }

    #[test]
    fn a_fifth_viewer_is_refused_until_one_leaves_and_a_second_offer_replaces_the_first() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let (_viewer, sdp) = offer(&relay);
        for id in ["a", "b", "c", "d", "a"] {
            viewers.answer(id, &sdp).unwrap_or_else(|e| unreachable!("{id}: {e}"));
        }
        assert!(matches!(viewers.answer("e", &sdp), Err(ViewerError::Full)));
        viewers.leave("b");
        assert!(viewers.answer("e", &sdp).is_ok());
    }

    #[test]
    fn a_bad_offer_takes_no_place_and_no_relay_is_said() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let viewers = Viewers::new(Some(relay(&fake)));
        for _ in 0..=MAX_VIEWERS {
            let e = viewers.answer("v", "SECRETSDP").err().unwrap_or_else(|| unreachable!("refused"));
            assert!(matches!(e, ViewerError::Relay(_)) && !e.to_string().contains("SECRETSDP"), "{e}");
        }
        assert!(matches!(Viewers::new(None).answer("v", "x"), Err(ViewerError::NoRelay)));
    }
}
