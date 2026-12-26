//! What the agent changes about itself on its Me tab. Port OS keeps it and gives it to the next session;
//! this run goes on with what it was started with.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};

use droid_apps::me::{Effort, Profile, Refused, Stored};
use portos_cloud::agent_runs::{AgentProfile, AgentSettings, ControlPlane, RunCallError};

use super::folder::EventKind;
use super::journal::Journal;
use crate::apps::ProfileStore;

/// The run's agent as Port OS has it saved.
pub struct Saved {
    control: Arc<dyn ControlPlane>,
    journal: Journal,
    /// What was read last, with its version. Held during a call, so that there is one at a time.
    last: Mutex<Option<AgentProfile>>,
    /// The saves that were not answered: what was saved before each, and what it asked for.
    unknown: Mutex<Vec<(AgentSettings, AgentSettings)>>,
    /// The name that was saved last in this run.
    named: Mutex<Option<String>>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl Saved {
    #[must_use]
    pub fn new(control: Arc<dyn ControlPlane>, journal: Journal) -> Saved {
        Saved { control, journal, last: Mutex::default(), unknown: Mutex::default(), named: Mutex::default() }
    }

    /// The name the agent has saved in this run.
    #[must_use]
    pub fn named(&self) -> Option<String> {
        lock(&self.named).clone()
    }

    fn fetch(&self, last: &mut Option<AgentProfile>) -> Result<Stored, Refused> {
        let now = self.control.profile().map_err(|e| refused(&e))?;
        let unknown = std::mem::take(&mut *lock(&self.unknown));
        if let Some((before, asked)) = unknown.into_iter().find(|(_, asked)| now.settings == *asked) {
            self.note(&before, &asked);
        }
        Ok(stored(last.insert(now)))
    }

    /// Notes which settings a save changed, and not to what: the owner sees that in Port OS.
    fn note(&self, before: &AgentSettings, now: &AgentSettings) {
        if before.name != now.name {
            self.journal.note(EventKind::AgentMessage, format!("The agent took the name {}", now.name), None);
            *lock(&self.named) = Some(now.name.clone());
        }
        let rest = [
            ("instructions", before.instructions != now.instructions),
            ("behavior", before.behavior_instructions != now.behavior_instructions),
            ("thinking effort", before.effort != now.effort),
        ];
        let changed: Vec<&str> = rest.into_iter().filter_map(|(what, changed)| changed.then_some(what)).collect();
        if !changed.is_empty() {
            let what = format!("The agent changed its {} for its next session", changed.join(", "));
            self.journal.note(EventKind::AgentMessage, what, None);
        }
    }
}

impl ProfileStore for Saved {
    fn read(&self) -> Result<Stored, Refused> {
        self.fetch(&mut lock(&self.last))
    }

    fn save(&self, profile: &Profile) -> Result<Stored, Refused> {
        let mut last = lock(&self.last);
        let Some(before) = last.clone() else {
            return self.fetch(&mut last).and_then(|now| Err(Refused::Changed(Box::new(now))));
        };
        let asked = settings(profile);
        match self.control.save_profile(&before.etag, &asked) {
            Ok(now) => {
                lock(&self.unknown).clear();
                self.note(&before.settings, &now.settings);
                Ok(stored(last.insert(now)))
            }
            Err(RunCallError::Rejected(412)) => {
                let now = self.fetch(&mut last)?;
                Err(Refused::Changed(Box::new(now)))
            }
            Err(e @ RunCallError::Unavailable(_)) => {
                lock(&self.unknown).push((before.settings, asked));
                Err(refused(&e))
            }
            Err(e) => Err(refused(&e)),
        }
    }
}

fn settings(profile: &Profile) -> AgentSettings {
    AgentSettings {
        name: profile.name.clone(),
        instructions: profile.instructions.clone(),
        behavior_instructions: profile.behavior.clone(),
        effort: profile.effort.map(|e| e.as_str().to_uppercase()),
    }
}

fn stored(from: &AgentProfile) -> Stored {
    let AgentSettings { name, instructions, behavior_instructions, effort } = &from.settings;
    Stored {
        profile: Profile {
            name: name.clone(),
            instructions: instructions.clone(),
            behavior: behavior_instructions.clone(),
            effort: effort.as_deref().and_then(|e| Effort::named(&e.to_lowercase())),
        },
        allowed: from.self_editing,
        left: Some(from.saves_left),
    }
}

fn refused(e: &RunCallError) -> Refused {
    match e {
        RunCallError::Rejected(400) => Refused::TooLong,
        RunCallError::Rejected(403) => Refused::NotAllowed,
        RunCallError::Rejected(429) => Refused::TooMany,
        RunCallError::Rejected(404) => Refused::Failed("Port OS cannot do that yet".into()),
        RunCallError::Unavailable(_) => Refused::Failed("Port OS did not answer. Try again".into()),
        e => Refused::Failed(e.to_string()),
    }
}

#[cfg(test)]
mod tests {
    use portos_testkit::droid::ScriptedPortOs;

    use super::*;
    use crate::controls::SystemClock;
    use crate::serve::time::RunTime;

    fn agent() -> (ScriptedPortOs, Saved) {
        let port_os = ScriptedPortOs::new();
        let journal = Journal::new("s", 1, RunTime::new(Arc::new(SystemClock::default())));
        (port_os.clone(), Saved::new(Arc::new(port_os), journal))
    }

    fn renamed(stored: Stored, name: &str) -> Profile {
        Profile { name: name.into(), effort: Some(Effort::Low), ..stored.profile }
    }

    #[test]
    fn a_change_is_saved_as_port_os_writes_it() {
        let (port_os, saved) = agent();
        let profile = renamed(saved.read().unwrap(), "Rover");
        assert_eq!(saved.save(&profile), Ok(Stored { profile, allowed: true, left: Some(19) }));
        let now = port_os.saved_settings().unwrap();
        assert_eq!((now.name.as_str(), now.instructions.as_str(), now.effort.as_deref()), ("Rover", "Be kind to the cat.", Some("LOW")));
        assert_eq!(saved.named().as_deref(), Some("Rover"));
    }

    #[test]
    fn an_older_draft_does_not_write_over_the_owners_change() {
        let (port_os, saved) = agent();
        let profile = renamed(saved.read().unwrap(), "Rover");
        port_os.owner_saves(|p| p.settings.name = "Pip".into());
        let Err(Refused::Changed(now)) = saved.save(&profile) else { unreachable!("it was saved") };
        assert_eq!((now.profile.name.as_str(), saved.named()), ("Pip", None));
        assert!(saved.save(&profile).is_ok(), "having seen it, it may");
    }

    fn stored_as(profile: &Profile) -> Stored {
        Stored { profile: profile.clone(), allowed: true, left: None }
    }

    #[test]
    fn a_save_whose_answer_was_lost_is_noted_once_it_is_seen() {
        let (port_os, saved) = agent();
        let profile = renamed(saved.read().unwrap(), "Rover");
        port_os.failing(Some(RunCallError::Unavailable("lost".into())));
        assert!(saved.save(&profile).is_err());
        assert!(saved.save(&renamed(stored_as(&profile), "Max")).is_err(), "which never arrived");
        assert_eq!(saved.named(), None);
        port_os.failing(None);
        port_os.owner_saves(|p| p.settings = settings(&profile));
        assert_eq!(saved.read().map(|now| now.profile), Ok(profile));
        assert_eq!(saved.named().as_deref(), Some("Rover"));
    }

    #[test]
    fn each_refusal_has_its_own_words() {
        let (port_os, saved) = agent();
        let profile = renamed(saved.read().unwrap(), "Rover");
        for (status, expected) in [(400, Refused::TooLong), (403, Refused::NotAllowed), (429, Refused::TooMany)] {
            port_os.failing(Some(RunCallError::Rejected(status)));
            assert_eq!(saved.save(&profile), Err(expected));
        }
        port_os.failing(Some(RunCallError::Unavailable("down".into())));
        assert!(matches!(saved.save(&profile), Err(Refused::Failed(why)) if why.contains("Try again")));
        port_os.failing(None);
        port_os.forget_profiles();
        assert!(matches!(saved.read(), Err(Refused::Failed(why)) if why.contains("cannot do that yet")));
    }
}
