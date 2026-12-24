//! The people watching a run. Each sends an offer to receive the panel's picture and gets an answer;
//! they come and go while the run goes on, and a viewer that comes back is a new one.
//!
//! Every viewer has a relay connection and an encoder of its own, so one on a bad network slows
//! nobody else. Watching is all a viewer can do: nothing it sends reaches the model or the device.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use crate::relay::{AnswerSession, Answerer, LOST_AFTER, Link, RelayConfig, RelayError, SWAP_TIMEOUT};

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
    #[error("the viewer left, or sent another offer, before this one was answered")]
    Gone,
    #[error(transparent)]
    Relay(#[from] RelayError),
}

/// A viewer being answered or watching. It keeps its place from the moment its offer is taken up.
struct Viewer {
    id: String,
    /// The offer that is being answered, if one is. Only that one's answer is kept.
    answering: Option<u64>,
    /// The session of its last answered offer.
    watching: Option<Watching>,
}

struct Watching {
    session: Arc<AnswerSession>,
    since: Instant,
}

#[derive(Default)]
struct State {
    /// At most [`MAX_VIEWERS`].
    viewers: Vec<Viewer>,
    offers: u64,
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
    /// connected. A later offer of the same viewer replaces its session once that offer is answered,
    /// so a bad one leaves the session alone; an earlier offer still being answered is given up
    /// either way. Blocks for as long as the relay takes: moments, or up to
    /// [`crate::relay::RELAY_TIMEOUT`] for each thing asked of a relay that does not answer.
    ///
    /// # Errors
    /// Too many viewers, no relay, a relay that refused or did not answer, an unusable offer, or a
    /// viewer that left or sent another offer in the meantime.
    pub fn answer(&self, id: &str, offer_sdp: &str) -> Result<String, ViewerError> {
        let relay = self.relay.as_ref().ok_or(ViewerError::NoRelay)?;
        self.tidy();
        let place = self.take_place(id)?;
        let (session, sdp) = Answerer::answer_sdp(relay, offer_sdp)?;
        place.keep(session)?;
        Ok(sdp)
    }

    fn take_place<'a>(&'a self, id: &'a str) -> Result<Place<'a>, ViewerError> {
        let mut state = self.state();
        state.offers += 1;
        let offer = state.offers;
        if let Some(viewer) = state.viewers.iter_mut().find(|v| v.id == id) {
            viewer.answering = Some(offer);
        } else if state.viewers.len() < MAX_VIEWERS {
            state.viewers.push(Viewer { id: id.to_owned(), answering: Some(offer), watching: None });
        } else {
            return Err(ViewerError::Full);
        }
        Ok(Place { viewers: self, id, offer })
    }

    /// Lets viewer `id` go, watching or still being answered.
    pub fn leave(&self, id: &str) {
        let gone: Vec<Viewer> = self.state().viewers.extract_if(.., |v| v.id == id).collect();
        close(gone.into_iter().filter_map(|v| v.watching));
    }

    /// Lets go of viewers that left without a word, or never connected. The host calls it every now
    /// and then: until it does, such a viewer keeps its place.
    pub fn tidy(&self) {
        self.tidy_after(SWAP_TIMEOUT, LOST_AFTER);
    }

    fn tidy_after(&self, never_connected: Duration, lost_after: Duration) {
        let mut gone = Vec::new();
        self.state().viewers.retain_mut(|v| {
            gone.extend(v.watching.take_if(|w| match w.session.link_after(lost_after) {
                Link::Connecting => w.since.elapsed() >= never_connected,
                Link::Up => false,
                Link::Lost => true,
            }));
            v.watching.is_some() || v.answering.is_some()
        });
        close(gone);
    }

    /// Sends a panel picture (RGBA) to everyone watching. Pictures that come too soon after the last
    /// one are left out. Returns quickly: it is called by the painter.
    pub fn push_frame(&self, width: u32, height: u32, rgba: &[u8]) {
        let now = Instant::now();
        let sessions: Vec<Arc<AnswerSession>> = {
            let mut state = self.state();
            if state.viewers.is_empty() || state.last_picture.is_some_and(|at| now.duration_since(at) < PICTURE_EVERY) {
                return;
            }
            state.last_picture = Some(now);
            state.viewers.iter().filter_map(|v| Some(Arc::clone(&v.watching.as_ref()?.session))).collect()
        };
        for session in sessions {
            session.push_frame(width, height, rgba);
        }
    }

    /// How many people are connected.
    #[must_use]
    pub fn count(&self) -> usize {
        self.state().viewers.iter().filter_map(|v| v.watching.as_ref()).filter(|w| w.session.link() == Link::Up).count()
    }
}

/// The place an offer holds while it is being answered. Dropping it gives the place back, unless
/// the viewer is already watching or a later offer of its own has it.
struct Place<'a> {
    viewers: &'a Viewers,
    id: &'a str,
    offer: u64,
}

impl Place<'_> {
    /// Makes `session` the viewer's, in place of the one it had.
    fn keep(self, session: AnswerSession) -> Result<(), ViewerError> {
        let new = Watching { session: Arc::new(session), since: Instant::now() };
        let mut state = self.viewers.state();
        let (old, kept) = match state.viewers.iter_mut().find(|v| v.id == self.id && v.answering == Some(self.offer)) {
            Some(viewer) => (viewer.watching.replace(new), Ok(())),
            None => (Some(new), Err(ViewerError::Gone)),
        };
        drop(state);
        close(old);
        kept
    }
}

impl Drop for Place<'_> {
    fn drop(&mut self) {
        self.viewers.state().viewers.retain_mut(|v| {
            if v.id == self.id && v.answering == Some(self.offer) {
                v.answering = None;
                return v.watching.is_some();
            }
            true
        });
    }
}

/// Closes sessions no viewer uses any more. That waits for their threads, so it must not hold the
/// lock the painter needs, nor happen on the painter's thread when it had the last hold of one.
fn close(sessions: impl IntoIterator<Item = Watching>) {
    for Watching { mut session, .. } in sessions {
        // The painter holds a session only while it hands over one picture.
        loop {
            match Arc::try_unwrap(session) {
                Ok(last) => break drop(last),
                Err(shared) => session = shared,
            }
            std::thread::sleep(Duration::from_millis(1));
        }
    }
}

#[cfg(test)]
mod tests {
    use std::sync::mpsc::Receiver;

    use skydive_rtc::{VideoFrame, Viewer, ViewerOptions, ViewerSession};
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

    /// Waits until a plain picture of brightness `shade` arrives.
    fn sees_picture(viewers: &Viewers, frames: &Receiver<VideoFrame>, shade: u8) {
        let picture = vec![shade; (W * H * 4) as usize];
        let deadline = Instant::now() + DEADLINE;
        loop {
            assert!(Instant::now() < deadline, "no picture came");
            viewers.push_frame(W, H, &picture);
            if let Ok(f) = frames.recv_timeout(Duration::from_millis(20)) {
                assert_eq!((f.width, f.height), (W, H));
                if f.rgba[0].abs_diff(shade) < 20 {
                    return;
                }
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
        sees_picture(&viewers, &first.frames(), 120);
        let second = join(&viewers, &relay, "v2");
        sees_picture(&viewers, &second.frames(), 120);
        assert_eq!(viewers.count(), 2);

        viewers.leave("v1");
        drop(first);
        assert_eq!(viewers.count(), 1);
        let back = join(&viewers, &relay, "v3");
        sees_picture(&viewers, &back.frames(), 120);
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
    fn overlapping_offers_of_one_viewer_take_one_place_and_only_the_last_is_kept() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let (_viewer, sdp) = offer(&relay);
        let answered = || Answerer::answer_sdp(&relay, &sdp).unwrap_or_else(|e| unreachable!("{e}")).0;
        let place = |id| viewers.take_place(id).unwrap_or_else(|e| unreachable!("{e}"));

        let (first, last) = (place("a"), place("a"));
        let others = [place("b"), place("c"), place("d")];
        assert!(matches!(viewers.answer("e", &sdp), Err(ViewerError::Full)));
        assert!(last.keep(answered()).is_ok());
        assert!(matches!(first.keep(answered()), Err(ViewerError::Gone)), "the older offer was answered last");
        drop(others);
        let state = viewers.state();
        assert_eq!(state.viewers.iter().map(|v| (v.id.as_str(), v.watching.is_some())).collect::<Vec<_>>(), [("a", true)]);
    }

    #[test]
    fn a_viewer_that_leaves_while_it_is_answered_is_not_kept() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let (_viewer, sdp) = offer(&relay);
        let place = viewers.take_place("a").unwrap_or_else(|e| unreachable!("{e}"));
        viewers.leave("a");
        let (session, _) = Answerer::answer_sdp(&relay, &sdp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(place.keep(session), Err(ViewerError::Gone)));
        assert_eq!(viewers.state().viewers.len(), 0);
    }

    #[test]
    fn a_bad_second_offer_leaves_the_viewer_watching() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let session = join(&viewers, &relay, "a");
        let frames = session.frames();
        sees_picture(&viewers, &frames, 60);
        assert!(viewers.answer("a", "not an offer").is_err());
        assert_eq!(viewers.count(), 1);
        sees_picture(&viewers, &frames, 200);
    }

    #[test]
    fn viewers_that_vanish_without_a_word_give_their_places_back() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let sessions: Vec<ViewerSession> = ["a", "b", "c", "d"].map(|id| join(&viewers, &relay, id)).into();
        for session in &sessions {
            sees_picture(&viewers, &session.frames(), 120);
        }
        drop(sessions);
        let (_viewer, sdp) = offer(&relay);
        let deadline = Instant::now() + DEADLINE;
        while let Err(e) = viewers.answer("e", &sdp) {
            assert!(matches!(e, ViewerError::Full), "{e}");
            assert!(Instant::now() < deadline, "no place came free");
            viewers.tidy_after(SWAP_TIMEOUT, Duration::from_secs(1)); // lost sooner
            std::thread::sleep(Duration::from_millis(50)); // a poll interval inside a deadline loop
        }
    }

    #[test]
    fn a_viewer_that_never_connects_gives_its_place_back() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let (_viewer, sdp) = offer(&relay);
        assert!(viewers.answer("a", &sdp).is_ok());
        viewers.tidy();
        assert_eq!(viewers.state().viewers.len(), 1, "it still has time");
        viewers.tidy_after(Duration::ZERO, LOST_AFTER);
        assert_eq!(viewers.state().viewers.len(), 0);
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
