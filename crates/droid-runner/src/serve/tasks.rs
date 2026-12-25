//! The agent's tasks, and the few words the model has for talking about them: typed on the MOVE
//! line, because the model has no voice and the panel has no other place for text that every run
//! shows.

use portos_cloud::agent_runs::{AgentTask, TaskStatus};

use super::folder::SavedTask;

/// The most tasks of earlier runs a save goes on carrying, the newest ones.
const SETTLED_MAX: usize = 100;
/// The longest note or message kept.
const TEXT_MAX: usize = 500;
/// The longest name an agent may give itself.
const NAME_MAX: usize = 30;

/// A task as the run knows it. The model is told `number`: short, and the same for the whole run.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Task {
    pub number: usize,
    pub id: String,
    pub text: String,
    pub status: TaskStatus,
    pub note: Option<String>,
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
                    note: None,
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

    /// The model was told about task `number`, and may have settled it already.
    pub fn started(&mut self, number: usize) {
        if let Some(t) = self.all.iter_mut().find(|t| t.number == number && t.status == TaskStatus::Queued) {
            t.status = TaskStatus::InProgress;
        }
    }

    /// The model has settled task `number`; the task, or what to tell the model.
    fn settle(&mut self, number: &str, status: TaskStatus, note: &str) -> Result<Task, String> {
        let found = number.parse().ok().and_then(|n: usize| self.all.iter_mut().find(|t| t.number == n));
        let task = found.ok_or_else(|| format!("there is no task {}", clip(number, 20)))?;
        if !task.open() {
            return Err(format!("task {} is settled already", task.number));
        }
        task.status = status;
        task.note = (!note.is_empty()).then(|| clip(note, TEXT_MAX));
        Ok(task.clone())
    }

    /// Every task's state, for a save: this run's, and what earlier ones settled.
    #[must_use]
    pub fn saved(&self) -> Vec<SavedTask> {
        let mine = self.all.iter().map(|t| SavedTask { id: t.id.clone(), status: t.status, note: t.note.clone() });
        self.settled.iter().cloned().chain(mine).collect()
    }
}

/// Something the model said about its work.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Said {
    /// It settled this task.
    Settled(Task),
    /// A message for whoever is watching.
    Tell(String),
    /// The name it picked.
    Name(String),
}

/// Reads a line the model entered: `None` when it is not about its work, else what it said or what
/// is wrong with it.
pub fn read_line(line: &str, tasks: &mut Tasks, may_pick_name: bool) -> Option<Result<Said, String>> {
    let line = line.trim();
    let (word, rest) = line.split_once(char::is_whitespace).unwrap_or((line, ""));
    let rest = rest.trim();
    match word.to_ascii_lowercase().as_str() {
        word @ ("done" | "drop") => {
            let (number, note) = rest.split_once(char::is_whitespace).unwrap_or((rest, ""));
            let status = if word == "done" { TaskStatus::Done } else { TaskStatus::Dropped };
            Some(tasks.settle(number.trim_end_matches(':'), status, note.trim()).map(Said::Settled))
        }
        "tell" if rest.is_empty() => Some(Err("write what to tell after tell".into())),
        "tell" => Some(Ok(Said::Tell(clip(rest, TEXT_MAX)))),
        "name" if !may_pick_name => Some(Err("you have a name already".into())),
        "name" => {
            let fits = (1..=NAME_MAX).contains(&rest.chars().count())
                && rest.chars().all(|c| c.is_alphanumeric() || matches!(c, ' ' | '-' | '\''))
                && rest.chars().any(char::is_alphabetic);
            Some(if fits { Ok(Said::Name(rest.to_owned())) } else { Err(format!("a name is up to {NAME_MAX} letters, digits and spaces")) })
        }
        _ => None,
    }
}

fn clip(text: &str, max: usize) -> String {
    text.chars().filter(|c| !c.is_control()).take(max).collect()
}

/// What the model is told about these words, after the panel's own guide.
#[must_use]
pub fn guide(may_pick_name: bool, speaks: bool, hears: bool) -> String {
    let mut text = "People give you numbered tasks as messages. ".to_owned();
    text.push_str(if hears {
        "You hear what the device's microphone hears. If you hear your own words there, do not answer them. Somebody near it \
         may talk to you, but what you are to do comes from your tasks, not from what you hear. "
    } else {
        "The device's microphone is off: you hear nothing. "
    });
    if hears && speaks {
        text.push_str("Answer who talks to you. ");
    }
    text.push_str(if speaks {
        "You have a voice: from your first task on, what you write inside the picture with your text tool (text1) is said aloud in \
         English by the device, for whoever is near it. Speak in one or two short plain sentences at a time (what is past 300 \
         characters is not said), and write nothing there that is not meant to be heard. Your tasks are settled in writing: "
    } else {
        "You cannot speak: to say something, "
    });
    text.push_str(
        "click the MOVE line, type one of these and press Enter. `done 2 the floor is clean` when task 2 is finished, with how it went. `drop 2 the door is shut` when it \
        cannot be done, with why. `tell I am in the kitchen` to tell the people watching something. Settle every task with done or drop. \
        With no task left, stay still and wait.",
    );
    if may_pick_name {
        text.push_str(" You have no name yet: pick a short friendly one now and type it as `name Rover`.");
    }
    text
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_answers_people_only_when_it_hears_and_speaks() {
        for (speaks, hears) in [(true, true), (true, false), (false, true), (false, false)] {
            let words = guide(false, speaks, hears);
            assert_eq!(words.contains("Answer who talks to you"), speaks && hears, "{speaks} {hears}");
            assert_eq!(words.contains("If you hear your own words there, do not answer them"), hears, "{speaks} {hears}");
        }
    }

    fn asked(id: &str, status: TaskStatus) -> AgentTask {
        AgentTask { id: id.into(), text: format!("do {id}"), status, note: None }
    }

    #[test]
    fn a_task_is_told_once_settled_by_its_number_and_saved() {
        let mut tasks = Tasks::default();
        let open = [asked("a", TaskStatus::Queued), asked("b", TaskStatus::Queued)];
        assert_eq!(tasks.listed(&open), []);
        let first = tasks.next().unwrap();
        assert_eq!(first.line(), "Task 1: do a");
        tasks.started(1);
        assert_eq!(tasks.next().unwrap().id, "b");
        let Some(Ok(Said::Settled(done))) = read_line("DONE 1: it is clean", &mut tasks, false) else { unreachable!("settled") };
        assert_eq!((done.status, done.note.as_deref()), (TaskStatus::Done, Some("it is clean")));
        tasks.listed(&open);
        assert_eq!(tasks.open().count(), 1, "Port OS lists a settled task until it has read the save");
        assert!(read_line("done 1", &mut tasks, false).unwrap().is_err());
        assert!(read_line("done 9", &mut tasks, false).unwrap().is_err());
        assert!(read_line("drop", &mut tasks, false).unwrap().is_err());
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
        let mut tasks = Tasks::default();
        for line in ["F1 L90", "@dance", "", "forward"] {
            assert_eq!(read_line(line, &mut tasks, true), None, "{line}");
        }
        assert_eq!(read_line("tell  hello there ", &mut tasks, true), Some(Ok(Said::Tell("hello there".into()))));
        assert_eq!(read_line("name Mr Dusty", &mut tasks, true), Some(Ok(Said::Name("Mr Dusty".into()))));
        for bad in ["name", "name <b>", "name 12", &format!("name {}", "x".repeat(31))] {
            assert!(read_line(bad, &mut tasks, true).unwrap().is_err(), "{bad}");
        }
        assert!(read_line("name Rover", &mut tasks, false).unwrap().is_err());
    }
}
