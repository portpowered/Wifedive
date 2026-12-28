//! Reports to Port OS on a thread of its own, so that a slow answer never holds up the run.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Condvar, Mutex, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_cloud::agent_runs::{ControlPlane, Directions, Exit, Report, RunCallError, RunStatus};

use super::time::RunTime;

/// How often the run reports when nothing changes.
const EVERY: Duration = Duration::from_secs(2);
/// How often it reports while the device plays, sings or moves. The answers say that a person takes over
/// or ends the session, and what they hear or see has to stop within a second of that.
const EVERY_WHILE_ACTIVE: Duration = Duration::from_millis(250);
/// How long the last report waits for the one before it.
const LAST_WAIT: Duration = Duration::from_secs(1);
/// How often the last report is tried.
const LAST_TRIES: u32 = 3;

struct State {
    status: RunStatus,
    /// The status changed since the last report.
    changed: bool,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    /// The device plays, sings or moves. Not part of the state: the run tells it on every turn, and must not wait for that.
    active: AtomicBool,
    wake: Condvar,
}

/// The reporting thread. What Port OS answers comes out of [`Reporter::answers`].
pub struct Reporter {
    shared: Arc<Shared>,
    control: Arc<dyn ControlPlane>,
    time: RunTime,
    pub answers: Receiver<Result<Directions, RunCallError>>,
    thread: Option<JoinHandle<()>>,
}

impl Reporter {
    /// Reports `STARTING` at once, then every two seconds, more often while the device is [active](Reporter::active), and
    /// whenever the status changes.
    ///
    /// # Errors
    /// The thread could not be started.
    pub fn start(control: Arc<dyn ControlPlane>, time: RunTime) -> std::io::Result<Reporter> {
        let shared = Arc::new(Shared {
            state: Mutex::new(State { status: RunStatus::Starting, changed: false, stopped: false }),
            active: AtomicBool::new(false),
            wake: Condvar::new(),
        });
        let (tx, answers) = channel();
        let thread = {
            let (shared, control, time) = (Arc::clone(&shared), Arc::clone(&control), time.clone());
            std::thread::Builder::new().name("droid-reports".into()).spawn(move || run(&shared, control.as_ref(), &time, &tx))?
        };
        Ok(Reporter { shared, control, time, answers, thread: Some(thread) })
    }

    /// Reports `status` from now on; at once when it is another one.
    pub fn say(&self, status: RunStatus) {
        let mut state = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        if state.status != status {
            state.status = status;
            state.changed = true;
            self.shared.wake.notify_all();
        }
    }

    /// Whether the device plays, sings or moves now.
    pub fn active(&self, active: bool) {
        if self.shared.active.swap(active, Ordering::AcqRel) != active {
            // With the lock, or the reporter could begin to wait just after this.
            let _state = self.shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            self.shared.wake.notify_all();
        }
    }

    fn stop(&mut self) {
        self.shared.state.lock().unwrap_or_else(PoisonError::into_inner).stopped = true;
        self.shared.wake.notify_all();
        if let Some(thread) = self.thread.take() {
            // A report that hangs is not worth the last seconds a container is given.
            let deadline = Instant::now() + LAST_WAIT;
            while !thread.is_finished() && Instant::now() < deadline {
                std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
            }
        }
    }

    /// Ends the reports with `exit`, tried a few times.
    pub fn exited(mut self, exit: Exit) {
        self.stop();
        let report = Report { status: RunStatus::Exited, exit: Some(exit) };
        for left in (0..LAST_TRIES).rev() {
            match self.control.report(&report) {
                Err(e @ RunCallError::Unavailable(_)) if left > 0 => {
                    tracing::warn!(error = %e, "the last report did not arrive; trying again");
                    self.time.sleep(Duration::from_secs(1));
                }
                Err(e) => {
                    tracing::warn!(error = %e, "the last report was not taken");
                    return;
                }
                Ok(_) => return,
            }
        }
    }
}

impl Drop for Reporter {
    fn drop(&mut self) {
        self.stop();
    }
}

fn run(shared: &Shared, control: &dyn ControlPlane, time: &RunTime, tx: &Sender<Result<Directions, RunCallError>>) {
    loop {
        let status = {
            let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
            if state.stopped {
                return;
            }
            state.changed = false;
            state.status
        };
        let sent = time.now();
        if tx.send(control.report(&Report { status, exit: None })).is_err() {
            return;
        }
        let mut state = shared.state.lock().unwrap_or_else(PoisonError::into_inner);
        while !state.changed && !state.stopped {
            let every = if shared.active.load(Ordering::Acquire) { EVERY_WHILE_ACTIVE } else { EVERY };
            let Some(left) = (sent + every).checked_sub(time.now()).filter(|d| !d.is_zero()) else { break };
            let wait = time.block_for(left);
            state = shared.wake.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}
