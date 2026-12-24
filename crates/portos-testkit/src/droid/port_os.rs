//! Port OS as a run's reports see it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use portos_cloud::agent_runs::{
    AgentTask, ControlPlane, DesiredState, Directions, Exit, Report, RunCallError, RunStatus, TaskStatus, ViewerOffer,
};

use super::lock;

struct Script {
    desired: DesiredState,
    tasks: Vec<AgentTask>,
    offers: Vec<ViewerOffer>,
    answers: HashMap<String, String>,
    /// What every call fails with.
    failing: Option<RunCallError>,
    /// Reports, also those that failed.
    reported: usize,
    /// The statuses reported, each once in a row.
    statuses: Vec<RunStatus>,
    exit: Option<Exit>,
}

/// What Port OS tells a run, changed by the test as the website and people would. Clones share it.
#[derive(Clone)]
pub struct ScriptedPortOs(Arc<Mutex<Script>>);

impl Default for ScriptedPortOs {
    fn default() -> ScriptedPortOs {
        ScriptedPortOs::new()
    }
}

impl ScriptedPortOs {
    #[must_use]
    pub fn new() -> ScriptedPortOs {
        ScriptedPortOs(Arc::new(Mutex::new(Script {
            desired: DesiredState::Running,
            tasks: Vec::new(),
            offers: Vec::new(),
            answers: HashMap::new(),
            failing: None,
            reported: 0,
            statuses: Vec::new(),
            exit: None,
        })))
    }

    /// Asks the agent for something.
    pub fn ask(&self, id: &str, text: &str) {
        lock(&self.0).tasks.push(AgentTask { id: id.into(), text: text.into(), status: TaskStatus::Queued, note: None });
    }

    /// Takes a task away.
    pub fn call_off(&self, id: &str) {
        lock(&self.0).tasks.retain(|t| t.id != id);
    }

    pub fn want(&self, desired: DesiredState) {
        lock(&self.0).desired = desired;
    }

    /// Every call fails with this, until `None`.
    pub fn failing(&self, e: Option<RunCallError>) {
        lock(&self.0).failing = e;
    }

    /// Somebody wants to watch. The offer stays listed until it is answered.
    pub fn offer(&self, viewer: &str, sdp: &str) {
        lock(&self.0).offers.push(ViewerOffer { viewer_id: viewer.into(), offer_sdp: sdp.into() });
    }

    /// What the runner answered `viewer`.
    #[must_use]
    pub fn answer(&self, viewer: &str) -> Option<String> {
        lock(&self.0).answers.get(viewer).cloned()
    }

    /// How many reports were made, also those that failed.
    #[must_use]
    pub fn reported(&self) -> usize {
        lock(&self.0).reported
    }

    /// The statuses reported, each once in a row.
    #[must_use]
    pub fn statuses(&self) -> Vec<RunStatus> {
        lock(&self.0).statuses.clone()
    }

    #[must_use]
    pub fn status(&self) -> Option<RunStatus> {
        lock(&self.0).statuses.last().copied()
    }

    /// How the run ended, once it has reported that.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        lock(&self.0).exit.clone()
    }
}

impl ControlPlane for ScriptedPortOs {
    fn report(&self, report: &Report) -> Result<Directions, RunCallError> {
        let mut script = lock(&self.0);
        script.reported += 1;
        if let Some(e) = &script.failing {
            return Err(e.clone());
        }
        if script.statuses.last() != Some(&report.status) {
            script.statuses.push(report.status);
        }
        if report.exit.is_some() {
            script.exit.clone_from(&report.exit);
        }
        Ok(Directions {
            desired_state: script.desired,
            tasks: script.tasks.clone(),
            viewer_offers: script.offers.clone(),
            lease_until: None,
        })
    }

    fn answer_viewer(&self, viewer_id: &str, answer_sdp: &str) -> Result<(), RunCallError> {
        let mut script = lock(&self.0);
        if let Some(e) = &script.failing {
            return Err(e.clone());
        }
        let waiting = script.offers.len();
        script.offers.retain(|o| o.viewer_id != viewer_id);
        if script.offers.len() == waiting {
            return Err(RunCallError::ViewerGone);
        }
        script.answers.insert(viewer_id.into(), answer_sdp.into());
        Ok(())
    }
}
