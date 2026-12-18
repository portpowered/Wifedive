//! The input thread and the loop's handle on it.

use super::{Config, Executor, MapSource};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, RecvTimeoutError, SyncSender, TrySendError, sync_channel};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::command::Command;
use crate::edge::{CoordEpoch, ExecReport, Execute, InputEpoch};
use crate::sink::InputSink;

/// Commands queued for the executor's thread.
const JOB_QUEUE: usize = 128;

enum Job {
    Execute(Execute),
    SpotlightBox(crate::spotlight::ShowBox),
    CancelSpotlight,
    /// Release everything held; then tell the sender, if any, that it is done.
    ReleaseAll(Option<SyncSender<()>>),
    Shutdown,
}

/// A command could not be queued.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubmitError {
    /// The queue holds 128 commands (the loop dispatches one at a time, so this is a bug).
    Full,
    /// The executor has stopped.
    Closed,
}

/// The loop's handle on the input thread.
pub struct ExecutorHandle {
    tx: SyncSender<Job>,
    epoch: InputEpoch,
    stop: Arc<AtomicBool>,
    join: Option<JoinHandle<()>>,
}

/// Starts the input thread. Reports go to `reports`; the thread ends when the handle is shut down
/// or dropped, releasing everything it holds first.
pub fn spawn<S: InputSink>(
    sink: S,
    maps: Arc<dyn MapSource>,
    epoch: InputEpoch,
    cfg: Config,
    reports: SyncSender<ExecReport>,
) -> std::io::Result<ExecutorHandle> {
    let (tx, rx): (SyncSender<Job>, Receiver<Job>) = sync_channel(JOB_QUEUE);
    let handle_epoch = epoch.clone();
    let stop = Arc::new(AtomicBool::new(false));
    let thread_stop = Arc::clone(&stop);
    let poll = cfg.idle_poll;
    let join = std::thread::Builder::new().name("skydive-input".to_owned()).spawn(move || {
        let mut exec = Executor::new(sink, maps, epoch, cfg);
        while !thread_stop.load(Ordering::Acquire) {
            match rx.recv_timeout(poll) {
                Ok(Job::SpotlightBox(show)) => exec.set_spotlight_box(show),
                Ok(Job::CancelSpotlight) => exec.search.end_batch(),
                Ok(Job::Execute(job)) => {
                    let report = exec.execute(&job);
                    if !deliver(&reports, report, &thread_stop) {
                        break;
                    }
                }
                Ok(Job::ReleaseAll(done)) => {
                    exec.release_all();
                    exec.seen = exec.epoch.get();
                    if let Some(done) = done {
                        let _ = done.try_send(());
                    }
                }
                Ok(Job::Shutdown) | Err(RecvTimeoutError::Disconnected) => break,
                Err(RecvTimeoutError::Timeout) => exec.idle_check(),
            }
        }
        // `exec` drops here and releases whatever is still held.
    })?;
    Ok(ExecutorHandle { tx, epoch: handle_epoch, stop, join: Some(join) })
}

/// Hands a report to the loop without ever blocking for good: a full channel is retried every
/// millisecond until the loop makes room or the thread is told to stop (the report is then dropped).
/// `false` means the loop is gone or the thread should end.
fn deliver(reports: &SyncSender<ExecReport>, mut report: ExecReport, stop: &AtomicBool) -> bool {
    loop {
        match reports.try_send(report) {
            Ok(()) => return true,
            Err(TrySendError::Disconnected(_)) => return false,
            Err(TrySendError::Full(r)) => {
                if stop.load(Ordering::Acquire) {
                    return false;
                }
                report = r;
                std::thread::sleep(Duration::from_millis(1));
            }
        }
    }
}

impl ExecutorHandle {
    /// Installed once before dispatch starts.
    pub fn set_spotlight_box(&self, show: crate::spotlight::ShowBox) -> std::io::Result<()> {
        self.tx.try_send(Job::SpotlightBox(show)).map_err(|_| std::io::ErrorKind::BrokenPipe.into())
    }

    /// In dispatch order, without interrupting an unrelated command or releasing its ledger.
    pub fn cancel_spotlight(&self) -> Result<(), SubmitError> {
        self.enqueue(Job::CancelSpotlight)
    }

    /// Queues a command.
    pub fn submit(&self, job: Execute) -> Result<(), SubmitError> {
        self.enqueue(Job::Execute(job))
    }

    fn enqueue(&self, job: Job) -> Result<(), SubmitError> {
        self.tx.try_send(job).map_err(|e| match e {
            TrySendError::Full(_) => SubmitError::Full,
            TrySendError::Disconnected(_) => SubmitError::Closed,
        })
    }

    /// Queues a command stamped with the input epoch as it is now.
    pub fn execute(&self, id: impl Into<String>, cmd: Command, epoch: CoordEpoch) -> Result<(), SubmitError> {
        self.submit(Execute { id: id.into(), cmd, epoch, input_epoch: self.epoch.get() })
    }

    /// `computer.stop`, hangup, close, lock or a session switch: stops the command in flight and
    /// every queued one (they end `Interrupted`) and releases everything held.
    pub fn release_all(&self) {
        self.epoch.bump();
        // If the queue is full the idle check releases it as soon as the queue drains.
        let _ = self.tx.try_send(Job::ReleaseAll(None));
    }

    /// The same, and a receiver that hears once the thread has released everything: a caller about
    /// to lose the machine (the computer going to sleep) waits on it for as long as it can. The
    /// receiver hangs up without a word if the thread ends before it runs the job (its end releases
    /// everything held).
    ///
    /// # Errors
    /// `Closed`: the thread has already ended, and released everything on its way out. `Full`: the
    /// job could not be queued (the idle check releases once the queue drains).
    pub fn release_all_acked(&self) -> Result<Receiver<()>, SubmitError> {
        self.epoch.bump();
        let (done, heard) = sync_channel(1);
        self.tx.try_send(Job::ReleaseAll(Some(done))).map_err(|e| match e {
            TrySendError::Full(_) => SubmitError::Full,
            TrySendError::Disconnected(_) => SubmitError::Closed,
        })?;
        Ok(heard)
    }

    /// Releases everything and ends the thread, waiting for it.
    pub fn shutdown(mut self) {
        self.stop_thread();
    }

    fn stop_thread(&mut self) {
        // The flag ends the thread whatever it is blocked on; the queued job only makes it quicker.
        self.stop.store(true, Ordering::Release);
        self.epoch.bump();
        let _ = self.tx.try_send(Job::Shutdown);
        if let Some(j) = self.join.take() {
            let _ = j.join();
        }
    }
}

impl Drop for ExecutorHandle {
    fn drop(&mut self) {
        if self.join.is_some() {
            self.stop_thread();
        }
    }
}
