//! The session events (plan §9.4), from the call's status as the attribute watcher reads it (at
//! least every 500 ms, and at each change): W21 reads facts the worker already has, the core sends
//! nothing.
//!
//! - A call asked for holds the queue from its asking (`Analytics::launching`), and a call seen
//!   starting until it ends; `wd_session_start` when it reaches Listening (the session opened).
//! - When it is over: `wd_session_end` and `wd_tools`, `wd_error` when it ended with an error card
//!   (CX §5), `wd_setup_complete` after the first session that opened (the practice session), and
//!   the queue is let go. The instance stopping during a call ends it the same way
//!   ([`Tracker::close`], `reason` `user`: someone stopped or restarted the instance).
//!
//! Times are measured here, so they are as fine as the watcher's looks; they are sent as buckets.

use std::sync::Arc;
use std::time::{Duration, Instant};

use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_session::session::SessionStatus;

use super::bucket::{CountBucket, DurationBucket};
use super::event::{EndReason, ErrorCode, Event, SessionEnd, TOOL_FAMILIES, Tool};
use super::files::Files;
use super::{Analytics, Launch};
use crate::worker::CallStatus;

/// A call the tracker follows.
struct Call {
    launch: Launch,
    /// When it reached Listening.
    opened: Option<Instant>,
    /// From Listening to the first of the model's audio.
    first_audio: Option<Duration>,
}

/// Turns the call's status, look by look, into session events.
pub struct Tracker {
    analytics: Arc<Analytics>,
    /// Where `wd_setup_complete` is marked sent; `None`: never sent.
    files: Option<Files>,
    call: Option<Call>,
    generation: u64,
}

impl Tracker {
    #[must_use]
    pub fn new(analytics: Arc<Analytics>, files: Option<Files>) -> Self {
        Self { analytics, files, call: None, generation: 0 }
    }

    /// Read and account for the status in one generation. A stale end event must
    /// never be queued against the replacement client id.
    pub(crate) fn sample(&mut self, session: &crate::worker::Session, closing: bool) -> CallStatus {
        let analytics = Arc::clone(&self.analytics);
        let generation = analytics.generation.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        if self.generation != *generation {
            self.generation = *generation;
            self.call = None;
        }
        let status = session.status();
        if closing {
            self.close(&status, Instant::now());
        } else {
            self.observe(&status, Instant::now());
        }
        status
    }

    /// Takes one look at the call, at `now`.
    pub fn observe(&mut self, status: &CallStatus, now: Instant) {
        let idle = status.call_state == "idle";
        if self.call.is_none() {
            if idle {
                self.analytics.no_call(now);
            } else {
                self.call = Some(Call { launch: self.analytics.launched(), opened: None, first_audio: None });
                self.analytics.hold(true);
            }
            return;
        }
        if let (Some(call), Some(s)) = (self.call.as_mut(), status.session.as_ref()) {
            if s.opened && call.opened.is_none() {
                call.opened = Some(now);
                if call.launch.allowed {
                    self.analytics.record(Event::SessionStart { trigger: call.launch.trigger, input: call.launch.input });
                }
            }
            let heard = s.audio.is_some_and(|a| a.counts.received > 0);
            if let (Some(at), None, true) = (call.opened, call.first_audio, heard) {
                call.first_audio = Some(now.saturating_duration_since(at));
            }
        }
        if idle {
            self.end(status.session.as_ref(), now);
        }
    }

    /// The watcher's last look, as the instance stops: a call still followed ends here, so its
    /// `wd_session_end` and `wd_tools` go with the request at exit.
    pub fn close(&mut self, status: &CallStatus, now: Instant) {
        self.observe(status, now);
        if self.call.is_some() {
            self.end_with(status.session.as_ref(), now, Some(EndReason::User));
        }
    }

    fn end(&mut self, s: Option<&SessionStatus>, now: Instant) {
        self.end_with(s, now, None);
    }

    fn end_with(&mut self, s: Option<&SessionStatus>, now: Instant, stopped: Option<EndReason>) {
        let Some(call) = self.call.take() else { return };
        if call.launch.allowed {
            for event in end_events(&call, s, now, stopped) {
                self.analytics.record(event);
            }
            if let (Some(files), Some(opened)) = (&self.files, call.opened)
                && !files.practiced()
            {
                self.analytics.record(Event::SetupComplete { duration: DurationBucket::of(Some(now.saturating_duration_since(opened))) });
                if files.mark_practiced().is_err() {
                    tracing::debug!("usage statistics: the practice session could not be marked");
                }
            }
        }
        self.analytics.hold(false);
    }
}

/// `wd_session_end`, `wd_tools` and, when the call ended with an error card, `wd_error`.
fn end_events(call: &Call, s: Option<&SessionStatus>, now: Instant, stopped: Option<EndReason>) -> Vec<Event> {
    let (reason, error_code) = stopped.map_or_else(|| end_reason(s), |r| (r, None));
    let tools = s.map_or([0; TOOL_FAMILIES], |s| s.transport.server.tools);
    let commands = Tool::ALL.iter().zip(tools).filter(|(t, _)| **t != Tool::Memory).map(|(_, n)| n).sum();
    let end = SessionEnd {
        reason,
        error_code,
        duration: DurationBucket::of(call.opened.map(|t| now.saturating_duration_since(t))),
        commands: CountBucket::of(commands),
        interrupts: CountBucket::of(s.map_or(0, |s| s.transport.interrupts)),
        talk_to_listening: DurationBucket::of(s.and_then(|s| s.timings.session_created)),
        first_audio: DurationBucket::of(call.first_audio),
    };
    let mut events = vec![Event::SessionEnd(end), Event::Tools(tools.map(CountBucket::of))];
    events.extend(error_code.map(|code| Event::Error { code }));
    events
}

/// Who ended the call, and the error card's code when it ended with one.
fn end_reason(s: Option<&SessionStatus>) -> (EndReason, Option<ErrorCode>) {
    let Some(s) = s else { return (EndReason::Error, None) };
    if let Some(own) = s.end_reason {
        return (EndReason::Error, Some(ErrorCode::or_other(own)));
    }
    let card = |r| crate::ends::refusal(r).map(|refusal| ErrorCode::or_other(refusal.reason));
    match s.reason {
        Some(CloseReason::UserStop) => (EndReason::User, None),
        Some(CloseReason::Hangup) => (EndReason::Hangup, None),
        Some(r @ CloseReason::Server(_)) => (EndReason::Server, card(r)),
        Some(r) => (EndReason::Error, card(r)),
        None => (EndReason::Error, None),
    }
}
