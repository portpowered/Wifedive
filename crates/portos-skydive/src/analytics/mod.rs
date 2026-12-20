//! W21 Analytics (Skydive Windows plan §9.4): anonymous usage statistics, sent with the GA4
//! Measurement Protocol from the worker's own thread.
//!
//! - [`event`] and [`bucket`]: the closed vocabulary; nothing else can be sent.
//! - [`pace`]: the queue of 64, one request a minute of at most 25 events, held while a session
//!   runs, one request at exit, a failed one tried once more.
//! - [`files`]: the stored `client_id`, the daemon's opt-out and the log of the last 100 events as
//!   sent, in the instance's data directory.
//! - [`Tracker`]: the session events, from the call's status as the attribute watcher reads it.
//! - `sender` and `post` (only in a build with a sender, `cfg(wifedive_sender)`, see `build.rs`):
//!   the thread and the HTTP request.
//!
//! Statistics are sent when the instance's `analytics` setting is on, the daemon found neither
//! `DO_NOT_TRACK` nor `WIFEDIVE_NO_ANALYTICS` set (and the installer was not given `ANALYTICS=0`),
//! and the build has a sender. Otherwise nothing is queued, sent or logged.

pub mod bucket;
pub mod event;
pub mod files;
pub mod pace;
#[cfg(wifedive_sender)]
pub mod post;
mod record;
#[cfg(wifedive_sender)]
mod sender;
mod tracker;

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

pub use record::{launch, parse_record};
pub use tracker::Tracker;

use crate::config::SkydiveConfig;
use event::{Event, Input, Trigger};

/// Whether this build can send usage statistics at all.
pub const COMPILED: bool = cfg!(wifedive_sender);

/// How the next call was asked for: what its `wd_session_start` says, and whether the caller
/// allowed statistics for it (`analytics: false` from a command line with an opt-out set).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Launch {
    pub trigger: Trigger,
    pub input: Input,
    pub allowed: bool,
}

/// How long a call asked for holds the queue before the watcher has seen it start: longer than a
/// `say` may take to open a call. A call the watcher sees holds it until it ends.
pub const LAUNCH_HOLD: Duration = Duration::from_secs(20);

/// The worker's statistics: off until [`Self::start`] finds them allowed.
#[derive(Default)]
pub struct Analytics {
    /// Serializes a watcher's status sample with forgetting the previous call.
    generation: Mutex<u64>,
    #[cfg(wifedive_sender)]
    running: Mutex<Option<sender::Running>>,
    /// How the call being started was asked for.
    launch: Mutex<Option<Launch>>,
    /// When a call was last asked for and the watcher has not seen it yet: it holds the queue.
    asked: Mutex<Option<Instant>>,
    /// A call the watcher follows holds the queue.
    in_session: AtomicBool,
}

impl Analytics {
    /// Forget pending statistics before deleting their files. A watcher may still be
    /// following the previous call if deletion followed end-call immediately.
    pub(crate) fn discard(&self) {
        *self.generation.lock().unwrap_or_else(PoisonError::into_inner) += 1;
        #[cfg(wifedive_sender)]
        {
            let running = self.running.lock().unwrap_or_else(PoisonError::into_inner).take();
            if let Some(running) = running {
                running.discard();
            }
        }
        *self.launch.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.hold(false);
    }

    /// Starts sending, as `config` allows (an instance start); a sender already running is
    /// finished first.
    // Without a sender (a build from source without `test-util`) the turned-off branch is the end.
    #[cfg_attr(not(wifedive_sender), allow(clippy::needless_return))]
    pub fn start(&self, config: &SkydiveConfig) {
        self.finish();
        let Some(dir) = config.data_dir.as_deref() else { return };
        let files = files::Files::in_dir(dir);
        #[cfg(wifedive_sender)]
        let to = destination(config);
        #[cfg(not(wifedive_sender))]
        let to: Option<()> = None;
        files.note_sender(to.is_some());
        if !config.analytics || files.opted_out().is_some() {
            // Turned off: the id goes, and a new one is made if they are turned on again.
            return files.forget_client_id();
        }
        #[cfg(wifedive_sender)]
        if let Some(to) = to {
            let post = match post::Http::new(&to) {
                Ok(post) => Box::new(post),
                Err(e) => return tracing::warn!("usage statistics are off: {e}"),
            };
            self.start_with(files, post, pace::INTERVAL);
        }
    }

    /// Starts sending with `post` (a test's), at most one request per `interval`, for the stored
    /// `client_id` in `files` (made first when there is none).
    #[cfg(wifedive_sender)]
    pub fn start_with(&self, files: files::Files, post: Box<dyn post::Post>, interval: std::time::Duration) {
        self.finish();
        let id = match files.ensure_client_id() {
            Ok(id) => id,
            Err(e) => return tracing::warn!("usage statistics are off: the client id could not be stored: {e}"),
        };
        match sender::Running::spawn(post, files, id, interval) {
            Ok(running) => {
                running.hold(self.held());
                *self.running.lock().unwrap_or_else(PoisonError::into_inner) = Some(running);
            }
            Err(e) => tracing::warn!("usage statistics are off: {e}"),
        }
    }

    /// Whether statistics are being sent.
    #[must_use]
    pub fn sending(&self) -> bool {
        #[cfg(wifedive_sender)]
        return self.running.lock().unwrap_or_else(PoisonError::into_inner).is_some();
        #[cfg(not(wifedive_sender))]
        false
    }

    /// Queues `event`: an install or update ping for a fresh `client_id` of its own, anything else
    /// for the stored one. Never waits; nothing when statistics are off.
    pub fn record(&self, event: Event) {
        #[cfg(wifedive_sender)]
        if let Some(running) = self.running.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let client = if event.is_ping() { pace::Client::Fresh(files::new_client_id()) } else { pace::Client::Stored };
            running.record(client, event);
        }
        #[cfg(not(wifedive_sender))]
        let _ = event;
    }

    /// Holds the queue while a session the watcher follows runs (the tracker's); a call seen
    /// starting or ending also ends the hold of its asking ([`Self::launching`]).
    pub fn hold(&self, in_session: bool) {
        self.in_session.store(in_session, Ordering::Release);
        *self.asked.lock().unwrap_or_else(PoisonError::into_inner) = None;
        self.apply_hold();
    }

    /// The watcher sees no call at `now`: a call asked for more than [`LAUNCH_HOLD`] ago that it
    /// never saw (it ended between two looks, or never started) holds the queue no longer.
    pub fn no_call(&self, now: Instant) {
        let mut asked = self.asked.lock().unwrap_or_else(PoisonError::into_inner);
        if asked.is_some_and(|t| now.saturating_duration_since(t) >= LAUNCH_HOLD) {
            *asked = None;
            drop(asked);
            self.apply_hold();
        }
    }

    /// Whether the queue is held: a session runs, or a call was asked for.
    #[must_use]
    pub fn held(&self) -> bool {
        self.in_session.load(Ordering::Acquire) || self.asked.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    #[cfg_attr(not(wifedive_sender), allow(clippy::unused_self))]
    fn apply_hold(&self) {
        #[cfg(wifedive_sender)]
        if let Some(running) = self.running.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            running.hold(self.held());
        }
    }

    /// Sends the request at exit and ends the thread (the instance stops, or the worker exits).
    pub fn finish(&self) {
        #[cfg(wifedive_sender)]
        {
            let running = self.running.lock().unwrap_or_else(PoisonError::into_inner).take();
            drop(running);
        }
    }

    /// Notes how the call about to start was asked for; the queue is held from now on, so the
    /// call has the network to itself from its first request.
    pub fn launching(&self, launch: Launch) {
        *self.launch.lock().unwrap_or_else(PoisonError::into_inner) = Some(launch);
        *self.asked.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now());
        self.apply_hold();
    }

    /// Passes on a `start-call` or `say` answer; a refusal that shows an error card (CX §5) is
    /// `wd_error`, unless the caller did not allow statistics. A call's own end is the tracker's
    /// ([`event::CALL_ENDS`]), so it is not counted twice.
    ///
    /// # Errors
    /// The refusal, as it came.
    pub fn refused<T>(&self, launch: &Launch, answer: Result<T, portos_jsonrpc::RpcError>) -> Result<T, portos_jsonrpc::RpcError> {
        if answer.is_err() {
            // Refused: no call starts, so its asking holds the queue no longer.
            *self.asked.lock().unwrap_or_else(PoisonError::into_inner) = None;
            self.apply_hold();
        }
        if let Err(e) = &answer
            && launch.allowed
            && let Some(reason) = e.data.as_ref().and_then(|d| d["reason"].as_str()).filter(|r| !event::CALL_ENDS.contains(r))
            && let Some(code) = event::ErrorCode::known(reason)
        {
            self.record(Event::Error { code });
        }
        answer
    }

    /// How the call that just started was asked for: `cli`, by voice, unless it said.
    fn launched(&self) -> Launch {
        let noted = self.launch.lock().unwrap_or_else(PoisonError::into_inner).take();
        noted.unwrap_or(Launch { trigger: Trigger::Cli, input: Input::Voice, allowed: true })
    }
}

/// Where statistics go: a test's loopback endpoint, else Google in a release build. A test build
/// (`test-util`) never goes to Google, even with the ids set at build time.
#[cfg(wifedive_sender)]
pub(crate) fn destination(config: &SkydiveConfig) -> Option<post::Destination> {
    if let Some(endpoint) = &config.analytics_endpoint {
        return Some(post::Destination::test(endpoint));
    }
    #[cfg(all(wifedive_ga, not(feature = "test-util")))]
    return Some(post::Destination::google());
    #[cfg(not(all(wifedive_ga, not(feature = "test-util"))))]
    None
}

#[cfg(test)]
mod tests;
