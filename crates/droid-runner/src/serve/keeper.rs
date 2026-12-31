//! Writing to the agent's folder, on a thread of its own: the folder is a bucket behind a network, and
//! the run must be able to stop the device while a write takes its time.

use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::time::Duration;

use droid_model::{Model, Stop};

use super::folder::{EventKind, Folder, SavedState};
use super::journal::Journal;

/// How long the run waits for a job. Most take less; a longer one goes on by itself.
const GRACE: Duration = Duration::from_millis(100);

type Job = Box<dyn FnOnce(&mut Folder) + Send>;

/// The thread that writes. It does one job after the other.
pub struct Keeper {
    jobs: Sender<Job>,
    done: Receiver<()>,
    left: usize,
    stop: Stop,
}

impl Keeper {
    /// A keeper of `folder`.
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn start(mut folder: Folder, stop: Stop) -> std::io::Result<Keeper> {
        let (jobs, todo) = channel::<Job>();
        let (tell, done) = channel();
        std::thread::Builder::new().name("droid-keeper".into()).spawn(move || {
            while let Ok(job) = todo.recv() {
                if catch_unwind(AssertUnwindSafe(|| job(&mut folder))).is_err() {
                    tracing::error!("a write to the agent's folder hit a bug");
                }
                if tell.send(()).is_err() {
                    return;
                }
            }
        })?;
        Ok(Keeper { jobs, done, left: 0, stop })
    }

    /// Whether everything asked for is done.
    pub fn idle(&mut self) -> bool {
        self.left -= self.done.try_iter().count().min(self.left);
        self.left == 0
    }

    /// Does `job` after those before it, waiting a moment for it.
    pub fn run(&mut self, job: impl FnOnce(&mut Folder) + Send + 'static) {
        let waits = self.idle();
        self.queue(job);
        // Shutdown waits for the whole queue against one deadline. A grace period per write
        // could otherwise add time even after that deadline, especially for the final events.
        if waits && self.left != 0 && !self.stop.is_stopped() && self.done.recv_timeout(GRACE).is_ok() {
            self.left -= 1;
        }
    }

    /// Never wait on a viewer thread while handling a stop or takeover.
    pub fn queue(&mut self, job: impl FnOnce(&mut Folder) + Send + 'static) {
        if self.jobs.send(Box::new(job)).is_err() {
            tracing::error!("nothing can be written any more: the thread for it is gone");
            return;
        }
        self.left += 1;
    }

    /// Writes the events that are not written yet.
    pub fn events(&mut self, journal: &Journal) {
        let journal = journal.clone();
        self.run(move |folder| journal.write(folder));
    }

    /// Writes a save made at `stamp`, with what the model remembers in `memory`. One that fails is
    /// noted; the one before it stands.
    pub fn save(&mut self, model: &Arc<dyn Model>, memory: PathBuf, state: SavedState, stamp: String, journal: &Journal) {
        let (model, journal) = (Arc::clone(model), journal.clone());
        self.run(move |folder| {
            let conversation = model.export(&memory).unwrap_or_else(|e| {
                tracing::warn!(error = %e, "the model's memory could not be read; the tasks are saved without it");
                None
            });
            match folder.save(state, conversation.as_deref(), &stamp) {
                Ok(()) => journal.note(EventKind::HistorySaved, "Memory saved", None),
                Err(e) => {
                    tracing::warn!(error = %e, "a save could not be written");
                    journal.note(EventKind::Error, "Memory could not be saved", None);
                }
            }
        });
    }
}
