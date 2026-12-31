//! The people watching a run, or listening to it. Each sends an offer to receive the panel's picture, the
//! agent's voice or both, and gets an answer; they come and go while the run goes on, and a viewer that
//! comes back is a new one.
//!
//! Every viewer has a relay connection and encoders of its own, so one on a bad network slows
//! nobody else. Watching is all a viewer can do: nothing it sends reaches the model or the device.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use portos_cloud::agent_runs::VoicePlace;

use crate::relay::{AnswerSession, Answerer, LOST_AFTER, Link, RelayConfig, RelayError, SWAP_TIMEOUT};

/// The most people who can watch at once.
pub const MAX_VIEWERS: usize = 4;
/// How often viewers get a picture. The panel is drawn three times as often for the model, but four
/// more encoders at that rate would not leave the run's one core enough time.
const PICTURE_EVERY: Duration = Duration::from_millis(95);
/// A page that is to play the agent's voice and has not been heard from for this long no longer has it: the
/// camera speaks again. A browser is heard from every two or three seconds, so one lost packet changes nothing.
const VOICE_LOST_AFTER: Duration = Duration::from_secs(4);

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
    voice: VoicePlace,
}

#[derive(Default)]
struct State {
    /// At most [`MAX_VIEWERS`].
    viewers: Vec<Viewer>,
    /// The latest report also covers a worker that has yet to take its place.
    active: Option<Vec<String>>,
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

    /// Answers viewer `id`'s offer and returns the SDP answer; the viewer gets what it offered to
    /// receive once it has connected, and from then on the agent's voice sounds at `voice`. A later offer of the same viewer replaces its session once that offer is answered,
    /// so a bad one leaves the session alone; an earlier offer still being answered is given up
    /// either way. Blocks for as long as the relay takes: moments, or up to
    /// [`crate::relay::RELAY_TIMEOUT`] for each thing asked of a relay that does not answer.
    ///
    /// # Errors
    /// Too many viewers, no relay, a relay that refused or did not answer, an unusable offer, or a
    /// viewer that left or sent another offer in the meantime.
    pub fn answer(&self, id: &str, offer_sdp: &str, voice: VoicePlace) -> Result<String, ViewerError> {
        let relay = self.relay.as_ref().ok_or(ViewerError::NoRelay)?;
        self.tidy();
        let place = self.take_place(id)?;
        let (session, sdp) = Answerer::answer_sdp(relay, offer_sdp)?;
        place.keep(session, voice)?;
        Ok(sdp)
    }

    fn take_place<'a>(&'a self, id: &'a str) -> Result<Place<'a>, ViewerError> {
        let mut state = self.state();
        if state.active.as_ref().is_some_and(|ids| !ids.iter().any(|active| active == id)) {
            return Err(ViewerError::Gone);
        }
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

    /// Revoke immediately, including unanswered offers. Remove the sessions
    /// under the media lock, then let the keeper join their threads off the
    /// device control loop. A late answer cannot reclaim a removed place.
    pub(crate) fn retain_active(&self, active: Option<Vec<String>>) -> Option<impl FnOnce() + Send + use<>> {
        let mut state = self.state();
        let gone: Vec<_> =
            state.viewers.extract_if(.., |v| active.as_ref().is_some_and(|ids| !ids.contains(&v.id))).filter_map(|v| v.watching).collect();
        state.active = active;
        (!gone.is_empty()).then_some(move || close(gone))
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

    /// Sends the agent's voice (48 kHz mono) to everyone who offered to hear it. Whether it now sounds on a
    /// viewer's page, so that the camera is to be silent. Returns quickly: it is called for each piece as it comes.
    #[must_use]
    pub fn push_voice(&self, pcm: &[i16]) -> bool {
        let sessions: Vec<(Arc<AnswerSession>, VoicePlace)> = {
            let state = self.state();
            state.viewers.iter().filter_map(|v| v.watching.as_ref()).map(|w| (Arc::clone(&w.session), w.voice)).collect()
        };
        let mut on_a_page = false;
        for (session, voice) in sessions {
            let sent = session.push_audio(pcm);
            on_a_page |= sent && voice == VoicePlace::Screen && session.link_after(VOICE_LOST_AFTER) == Link::Up;
        }
        on_a_page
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
    fn keep(self, session: AnswerSession, voice: VoicePlace) -> Result<(), ViewerError> {
        let new = Watching { session: Arc::new(session), since: Instant::now(), voice };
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
        // The painter and the voice hold a session only while they hand over one picture or piece.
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
        let answer = viewers.answer(id, &sdp, VoicePlace::Camera).unwrap_or_else(|e| unreachable!("{e}"));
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
            viewers.answer(id, &sdp, VoicePlace::Camera).unwrap_or_else(|e| unreachable!("{id}: {e}"));
        }
        assert!(matches!(viewers.answer("e", &sdp, VoicePlace::Camera), Err(ViewerError::Full)));
        viewers.leave("b");
        assert!(viewers.answer("e", &sdp, VoicePlace::Camera).is_ok());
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
        assert!(matches!(viewers.answer("e", &sdp, VoicePlace::Camera), Err(ViewerError::Full)));
        assert!(last.keep(answered(), VoicePlace::Camera).is_ok());
        assert!(matches!(first.keep(answered(), VoicePlace::Camera), Err(ViewerError::Gone)), "the older offer was answered last");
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
        assert!(matches!(place.keep(session, VoicePlace::Camera), Err(ViewerError::Gone)));
        assert_eq!(viewers.state().viewers.len(), 0);
    }

    #[test]
    fn a_report_revokes_active_pending_and_not_yet_started_connections() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let first = join(&viewers, &relay, "gone");
        let remaining = join(&viewers, &relay, "remaining");
        let frames = remaining.frames();
        sees_picture(&viewers, &first.frames(), 60);
        sees_picture(&viewers, &frames, 60);
        let pending = viewers.take_place("pending").unwrap_or_else(|e| unreachable!("{e}"));
        let finish = viewers.retain_active(Some(vec!["remaining".into()])).unwrap_or_else(|| unreachable!("a session to close"));
        assert_eq!(viewers.count(), 1);
        assert!(matches!(viewers.take_place("late"), Err(ViewerError::Gone)));
        let (_viewer, sdp) = offer(&relay);
        let (session, _) = Answerer::answer_sdp(&relay, &sdp).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(matches!(pending.keep(session, VoicePlace::Screen), Err(ViewerError::Gone)));
        finish();
        sees_picture(&viewers, &frames, 160);
        let finish = viewers.retain_active(Some(Vec::new())).unwrap_or_else(|| unreachable!("last viewer"));
        assert_eq!(viewers.count(), 0);
        finish();
    }

    #[test]
    fn a_bad_second_offer_leaves_the_viewer_watching() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        let session = join(&viewers, &relay, "a");
        let frames = session.frames();
        sees_picture(&viewers, &frames, 60);
        assert!(viewers.answer("a", "not an offer", VoicePlace::Camera).is_err());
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
        while let Err(e) = viewers.answer("e", &sdp, VoicePlace::Camera) {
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
        assert!(viewers.answer("a", &sdp, VoicePlace::Camera).is_ok());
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
            let e = viewers.answer("v", "SECRETSDP", VoicePlace::Camera).err().unwrap_or_else(|| unreachable!("refused"));
            assert!(matches!(e, ViewerError::Relay(_)) && !e.to_string().contains("SECRETSDP"), "{e}");
        }
        assert!(matches!(Viewers::new(None).answer("v", "x", VoicePlace::Camera), Err(ViewerError::NoRelay)));
    }

    /// Joins as a page that only listens.
    fn listen(viewers: &Viewers, relay: &RelayConfig, id: &str, voice: VoicePlace) -> ViewerSession {
        let path = TurnPath::allocate(relay).unwrap_or_else(|e| unreachable!("{e}"));
        let options = ViewerOptions { video: false, audio: true };
        let (viewer, sdp) = Viewer::offer_with_speaker(Box::new(path), options, false).unwrap_or_else(|e| unreachable!("{e}"));
        let answer = viewers.answer(id, &sdp, voice).unwrap_or_else(|e| unreachable!("{e}"));
        viewer.accept(&answer).unwrap_or_else(|e| unreachable!("{e}"))
    }

    /// Speaks until `done`, which is told whether the voice is on a page.
    fn speaks(viewers: &Viewers, what: &str, mut done: impl FnMut(bool) -> bool) {
        let loud: Vec<i16> = (0..960).map(|i| if i / 48 % 2 == 0 { 8000 } else { -8000 }).collect();
        let deadline = Instant::now() + DEADLINE;
        while !done(viewers.push_voice(&loud)) {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::sleep(Duration::from_millis(20)); // a voice comes at its own pace
        }
    }

    #[test]
    fn everyone_who_listens_hears_the_voice_and_it_is_on_a_page_only_while_one_that_has_it_is_there() {
        let fake = FakeTurnServer::spawn_tcp("user", "pass");
        let relay = relay(&fake);
        let viewers = Viewers::new(Some(relay.clone()));
        assert!(!viewers.push_voice(&[8000; 960]), "nobody is there");
        let hears = |session: &ViewerSession| {
            let audio = session.audio();
            move || audio.try_iter().any(|c| c.pcm.iter().any(|s| s.abs() > 1000))
        };

        // One that watches takes no voice, wherever it says that belongs.
        let (viewer, sdp) = offer(&relay);
        let answer = viewers.answer("watcher", &sdp, VoicePlace::Screen).unwrap_or_else(|e| unreachable!("{e}"));
        let watcher = viewer.accept(&answer).unwrap_or_else(|e| unreachable!("{e}"));
        sees_picture(&viewers, &watcher.frames(), 120);

        let muted = listen(&viewers, &relay, "muted", VoicePlace::Camera);
        let heard = hears(&muted);
        speaks(&viewers, "the muted page to hear it", |on_a_page| {
            assert!(!on_a_page, "the camera has the voice");
            heard()
        });

        let page = listen(&viewers, &relay, "page", VoicePlace::Screen);
        let heard = hears(&page);
        speaks(&viewers, "the page to have the voice", |on_a_page| on_a_page && heard());
        drop(page);
        let gone = Instant::now();
        speaks(&viewers, "the voice to be back", |on_a_page| !on_a_page);
        assert!(gone.elapsed() < Duration::from_secs(5), "back after {:?}", gone.elapsed());
    }
}
