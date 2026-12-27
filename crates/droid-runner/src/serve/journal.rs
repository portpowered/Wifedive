//! What happened in the run, kept until it is written to the agent's folder.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use droid_devices::{CommandLog, CommandOutcome};
use droid_moves::HoldNews;

use super::folder::{Command, Event, EventKind, Folder, Outcome};
use super::time::RunTime;

/// The most events kept while they cannot be written.
const KEPT_MAX: usize = 20_000;

struct State {
    last: u64,
    unwritten: Vec<Event>,
    /// While a macro is held: how many commands it took that worked.
    held: Option<u32>,
}

/// The run's log of events, numbered from 1. Clones share it.
#[derive(Clone)]
pub struct Journal {
    session: String,
    run: u64,
    time: RunTime,
    state: Arc<Mutex<State>>,
}

impl Journal {
    #[must_use]
    pub fn new(session: &str, run: u64, time: RunTime) -> Journal {
        Journal {
            session: session.to_owned(),
            run,
            time,
            state: Arc::new(Mutex::new(State { last: 0, unwritten: Vec::new(), held: None })),
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Notes something, about task `task` when there is one.
    pub fn note(&self, kind: EventKind, summary: impl Into<String>, task: Option<&str>) {
        self.add(kind, summary.into(), task, None);
    }

    fn add(&self, kind: EventKind, summary: String, task: Option<&str>, command: Option<Command>) {
        let occurred_at = self.time.stamp();
        let mut state = self.state();
        if state.unwritten.len() >= KEPT_MAX {
            // The numbers of what is lost show as a gap.
            state.unwritten.remove(0);
        }
        state.last += 1;
        let sequence = state.last;
        state.unwritten.push(Event {
            session_id: self.session.clone(),
            run_number: self.run,
            sequence,
            occurred_at,
            kind,
            summary,
            task_id: task.map(str::to_owned),
            command,
        });
    }

    /// Notes the start and the end of a macro that is held, with how often it was repeated: its moves
    /// would fill the log.
    pub fn holds(&self) -> impl Fn(HoldNews) + Send + 'static {
        let journal = self.clone();
        move |news| {
            let summary = match news {
                HoldNews::Started { name, every } => {
                    journal.state().held = Some(0);
                    format!("{name} is repeated every {} s", every.as_secs_f64())
                }
                HoldNews::Ended { name, passes, why } => {
                    let commands = journal.state().held.take().unwrap_or(0);
                    format!("{name} was repeated {passes} times, with {commands} commands that worked: {why}")
                }
            };
            journal.add(EventKind::DeviceCommand, summary, None, None);
        }
    }

    /// Notes every message sent to the device, but only counts the moves of a macro that is held.
    #[must_use]
    pub fn commands(&self) -> CommandLog {
        let journal = self.clone();
        Arc::new(move |interface: &str, message: &str, outcome: CommandOutcome| {
            if outcome == CommandOutcome::Succeeded
                && matches!(message, "step-ptz" | "move" | "move-batch")
                && let Some(commands) = &mut journal.state().held
            {
                *commands += 1;
                return;
            }
            let (outcome, code, how) = match outcome {
                CommandOutcome::Succeeded => (Outcome::Succeeded, None, "worked"),
                CommandOutcome::Failed(code) => (Outcome::Failed, code, "failed"),
                CommandOutcome::Refused(code) => (Outcome::Refused, Some(code), "was refused"),
                CommandOutcome::Unknown => (Outcome::OutcomeUnknown, None, "may have worked"),
            };
            let command = Command { namespace: interface.to_owned(), name: message.to_owned(), outcome, code };
            journal.add(EventKind::DeviceCommand, format!("{message} {how}"), None, Some(command));
        })
    }

    /// The number of the last event.
    #[must_use]
    pub fn last(&self) -> u64 {
        self.state().last
    }

    /// Writes what is not written yet to `folder`. What cannot be written is kept for the next time.
    pub fn write(&self, folder: &Folder) {
        let events = std::mem::take(&mut self.state().unwritten);
        if let Err(e) = folder.write_events(&events) {
            tracing::warn!(error = %e, "the events could not be written; they are kept");
            let mut state = self.state();
            let newer = std::mem::replace(&mut state.unwritten, events);
            state.unwritten.extend(newer);
        }
    }
}
