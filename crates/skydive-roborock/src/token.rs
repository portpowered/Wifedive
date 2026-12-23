//! The injected Port OS token's end (AZ-3): a run on `--portos-token-file` stops by itself shortly
//! before that token stops being usable, while it can still halt the robot, end remote control and
//! close the camera with it, and ends as `TOKEN_EXPIRED` (exit 11) rather than failing on the next
//! message.
//!
//! Nothing here renews a token. The file is read again on every look, so a fresh token injected
//! while the run goes (`portos cloud token --export` written over the old file) moves the stop
//! later; that is rotation, done by the owner's desktop. A token without an `exp` claim is never
//! stopped here: Port OS Cloud answers 401 when it is no good, and the run ends on that.
//!
//! Nothing here logs a token.

use std::sync::{Arc, Weak};
use std::time::Duration;

use portos_cloud::controller::ControllerError;
use portos_cloud::{EXPIRY_MARGIN_SECS, TokenSource};

use crate::portos::EndpointMessenger;

/// How long before an injected token stops being usable (Port OS stops sending it
/// [`EXPIRY_MARGIN_SECS`] before its `exp`) a run on it stops: time for `stop-session`,
/// `end-session` and `disconnect-session` (10 s each at most) with that token.
pub const STOP_LEAD: Duration = Duration::from_secs(30);

/// How often the watch reads the token file.
pub const LOOK_EVERY: Duration = Duration::from_secs(1);

/// The Unix time a run on a token expiring at `exp` stops: `lead` before Port OS stops using it.
#[must_use]
pub fn stop_at(exp: u64, lead: Duration) -> u64 {
    exp.saturating_sub(EXPIRY_MARGIN_SECS + lead.as_secs())
}

/// How long before its `exp` a run stops, in seconds: [`STOP_LEAD`] plus Port OS's margin.
#[must_use]
pub fn stop_before_secs() -> u64 {
    EXPIRY_MARGIN_SECS + STOP_LEAD.as_secs()
}

/// What a look at the token file found worth telling.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TokenNews {
    /// The first look: the run stops in this many seconds unless a fresh token is injected.
    Lasts { stops_in: u64 },
    /// A fresh token replaced the file: the run now stops in this many seconds.
    Fresh { stops_in: u64 },
    /// The stop time has come: the token expires in this many seconds. The run stops now.
    Expiring { expires_in: u64 },
}

/// The watch's state between looks: the latest expiry seen and whether it has fired.
#[derive(Debug, Clone)]
pub struct TokenWatch {
    lead: Duration,
    exp: Option<u64>,
    fired: bool,
}

impl TokenWatch {
    #[must_use]
    pub fn new(lead: Duration) -> TokenWatch {
        TokenWatch { lead, exp: None, fired: false }
    }

    /// One look at `now` (Unix seconds), the token file's `exp` being `exp` (`None` when the file
    /// cannot be read, as in the moment a new one replaces it, or its token has no `exp`: the last
    /// one seen still holds). After [`TokenNews::Expiring`] it says nothing more.
    pub fn look(&mut self, exp: Option<u64>, now: u64) -> Option<TokenNews> {
        if self.fired {
            return None;
        }
        let mut news = None;
        if let Some(exp) = exp {
            let stops_in = stop_at(exp, self.lead).saturating_sub(now);
            match self.exp {
                None => news = Some(TokenNews::Lasts { stops_in }),
                Some(seen) if exp > seen => news = Some(TokenNews::Fresh { stops_in }),
                Some(_) => {}
            }
            // An older token written back keeps the later stop: the run goes on with what it saw.
            self.exp = Some(self.exp.map_or(exp, |seen| seen.max(exp)));
        }
        let exp = self.exp?;
        if now >= stop_at(exp, self.lead) {
            self.fired = true;
            return Some(TokenNews::Expiring { expires_in: exp.saturating_sub(now) });
        }
        news
    }
}

/// Watches `source` on a thread of its own, every `every`, for as long as `messenger` lives and
/// is signed in: `tell` hears each [`TokenNews`], and on [`TokenNews::Expiring`] the messenger is
/// marked signed out with [`ControllerError::TokenExpired`], which stops the run (its
/// `on_signed_out`) and makes `TOKEN_EXPIRED` its result.
pub fn watch(
    source: TokenSource,
    messenger: &Arc<EndpointMessenger>,
    (lead, every): (Duration, Duration),
    tell: impl Fn(TokenNews) + Send + 'static,
) -> std::thread::JoinHandle<()> {
    let messenger: Weak<EndpointMessenger> = Arc::downgrade(messenger);
    std::thread::spawn(move || {
        let mut watch = TokenWatch::new(lead);
        loop {
            let Some(m) = messenger.upgrade() else { return };
            if m.signed_out().is_some() {
                return;
            }
            if let Some(news) = watch.look(source.expires_at(), portos_cloud::unix_now()) {
                tell(news);
                if matches!(news, TokenNews::Expiring { .. }) {
                    m.mark_signed_out(ControllerError::TokenExpired);
                    return;
                }
            }
            drop(m);
            std::thread::sleep(every); // the watch's own pace, not a wait for state
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEAD: Duration = Duration::from_secs(30);

    #[test]
    fn the_run_stops_lead_plus_margin_before_exp() {
        assert_eq!(stop_at(10_000, LEAD), 10_000 - EXPIRY_MARGIN_SECS - 30);
        assert_eq!(stop_at(5, LEAD), 0, "never before the epoch");
        assert_eq!(stop_before_secs(), EXPIRY_MARGIN_SECS + 30);
    }

    #[test]
    fn a_token_is_told_once_then_fires_at_its_stop_time() {
        let mut w = TokenWatch::new(LEAD);
        let exp = 10_000;
        let at = stop_at(exp, LEAD);
        assert_eq!(w.look(Some(exp), at - 100), Some(TokenNews::Lasts { stops_in: 100 }));
        assert_eq!(w.look(Some(exp), at - 50), None);
        assert_eq!(w.look(Some(exp), at), Some(TokenNews::Expiring { expires_in: exp - at }));
        assert_eq!(w.look(Some(exp), at + 1), None, "it fires once");
    }

    #[test]
    fn a_fresh_token_moves_the_stop_and_an_unreadable_file_keeps_it() {
        let mut w = TokenWatch::new(LEAD);
        let first = 10_000;
        let at = stop_at(first, LEAD);
        assert!(matches!(w.look(Some(first), at - 10), Some(TokenNews::Lasts { .. })));
        // Mid-replacement the file is not there: the last expiry still holds.
        assert_eq!(w.look(None, at - 5), None);
        let second = first + 1800;
        assert_eq!(w.look(Some(second), at - 1), Some(TokenNews::Fresh { stops_in: 1801 }));
        assert_eq!(w.look(Some(second), at + 10), None, "the old stop time no longer fires");
        // The old token written back does not bring the stop forward.
        assert_eq!(w.look(Some(first), at + 20), None);
        assert!(matches!(w.look(None, stop_at(second, LEAD)), Some(TokenNews::Expiring { .. })));
    }

    #[test]
    fn a_token_without_exp_never_fires() {
        let mut w = TokenWatch::new(LEAD);
        assert_eq!(w.look(None, 0), None);
        assert_eq!(w.look(None, u64::MAX), None);
    }

    fn jwt_expiring(exp: u64) -> String {
        use base64::Engine as _;
        let claims = serde_json::json!({"sub": "port1/principals/p1", "exp": exp, "pad": "SECRETTOKENPART"}).to_string();
        format!("e30.{}.c2ln", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims))
    }

    /// The watch on its thread, against a token file: a fresh token written over the file moves
    /// the stop, and when the stop time comes the messenger is signed out (which stops a run) with
    /// `TOKEN_EXPIRED`. No network: nothing is sent.
    #[test]
    fn the_watch_signs_the_messenger_out_when_the_injected_token_is_about_to_expire() {
        use std::sync::Mutex;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::time::Instant;

        use portos_cloud::controller::BlockingController;

        let dir = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let path = dir.path().join("token");
        let lead = Duration::from_secs(1);
        let now = portos_cloud::unix_now();
        // Stops in about 2 s unless a fresh token comes.
        let write = |exp: u64| std::fs::write(&path, jwt_expiring(exp)).unwrap_or_else(|e| unreachable!("{e}"));
        write(now + EXPIRY_MARGIN_SECS + 3);
        let controller =
            BlockingController::from_token_source(TokenSource::file(&path), &portos_config::model::DeviceClientSection::default())
                .unwrap_or_else(|e| unreachable!("{e}"));
        let messenger = Arc::new(EndpointMessenger::new(controller, "port1/principals/p1/endpoints/e1", None));
        let stopped = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stopped);
        messenger.on_signed_out(move || flag.store(true, Ordering::Relaxed));
        let heard = Arc::new(Mutex::new(Vec::new()));
        let told = Arc::clone(&heard);
        let thread = watch(TokenSource::file(&path), &messenger, (lead, Duration::from_millis(20)), move |n| {
            told.lock().unwrap_or_else(std::sync::PoisonError::into_inner).push(n);
        });
        let deadline = Instant::now() + Duration::from_secs(30);
        while !stopped.load(Ordering::Relaxed) {
            assert!(Instant::now() < deadline, "the watch never fired: {:?}", heard.lock().map(|h| h.clone()));
            let news = heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
            if news.len() == 1 {
                // Rotation: a later token (3 s to its stop, past the first one's), then it fires.
                write(portos_cloud::unix_now() + EXPIRY_MARGIN_SECS + 4);
            }
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
        thread.join().unwrap_or_else(|_| unreachable!("the watch panicked"));
        assert_eq!(messenger.signed_out(), Some(ControllerError::TokenExpired));
        let news = heard.lock().unwrap_or_else(std::sync::PoisonError::into_inner).clone();
        assert!(matches!(news.first(), Some(TokenNews::Lasts { .. })), "{news:?}");
        assert!(matches!(news.last(), Some(TokenNews::Expiring { .. })), "{news:?}");
        assert!(news.iter().any(|n| matches!(n, TokenNews::Fresh { .. })), "the fresh token was seen: {news:?}");
    }

    #[test]
    fn a_token_already_inside_its_stop_time_fires_at_the_first_look() {
        let mut w = TokenWatch::new(LEAD);
        assert_eq!(w.look(Some(1_000), 1_000), Some(TokenNews::Expiring { expires_in: 0 }));
    }
}
