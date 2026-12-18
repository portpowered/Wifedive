//! Scopes setup commands and replies to their webview and serializes Wifedive reads and writes.

use std::io;
use std::sync::{
    Arc,
    mpsc::{self, Receiver, SyncSender},
};
use std::thread::{self, JoinHandle};
use std::time::Instant;

use portos_config::Home;
use serde_json::{Value, json};

use crate::page::Command;
use crate::portos::{Output, Portos, Problem, SetupStop, WIFEDIVE_PROVISION_ARGS};
use crate::wifedive::{self, Change};

const QUEUE_CAPACITY: usize = 8;

struct PageJob {
    from: u64,
    change: Change,
    save: Option<String>,
}

enum Job {
    Page(PageJob),
    Provision(SyncSender<io::Result<Output>>),
}

pub struct SetupCommands {
    generation: u64,
    open: bool,
    jobs: Option<Arc<SyncSender<Job>>>,
    stop: SetupStop,
    worker: Option<(JoinHandle<()>, Receiver<()>)>,
}

impl SetupCommands {
    /// # Errors
    /// The OS could not start the setup worker.
    pub fn start(
        portos: impl Portos + Send + 'static,
        home: Home,
        stop: SetupStop,
        reply: impl Fn(u64, Value) + Send + 'static,
    ) -> std::io::Result<Self> {
        let (jobs, queue) = mpsc::sync_channel::<Job>(QUEUE_CAPACITY);
        let (done, finished) = mpsc::sync_channel::<()>(0);
        let cancelled = stop.clone();
        let worker = thread::Builder::new().name("wifedive-setup".into()).spawn(move || {
            // Disconnect only as the worker exits, after its subprocess has been reaped.
            let _done = done;
            for (revision, job) in (1u64..).zip(queue) {
                if cancelled.is_cancelled() {
                    break;
                }
                match job {
                    Job::Provision(result) => {
                        let _ = result.send(portos.run(WIFEDIVE_PROVISION_ARGS));
                    }
                    Job::Page(job) => {
                        let mut state = wifedive::answer(&portos, &home, &job.change, job.save);
                        if !cancelled.is_cancelled() {
                            state["wifediveRevision"] = json!(revision);
                            reply(job.from, state);
                        }
                    }
                }
            }
            drop(portos);
        })?;
        Ok(Self { generation: 0, open: false, jobs: Some(Arc::new(jobs)), stop, worker: Some((worker, finished)) })
    }

    /// Queues startup provisioning alongside the page's reads and saves. The startup thread
    /// can wait for the result without keeping the setup worker alive during tray shutdown.
    pub fn provisioner(&self) -> impl FnOnce() -> io::Result<Output> + Send + 'static {
        let jobs = self.jobs.as_ref().map(Arc::downgrade);
        move || {
            let stopped = || io::Error::new(io::ErrorKind::Interrupted, "the Wifedive setup worker stopped");
            let (result, received) = mpsc::sync_channel(1);
            jobs.and_then(|jobs| jobs.upgrade()).ok_or_else(stopped)?.try_send(Job::Provision(result)).map_err(|error| match error {
                mpsc::TrySendError::Full(_) => io::Error::new(io::ErrorKind::WouldBlock, "the Wifedive setup queue is full"),
                mpsc::TrySendError::Disconnected(_) => stopped(),
            })?;
            received.recv().map_err(|_| stopped())?
        }
    }

    /// Begins a new window. Its IPC handler captures this number when the webview is built.
    pub fn open(&mut self) -> u64 {
        self.generation += 1;
        self.open = true;
        self.generation
    }

    pub fn close(&mut self) {
        self.open = false;
    }

    #[must_use]
    pub fn current(&self) -> Option<u64> {
        self.open.then_some(self.generation)
    }

    #[must_use]
    pub fn is_current(&self, from: u64) -> bool {
        self.current() == Some(from)
    }

    /// The Wifedive part of the initial page refresh, queued behind saves from any window.
    pub fn snapshot(&self, from: u64, reply: impl FnOnce(Value)) {
        if self.is_current(from) {
            self.enqueue(PageJob { from, change: Change::Refresh, save: None }, reply);
        }
    }

    /// Drops stale commands and queues Wifedive commands. Returns other current commands to be
    /// handled on the tray event loop. A full queue reports a refusal immediately to the page.
    #[must_use]
    pub fn dispatch(&self, from: u64, body: &str, reply: impl FnOnce(Value)) -> Option<Command> {
        if !self.is_current(from) {
            return None;
        }
        match Command::parse(body)? {
            Command::Wifedive(change, save) => {
                self.enqueue(PageJob { from, change, save }, reply);
                None
            }
            command => Some(command),
        }
    }

    fn enqueue(&self, job: PageJob, reply: impl FnOnce(Value)) {
        let Some(jobs) = &self.jobs else { return };
        if let Err(mpsc::TrySendError::Full(Job::Page(job))) = jobs.try_send(Job::Page(job)) {
            let busy = Problem::new("OVERLOADED", "WIFEDIVE_SETUP_BUSY", "Wifedive setup is busy. Try again.").to_json();
            if job.change == Change::Refresh {
                reply(json!({"wifediveRefreshError": busy}));
            } else {
                reply(json!({"save": job.save, "wifediveError": busy}));
            }
        }
    }

    /// Cancels the active CLI and discards waiting work without waiting on the event loop.
    pub fn begin_quit(&mut self) -> Instant {
        let deadline = self.stop.cancel();
        self.close();
        self.jobs = None;
        deadline
    }

    /// # Errors
    /// The setup worker could not confirm child exit or failed to stop by the tray deadline.
    pub fn shutdown(&mut self) -> Result<(), Problem> {
        let deadline = self.begin_quit();
        if let Some((worker, finished)) = self.worker.take() {
            let remaining = deadline.saturating_duration_since(Instant::now());
            if finished.recv_timeout(remaining) == Err(mpsc::RecvTimeoutError::Timeout) {
                self.stop.fail("The Wifedive setup worker did not finish within the tray's quit deadline.");
            } else if worker.join().is_err() {
                self.stop.fail("The Wifedive setup worker stopped without confirming cleanup.");
            }
        }
        self.stop.result()
    }
}

impl Drop for SetupCommands {
    fn drop(&mut self) {
        let _ = self.shutdown();
    }
}

#[cfg(test)]
mod tests;
