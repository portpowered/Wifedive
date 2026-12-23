//! A call whose saved history the server refuses starts again at once, under the same generation
//! and call-history entry ([`portos_skydive_session::edge::store::fallback`] has the server's
//! behaviour). The first retry offers the saved tasks and files without the items, the second
//! starts fresh; a third refusal ends the call as any server close does.
//!
//! The route says `connecting` throughout: a call that may still be refused is not reported open
//! while [`RefusalWatch::pending`] (its history frames have not been out long enough, or the server
//! has not had time to ask for them), and `say` waits as long, so no text goes to a call the
//! server is about to end. Only a call a refusal would retry waits; a first install's does not.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::Ordering;
use std::sync::mpsc::SyncSender;
use std::time::Duration;

use portos_jsonrpc::RpcError;
use portos_skydive_session::edge::store::StoreNotice;
use portos_skydive_session::edge::store::fallback::{Fallback, fall_back};
use portos_skydive_session::session::{self, RefusalWatch, SessionHandle, SessionStatus};
use portos_skydive_transport::connect::ConnectTimings;

use super::history::Attempt;
use super::{MakeDeps, Session, Slot, StartGuard};

/// How often a waiter looks again while a call may still be refused (the frames are no UI change).
pub(super) const LOOK: Duration = Duration::from_millis(20);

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
