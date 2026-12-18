//! W21's thread (plan §9.4): it takes events from a bounded channel into [`Pace`], and sends what
//! [`Pace`] says is due. Recording never waits on it: a full channel drops the event. Before each
//! request it reads the files again: an opt-out the daemon wrote, or a `client_id` that has gone
//! (statistics were turned off), drops everything waiting. Each request's events are added to the
//! local log once the request is done (taken, or dropped after its retry).
//!
//! A request under way is given up at once, its connection closed, when a call is asked for (it
//! is tried once more after the call, at the pace: it may have reached the server, so it counts
//! as a try) or the worker stops. Stopping has one deadline, [`EXIT_TIMEOUT`]
//! from [`Running::finish`]: the one request at exit is sent within it or not at all, the HTTP
//! client's making included, so nothing is sent once `finish` has returned.

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::Value;

use super::event::{Common, Event};
use super::files::Files;
use super::pace::{ATTEMPTS, Batch, Client, Pace, QUEUE};
use super::post::{Outcome, Post, Stop};

/// How long one request may take while the worker runs.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(3);
/// The deadline of stopping, from [`Running::finish`]: the one request at exit, with no second
/// try, is done by then or not sent. The instance's shutdown timeout (5 s, `plugin.toml`) also has
/// to end a call.
pub const EXIT_TIMEOUT: Duration = Duration::from_secs(1);
/// How long finishing waits for the thread past the deadline (it only writes the local log
/// then); a thread still not done is left to end on its own, and sends nothing more.
const JOIN_MARGIN: Duration = Duration::from_millis(500);
const THREAD: &str = "wifedive-analytics";
/// Wakes the channel has room for besides the events.
const WAKES: usize = 8;

enum Msg {
    Event(Client, Event),
    /// Look at the hold again.
    Wake,
}

/// What the thread shares with [`Running`].
#[derive(Default)]
struct Shared {
    held: AtomicBool,
    discard: AtomicBool,
    /// Events queued, in the channel or waiting in [`Pace`]: at most [`QUEUE`] in all.
    queued: AtomicUsize,
    /// Set by [`Running::finish`]: stopping, and by when.
    deadline: Mutex<Option<Instant>>,
    /// Wakes a request under way to look at the hold and the deadline.
    woken: tokio::sync::Notify,
}

impl Shared {
    fn held(&self) -> bool {
        self.held.load(Ordering::Acquire)
    }

    fn deadline(&self) -> Option<Instant> {
        *self.deadline.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

/// What the thread reads besides its channel.
struct Ctx<'a> {
    files: Files,
    /// The stored `client_id` the thread started with.
    stored: String,
    common: Common,
    shared: Arc<Shared>,
    now: &'a dyn Fn() -> Instant,
}

/// The running sender. Dropping it ends the thread after the request at exit, and joins it.
pub struct Running {
    tx: Option<SyncSender<Msg>>,
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    /// Disconnects when the thread has ended.
    done: Receiver<()>,
}

impl Running {
    /// Deletion must neither flush old events nor let an in-flight post recreate the log
    /// after it has been removed. Unlike shutdown, wait for the last writer to exit.
    pub(super) fn discard(mut self) {
        self.shared.discard.store(true, Ordering::Release);
        if let Some(thread) = self.finish() {
            let _ = thread.join();
        }
    }

    /// Starts the thread, sending with `post` for `stored`, at most one request per `interval`.
    ///
    /// # Errors
    /// The OS could not start the thread (`post` is then dropped, which waits for nothing).
    pub fn spawn(post: Box<dyn Post>, files: Files, stored: String, interval: Duration) -> std::io::Result<Self> {
        // Room for every event the count lets in, and for wakes.
        let (tx, rx) = std::sync::mpsc::sync_channel(QUEUE + WAKES);
        let (done_tx, done) = std::sync::mpsc::sync_channel::<()>(0);
        let shared = Arc::new(Shared::default());
        let thread_shared = Arc::clone(&shared);
        let thread = std::thread::Builder::new().name(THREAD.into()).spawn(move || {
            let _done = done_tx;
            let ctx = Ctx { files, stored, common: Common::here(), shared: thread_shared, now: &Instant::now };
            run(&rx, post, &ctx, interval);
        })?;
        Ok(Self { tx: Some(tx), shared, thread: Some(thread), done })
    }

    /// Queues `event` for `client`; dropped when [`QUEUE`] events already wait.
    pub fn record(&self, client: Client, event: Event) {
        let Some(tx) = &self.tx else { return };
        if self.shared.queued.fetch_add(1, Ordering::AcqRel) >= QUEUE {
            self.shared.queued.fetch_sub(1, Ordering::AcqRel);
            return tracing::debug!("usage statistics: the queue is full; an event was dropped");
        }
        if let Err(TrySendError::Full(_) | TrySendError::Disconnected(_)) = tx.try_send(Msg::Event(client, event)) {
            self.shared.queued.fetch_sub(1, Ordering::AcqRel);
        }
    }

    /// Events queued, in the channel or waiting.
    #[cfg(test)]
    pub(super) fn queued(&self) -> usize {
        self.shared.queued.load(Ordering::Acquire)
    }

    /// While held (a session runs or is starting), nothing is sent, and a request under way is
    /// given up (it goes again later).
    pub fn hold(&self, held: bool) {
        self.shared.held.store(held, Ordering::Release);
        self.shared.woken.notify_waiters();
        if let Some(tx) = &self.tx {
            // A full channel wakes the thread anyway.
            let _ = tx.try_send(Msg::Wake);
        }
    }

    /// Stops: a request under way is given up, the request at exit is sent by [`EXIT_TIMEOUT`]
    /// from now or not at all, and the thread is joined, waiting at most for that deadline and a
    /// margin. Returns a still-running thread's handle if the join would exceed that bound.
    pub fn finish(&mut self) -> Option<JoinHandle<()>> {
        let thread = self.thread.take()?;
        *self.shared.deadline.lock().unwrap_or_else(PoisonError::into_inner) = Some(Instant::now() + EXIT_TIMEOUT);
        self.shared.woken.notify_waiters();
        self.tx = None;
        match self.done.recv_timeout(EXIT_TIMEOUT + JOIN_MARGIN) {
            Err(RecvTimeoutError::Timeout) => {
                tracing::warn!("usage statistics: the request at exit did not end in time; left to end");
                return Some(thread);
            }
            Ok(()) | Err(RecvTimeoutError::Disconnected) => drop(thread.join()),
        }
        None
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        drop(self.finish());
    }
}

/// Until the channel closes; then the one request at exit.
fn run(rx: &Receiver<Msg>, mut post: Box<dyn Post>, ctx: &Ctx<'_>, interval: Duration) {
    let mut pace = Pace::new(interval);
    let shared = &*ctx.shared;
    let held = || shared.held();
    // An ordinary request gives up for a call asked for, or for stopping.
    let ordinary = || shared.held() || shared.deadline().is_some();
    let ordinary = Stop::new(&shared.woken, &ordinary);
    loop {
        pace.hold(held());
        let got = match pace.wait((ctx.now)()) {
            None => rx.recv().map_err(|_| RecvTimeoutError::Disconnected),
            Some(wait) => rx.recv_timeout(wait),
        };
        match got {
            Ok(Msg::Event(client, event)) => {
                if !pace.push(client, event) {
                    ctx.shared.queued.fetch_sub(1, Ordering::AcqRel);
                }
            }
            Ok(Msg::Wake) | Err(RecvTimeoutError::Timeout) => {}
            Err(RecvTimeoutError::Disconnected) => break,
        }
        if shared.deadline().is_some() {
            break; // stopping: what is still in the channel goes in the request at exit
        }
        send_due(&mut pace, post.as_mut(), ctx, &ordinary);
    }
    if shared.discard.load(Ordering::Acquire) {
        return;
    }
    while let Ok(msg) = rx.try_recv() {
        if let Msg::Event(client, event) = msg
            && !pace.push(client, event)
        {
            shared.queued.fetch_sub(1, Ordering::AcqRel);
        }
    }
    // One request at exit, whatever the hold, with no second try, by the deadline of stopping.
    let deadline = shared.deadline().unwrap_or_else(|| Instant::now() + EXIT_TIMEOUT);
    if let Some(batch) = pace.last_batch() {
        let mut once = batch;
        once.attempts = ATTEMPTS.saturating_sub(1);
        let never = || false;
        send(&mut pace, once, post.as_mut(), ctx, (deadline, &Stop::new(&shared.woken, &never)));
    }
}

fn send_due(pace: &mut Pace, post: &mut dyn Post, ctx: &Ctx<'_>, stop: &Stop<'_>) {
    pace.hold(ctx.shared.held());
    if let Some(batch) = pace.due((ctx.now)()) {
        // Look again just before the request: a call that started meanwhile has the network to itself.
        if ctx.shared.held() {
            pace.restore(batch);
        } else {
            send(pace, batch, post, ctx, ((ctx.now)() + REQUEST_TIMEOUT, stop));
        }
    }
}

/// Sends `batch`, unless statistics were turned off meanwhile (an opt-out, or the stored
/// `client_id` gone: everything waiting is dropped, pings included); logs it once it is done. A
/// request not sent goes back first in line, its try not counted; one given up under way may have
/// reached the server, so it counts as a failed try.
fn send(pace: &mut Pace, batch: Batch, post: &mut dyn Post, ctx: &Ctx<'_>, (deadline, stop): (Instant, &Stop<'_>)) {
    let before = pace.waiting() + batch.events.len();
    let off = ctx.files.opted_out().is_some() || ctx.files.client_id().as_deref() != Some(ctx.stored.as_str());
    if off {
        pace.clear();
    } else {
        let client_id = match &batch.client {
            Client::Stored => ctx.stored.clone(),
            Client::Fresh(id) => id.clone(),
        };
        let events: Vec<Value> = batch.events.iter().map(|e| e.to_json(&ctx.common)).collect();
        let ok = match post.post(&client_id, &events, deadline, stop) {
            Outcome::NotSent => {
                pace.restore(batch);
                return;
            }
            outcome => outcome == Outcome::Taken,
        };
        if ok || batch.attempts.saturating_add(1) >= ATTEMPTS {
            // A ping's `client_id` is never stored, so the log does not keep it either.
            let logged = matches!(batch.client, Client::Stored).then_some(client_id.as_str());
            if ctx.files.log_sent(logged, &events, ok).is_err() {
                tracing::debug!("usage statistics: the log of sent events could not be written");
            }
        }
        pace.sent((ctx.now)(), batch, ok);
    }
    ctx.shared.queued.fetch_sub(before.saturating_sub(pace.waiting()), Ordering::AcqRel);
}

#[cfg(test)]
mod tests;
