//! A call whose saved history the server refuses starts again at once, under the same generation
//! and call-history entry ([`crate::edge::store::fallback`] has the server's behaviour). The first
//! retry offers the saved tasks and files without the items, the second starts fresh; a third
//! refusal ends the call as any server close does.
//!
//! The route says `connecting` throughout: a call that may still be refused is not reported open
//! until its history frames have been out for [`REFUSAL_WAIT`] (or the server had [`REQUEST_WAIT`]
//! to ask for them), and `say` waits as long, so no text goes to a call the
//! server is about to end. Only a call a refusal would retry waits; a first install's does not.

use std::path::{Path, PathBuf};
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use portos_jsonrpc::RpcError;
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_transport::connect::ConnectTimings;

use super::history::Attempt;
use super::{MakeDeps, Session, Slot, StartGuard};
use crate::edge::store::StoreNotice;
use crate::edge::store::fallback::{Fallback, fall_back};
use crate::session::{self, SessionHandle, SessionStatus};

/// How long after its history frames went out a call may still be refused: the server's refusal
/// came 50 to 100 ms after them.
const REFUSAL_WAIT: Duration = Duration::from_millis(300);
/// How long an open call that offered history waits for the server to ask for it: it asks at once.
const REQUEST_WAIT: Duration = Duration::from_secs(1);
/// How soon after the call opened a `protocol_error` after the history frames is a refusal of
/// them: live, the server asked for the history within a second and refused it within 100 ms; a
/// fallback drops the saved items, so a protocol error later in a call is not read as one.
const REFUSED_WITHIN: Duration = Duration::from_secs(5);
/// How often a waiter looks again while a call may still be refused (the frames are no UI change).
pub(super) const LOOK: Duration = Duration::from_millis(20);
/// The server's close code for a refused history.
const PROTOCOL_ERROR: &str = "protocol_error";

/// How a call was asked for, so a refused one is asked for again the same way.
#[derive(Clone)]
pub(super) struct Plan {
    pub record: bool,
    pub press: Option<[u32; 2]>,
    /// The call-history entry's checkpoint, which every attempt of the call shares.
    pub checkpoint: Option<SyncSender<()>>,
    /// The fallback this attempt already is; `None` for the first.
    pub step: Option<Fallback>,
}

/// What a running call offered, and whether a refusal of it is still possible.
pub(super) struct Retry {
    plan: Plan,
    /// The store's instance data directory; `None` for a call that keeps nothing.
    data_dir: Option<PathBuf>,
    refusal: RefusalWatch,
}

/// Whether the server refused the saved history a call offered, decided as the worker decides it,
/// for a host that starts calls itself (the `skydive` facade): make one just before the call starts,
/// wait while [`RefusalWatch::pending`], and once the call has ended ask [`RefusalWatch::refused`].
pub struct RefusalWatch {
    /// The fallback this attempt already is; `None` for the first.
    step: Option<Fallback>,
    /// The call keeps a store (a refusal can be fallen back from).
    stored: bool,
    /// The saved items the call offered (`remaining_items`).
    items: u64,
    started: Instant,
    /// When a waiter first saw the history frames out.
    frames_at: OnceLock<Instant>,
}

/// Makes a call's deps and connects it.
pub(super) fn connect(make: &MakeDeps, plan: Plan, timings: &mut ConnectTimings) -> Result<(SessionHandle, Arc<Retry>), RpcError> {
    let mut deps = make()?;
    if let Some(press) = plan.press {
        deps.hooks.start_press(press);
    }
    deps.output.record |= plan.record;
    if plan.step.is_some() {
        deps.store.notice = deps.store.notice.or(Some(StoreNotice::HistoryRefused));
    }
    let (data_dir, items) = (deps.store.store.data_dir().map(Path::to_path_buf), deps.init.history.remaining_items);
    let checkpoint = plan.checkpoint.clone();
    let refusal = RefusalWatch::new(plan.step, data_dir.is_some(), items);
    let retry = Retry { plan, data_dir, refusal };
    session::Session::start_with_timings(deps, timings, checkpoint).map(|handle| (handle, Arc::new(retry)))
}

impl RefusalWatch {
    /// For an attempt about to start: `step` is the fallback it already is (`None` for the first),
    /// `stored` whether it keeps a store, `items` the saved items it offers.
    #[must_use]
    pub fn new(step: Option<Fallback>, stored: bool, items: u64) -> Self {
        RefusalWatch { step, stored, items, started: Instant::now(), frames_at: OnceLock::new() }
    }

    /// The fallback a refusal of this call leads to, if one is left.
    #[must_use]
    pub fn next(&self) -> Option<Fallback> {
        if !self.stored {
            return None;
        }
        match self.step {
            None => (self.items > 0).then_some(Fallback::WithoutItems),
            Some(Fallback::WithoutItems) => Some(Fallback::Fresh),
            Some(Fallback::Fresh) => None,
        }
    }

    /// The fallback, when the server ended the call as it refuses a saved history: `protocol_error`
    /// after the history frames went out, within [`REFUSED_WITHIN`] of the call opening. The live
    /// server sends memory updates, and may send a command, before it asks for the history and
    /// refuses it, so those do not rule a refusal out. Until the call has ended its status lacks
    /// the server's code; `strict` refuses a server close then: pass `true` for the status of an
    /// ended call.
    #[must_use]
    pub fn refused(&self, s: &SessionStatus, strict: bool) -> Option<Fallback> {
        let Some(CloseReason::Server(code)) = s.reason else { return None };
        let protocol = code.map_or(!strict, |c| c.as_str() == PROTOCOL_ERROR);
        let soon = s.timings.session_created.is_some_and(|opened| Instant::now() < self.started + opened + REFUSED_WITHIN);
        (protocol && soon && s.transport.frames_sent > 0).then(|| self.next()).flatten()
    }

    /// Whether a refusal of this call can still come: a fallback is left and the call opened less
    /// than [`REFUSED_WITHIN`] ago (or has not opened yet). Past that, a close is never a refusal.
    #[must_use]
    pub fn may_refuse(&self, s: &SessionStatus) -> bool {
        self.next().is_some() && s.timings.session_created.is_none_or(|opened| Instant::now() < self.started + opened + REFUSED_WITHIN)
    }

    /// The call is open, but the server may still refuse its history: until [`REFUSAL_WAIT`] after
    /// the history frames went out, or [`REQUEST_WAIT`] after the call opened if they never did.
    #[must_use]
    pub fn pending(&self, s: &SessionStatus) -> bool {
        let t = &s.transport;
        // Memory updates and commands come before the server asks for the history, so they end
        // no wait.
        if s.phase != Phase::Open || self.next().is_none() {
            return false;
        }
        let now = Instant::now();
        if t.frames_sent > 0 {
            return now < *self.frames_at.get_or_init(|| now) + REFUSAL_WAIT;
        }
        let opened = s.timings.session_created.map_or(now, |d| self.started + d);
        now < opened + REQUEST_WAIT
    }
}

impl Retry {
    /// The call is open, but the server may still refuse its history.
    pub(super) fn pending(&self, s: &SessionStatus) -> bool {
        self.refusal.pending(s)
    }

    /// The call may still be refused, or was and is about to start again: the route says
    /// `connecting`.
    pub(super) fn holds(&self, s: &SessionStatus) -> bool {
        self.pending(s) || self.due(s)
    }

    /// The call has ended (or is ending) refused, and a fallback is left.
    pub(super) fn due(&self, s: &SessionStatus) -> bool {
        self.refusal.refused(s, false).is_some()
    }
}

impl Session {
    /// Joins a call the server may have refused (the slot says `Starting` meanwhile). When it did,
    /// falls back and connects again in its place, under the same generation and call-history
    /// entry; otherwise, or when that fails, the call ends as it would have.
    pub(super) fn retry(&self, generation: u64, handle: SessionHandle, attempt: Arc<Attempt>, retry: &Retry) {
        let mut guard = StartGuard { session: self, armed: true, last: None };
        let watch = handle.watch();
        let report = handle.join();
        let status = watch.status();
        let step = retry.refusal.refused(&status, true).filter(|_| !self.closed.load(Ordering::SeqCst));
        guard.last = Some(Box::new(status.clone()));
        let fallen = step.zip(retry.data_dir.as_deref()).map(|(step, dir)| fall_back(dir, step).map(|()| step));
        let step = match fallen {
            Some(Ok(step)) => step,
            Some(Err(e)) => {
                tracing::warn!("skydive store: the refused history could not be dropped ({:?}); the call ends", e.kind());
                return attempt.finish(&status, &report);
            }
            None => return attempt.finish(&status, &report),
        };
        let mut timings = ConnectTimings::default();
        match connect(&self.make, Plan { step: Some(step), ..retry.plan.clone() }, &mut timings) {
            Ok((handle, retry)) => {
                attempt.checkpoint(&handle.watch(), true);
                guard.armed = false;
                *self.lock() = Slot::Running { generation, handle: Box::new(handle), attempt, retry };
                self.turn.notify_all();
            }
            // The call ends as refused, as it would have with no fallback.
            Err(e) => {
                tracing::warn!(kind = e.kind(), "skydive: the call could not start again after the server refused its history");
                attempt.finish(&status, &report);
            }
        }
    }
}
