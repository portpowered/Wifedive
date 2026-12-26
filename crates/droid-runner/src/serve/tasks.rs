//! The agent's tasks, what the model is told about people, and the name it picks: typed on the MOVE
//! line, because the panel has no other place for text that every run shows.

use portos_cloud::agent_runs::{AgentTask, TaskStatus};

use super::folder::SavedTask;

/// The most tasks of earlier runs a save goes on carrying, the newest ones.
const SETTLED_MAX: usize = 100;
/// The longest name an agent may give itself.
const NAME_MAX: usize = 30;

/// A task as the run knows it. The model is told `number`: short, and the same for the whole run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub number: usize,
    pub id: String,
    pub text: String,
    pub status: TaskStatus,
}

impl Task {
    #[must_use]
    pub fn open(&self) -> bool {
        matches!(self.status, TaskStatus::Queued | TaskStatus::InProgress)
    }

    /// The task as the model reads it.
    #[must_use]
    pub fn line(&self) -> String {
        format!("Task {}: {}", self.number, self.text)
    }
}

/// Every task the run has seen, and how each stands.
#[derive(Debug, Default)]
pub struct Tasks {
    all: Vec<Task>,
    /// How earlier runs left theirs. Port OS copies that over within a minute, so until then it may
    /// still list a finished task as open.
    settled: Vec<SavedTask>,
}

impl Tasks {
    #[must_use]
    pub fn after(saved: Vec<SavedTask>) -> Tasks {
        let mut settled: Vec<SavedTask> =
            saved.into_iter().filter(|t| matches!(t.status, TaskStatus::Done | TaskStatus::Dropped)).collect();
        settled.drain(..settled.len().saturating_sub(SETTLED_MAX));
        Tasks { all: Vec::new(), settled }
    }

    /// Takes the open tasks Port OS lists. Returns the tasks it no longer does, which somebody
    /// called off.
    pub fn listed(&mut self, open: &[AgentTask]) -> Vec<Task> {
        for task in open {
            let known = self.all.iter().any(|t| t.id == task.id) || self.settled.iter().any(|t| t.id == task.id);
            if !known && matches!(task.status, TaskStatus::Queued | TaskStatus::InProgress) {
                self.all.push(Task {
                    number: self.all.len() + 1,
                    id: task.id.clone(),
                    text: task.text.clone(),
                    status: TaskStatus::Queued,
                });
            }
        }
        let gone = |t: &Task| t.open() && !open.iter().any(|o| o.id == t.id && !matches!(o.status, TaskStatus::Done | TaskStatus::Dropped));
        let mut called_off = Vec::new();
        for task in self.all.iter_mut().filter(|t| gone(t)) {
            task.status = TaskStatus::Dropped;
            called_off.push(task.clone());
        }
        called_off
    }

    /// The tasks still to do.
    pub fn open(&self) -> impl Iterator<Item = &Task> {
        self.all.iter().filter(|t| t.open())
    }

    /// The first task the model has not been told about.
    #[must_use]
    pub fn next(&self) -> Option<Task> {
        self.all.iter().find(|t| t.status == TaskStatus::Queued).cloned()
    }

    /// The model was told about task `number`.
    pub fn started(&mut self, number: usize) {
        if let Some(t) = self.all.iter_mut().find(|t| t.number == number && t.status == TaskStatus::Queued) {
            t.status = TaskStatus::InProgress;
        }
    }

    /// The model is through with every task it was told about. Returns them.
    pub fn finished(&mut self) -> Vec<Task> {
        let mut done = Vec::new();
        for task in self.all.iter_mut().filter(|t| t.status == TaskStatus::InProgress) {
            task.status = TaskStatus::Done;
            done.push(task.clone());
        }
        done
    }

    /// Every task's state, for a save: this run's, and what earlier ones settled.
    #[must_use]
    pub fn saved(&self) -> Vec<SavedTask> {
        let mine = self.all.iter().map(|t| SavedTask { id: t.id.clone(), status: t.status, note: None });
        self.settled.iter().cloned().chain(mine).collect()
    }
}

/// Reads a line the model entered: `None` when it is not a name, else the name it picked or what is
/// wrong with it.
pub fn read_name(line: &str, may_pick: bool) -> Option<Result<String, String>> {
    let line = line.trim();
    let (word, name) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    if !word.eq_ignore_ascii_case("name") {
        return None;
    }
    if !may_pick {
        return Some(Err("you have a name already".into()));
    }
    let name = name.trim();
    let fits = (1..=NAME_MAX).contains(&name.chars().count())
        && name.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\''))
        && name.chars().any(char::is_alphabetic);
    Some(if fits { Ok(name.to_owned()) } else { Err(format!("a name is up to {NAME_MAX} letters, digits and spaces")) })
}

/// How the model is told to behave, after the guide to its device.
#[must_use]
pub fn behavior(speaks: bool, hears: bool) -> String {
    let mut text = if hears {
        "People tell you what to do in messages, and by talking to you: you hear what your microphone hears. Do what they ask. \
         You may also hear your own voice, a TV, or people who talk to each other: do \
         not answer that or act on it. "
    } else {
        "People tell you what to do in messages. Your microphone is off: you hear nothing. "
    }
    .to_owned();
    if hears && speaks {
        text.push_str("Answer who talks to you. ");
    }
    text.push_str(if speaks {
        "You have a voice: what you write inside the picture with your text tool (text1) is said aloud in English, for whoever is \
         near you. Speak in one or two short plain sentences at a time (what is past 300 characters is not said), and write \
         nothing there that is not meant to be heard."
    } else {
        "You cannot speak."
    });
    text
}

/// What a model that hears is always told. It acts on what it hears itself, so nothing but these words makes
/// a spoken stop work, and the owner's own text must not lose them.
pub const OBEY_STOP: &str = "If somebody says stop, press Esc at once.";

/// What every model is told, whatever the owner wrote: ending the session is nothing it can guess, nor do
/// unasked.
pub const END_WHEN_ASKED: &str = "If you are asked to end the session or to switch yourself off, click End session, then click it again. \
                                  Never do that unasked: being told to stop is not a reason.";

/// What a model without a name is told.
pub const PICK_A_NAME: &str = "You have no name yet: pick a short friendly one now. To take it, click the MOVE line, type it as \
                               `name Rover` and press Enter.";

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_does_what_it_hears_and_answers_when_it_hears_and_speaks() {
        for (speaks, hears) in [(true, true), (true, false), (false, true), (false, false)] {
            let words = behavior(speaks, hears);
            assert_eq!(words.contains("Answer who talks to you"), speaks && hears, "{speaks} {hears}");
            for said in ["by talking to you", "your own voice, a TV"] {
                assert_eq!(words.contains(said), hears, "{said}: {speaks} {hears}");
            }
            assert_eq!(words.contains("You cannot speak"), !speaks, "{speaks} {hears}");
        }
    }

    #[test]
    fn a_model_is_not_told_to_wait_for_tasks_or_to_report_on_them() {
        for (speaks, hears) in [(true, true), (true, false), (false, true), (false, false)] {
            let words = format!("{} {PICK_A_NAME}", behavior(speaks, hears));
            for rule in ["task", "done", "drop", "`tell", "stay still", "wait"] {
                assert!(!words.contains(rule), "{rule} in {words}");
            }
        }
    }

    fn asked(id: &str, status: TaskStatus) -> AgentTask {
        AgentTask { id: id.into(), text: format!("do {id}"), status, note: None }
    }

    #[test]
    fn a_task_is_told_once_finished_and_saved() {
        let mut tasks = Tasks::default();
        let open = [asked("a", TaskStatus::Queued), asked("b", TaskStatus::Queued)];
        assert_eq!(tasks.listed(&open), []);
        let first = tasks.next().unwrap();
        assert_eq!(first.line(), "Task 1: do a");
        tasks.started(1);
        assert_eq!(tasks.next().unwrap().id, "b");
        assert_eq!(tasks.finished().iter().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["a"], "not one it was not told about");
        assert_eq!(tasks.finished(), [], "once");
        tasks.listed(&open);
        assert_eq!(tasks.open().count(), 1, "Port OS lists a settled task until it has read the save");
        assert_eq!(tasks.saved().iter().map(|t| t.status).collect::<Vec<_>>(), [TaskStatus::Done, TaskStatus::Queued]);
    }

    #[test]
    fn a_task_nobody_lists_any_more_was_called_off() {
        let mut tasks = Tasks::default();
        tasks.listed(&[asked("a", TaskStatus::Queued)]);
        tasks.started(1);
        assert_eq!(tasks.listed(&[]).len(), 1);
        assert_eq!(tasks.listed(&[]).len(), 0, "told once");
        assert_eq!(tasks.open().count(), 0);
    }

    #[test]
    fn what_an_earlier_run_settled_is_not_done_again_and_what_it_left_is() {
        let saved = |id: &str, status| SavedTask { id: id.into(), status, note: None };
        let mut tasks = Tasks::after(vec![saved("a", TaskStatus::Done), saved("b", TaskStatus::InProgress)]);
        tasks.listed(&[asked("a", TaskStatus::InProgress), asked("b", TaskStatus::InProgress)]);
        assert_eq!(tasks.open().map(|t| t.id.as_str()).collect::<Vec<_>>(), ["b"]);
        assert_eq!(tasks.next().unwrap().id, "b", "the new call is told about it");
        assert_eq!(tasks.saved().len(), 2);
    }

    #[test]
    fn other_lines_are_moves_and_a_name_is_checked() {
        for line in ["F1 L90", "@dance", "", "forward", "done 1", "names"] {
            assert_eq!(read_name(line, true), None, "{line}");
        }
        assert_eq!(read_name(" Name  Mr Dusty ", true), Some(Ok("Mr Dusty".into())));
        for bad in ["name", "name <b>", "name 12", &format!("name {}", "x".repeat(31))] {
            assert!(read_name(bad, true).unwrap().is_err(), "{bad}");
        }
        assert!(read_name("name Rover", false).unwrap().is_err());
    }
}
