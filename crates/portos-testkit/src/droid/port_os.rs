//! Port OS as a run's reports see it.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use droid_model::{ModelError, PlaceCall, PlacedCall};
use portos_cloud::agent_runs::{
    AgentProfile, AgentSettings, AgentTask, ControlPlane, DesiredState, Directions, Exit, PlacedModelCall, Report, RunCallError, RunStatus,
    TaskStatus, Usage, ViewerOffer, VoicePlace,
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
    /// What the last report that said so told about its models.
    usage: Vec<Usage>,
    /// What is saved about the agent, and its version. `None`: a Port OS from before there was such a call.
    profile: Option<AgentProfile>,
    /// Calls to read or save it.
    profile_calls: usize,
    /// Places the run's call to its model. Without one the run is not one with such a call.
    placer: Option<Arc<dyn PlaceCall>>,
    /// How many of the next calls to it come too early.
    not_ready: usize,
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
            usage: Vec::new(),
            profile: Some(AgentProfile {
                settings: AgentSettings { name: "Droid".into(), instructions: "Be kind to the cat.".into(), ..AgentSettings::default() },
                self_editing: true,
                saves_left: 20,
                etag: "\"1\"".into(),
            }),
            profile_calls: 0,
            placer: None,
            not_ready: 0,
        })))
    }

    /// Asks the agent for something.
    pub fn ask(&self, id: &str, text: &str) {
        lock(&self.0).tasks.push(AgentTask { id: id.into(), text: text.into(), status: TaskStatus::Queued, note: None });
    }

    /// Calls to the run's model go to `placer`, as [`crate::gpt_live::FakeLive::placer`] gives one.
    pub fn place_calls_with(&self, placer: Arc<dyn PlaceCall>) {
        lock(&self.0).placer = Some(placer);
    }

    /// The next `times` a call to the model is asked for, Port OS is not ready for it yet and places none.
    pub fn not_ready(&self, times: usize) {
        lock(&self.0).not_ready = times;
    }

    /// How many more calls to the model come too early.
    #[must_use]
    pub fn still_not_ready(&self) -> usize {
        lock(&self.0).not_ready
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
        self.offer_with_voice(viewer, sdp, VoicePlace::default());
    }

    /// The same, with the agent's voice at `voice`.
    pub fn offer_with_voice(&self, viewer: &str, sdp: &str, voice: VoicePlace) {
        lock(&self.0).offers.push(ViewerOffer { viewer_id: viewer.into(), offer_sdp: sdp.into(), voice });
    }

    /// Withdraw a viewer without closing its RTC connection.
    pub fn close_viewer(&self, viewer: &str) {
        let mut script = lock(&self.0);
        script.offers.retain(|offer| offer.viewer_id != viewer);
        script.answers.remove(viewer);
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

    /// What is saved about the agent.
    #[must_use]
    pub fn saved_settings(&self) -> Option<AgentSettings> {
        lock(&self.0).profile.as_ref().map(|p| p.settings.clone())
    }

    /// The owner changes what is saved about the agent.
    pub fn owner_saves(&self, change: impl FnOnce(&mut AgentProfile)) {
        if let Some(profile) = &mut lock(&self.0).profile {
            change(profile);
            next_version(profile);
        }
    }

    /// From now on this is a Port OS that has no calls for what is saved about the agent.
    pub fn forget_profiles(&self) {
        lock(&self.0).profile = None;
    }

    /// How many calls there were to read or save it.
    #[must_use]
    pub fn profile_calls(&self) -> usize {
        lock(&self.0).profile_calls
    }

    /// What the run's models have used, as last reported.
    #[must_use]
    pub fn usage(&self) -> Vec<Usage> {
        lock(&self.0).usage.clone()
    }

    /// How the run ended, once it has reported that.
    #[must_use]
    pub fn exit(&self) -> Option<Exit> {
        lock(&self.0).exit.clone()
    }
}

fn next_version(profile: &mut AgentProfile) {
    let version: u64 = profile.etag.trim_matches('"').parse().unwrap_or_default();
    profile.etag = format!("\"{}\"", version + 1);
}

impl Script {
    fn known_profile(&mut self) -> Result<&mut AgentProfile, RunCallError> {
        self.profile_calls += 1;
        match &self.failing {
            Some(e) => Err(e.clone()),
            None => self.profile.as_mut().ok_or(RunCallError::Rejected(404)),
        }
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
        if !report.usage.is_empty() {
            script.usage.clone_from(&report.usage);
        }
        Ok(Directions {
            desired_state: script.desired,
            tasks: script.tasks.clone(),
            viewer_offers: script.offers.clone(),
            active_viewer_ids: Some(script.offers.iter().map(|o| &o.viewer_id).chain(script.answers.keys()).cloned().collect()),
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

    fn profile(&self) -> Result<AgentProfile, RunCallError> {
        lock(&self.0).known_profile().cloned()
    }

    fn save_profile(&self, etag: &str, settings: &AgentSettings) -> Result<AgentProfile, RunCallError> {
        let mut script = lock(&self.0);
        let profile = script.known_profile()?;
        let refused = if !profile.self_editing {
            Some(403)
        } else if profile.etag != etag {
            Some(412)
        } else if profile.saves_left == 0 {
            Some(429)
        } else {
            None
        };
        if let Some(status) = refused {
            return Err(RunCallError::Rejected(status));
        }
        if profile.settings != *settings {
            profile.settings = settings.clone();
            profile.saves_left -= 1;
            next_version(profile);
        }
        Ok(profile.clone())
    }

    fn place_model_call(&self, offer_sdp: &str) -> Result<PlacedModelCall, RunCallError> {
        let placer = {
            let mut script = lock(&self.0);
            if let Some(e) = &script.failing {
                return Err(e.clone());
            }
            if script.not_ready > 0 {
                script.not_ready -= 1;
                return Err(RunCallError::Rejected(503));
            }
            script.placer.clone().ok_or(RunCallError::Rejected(409))?
        };
        match placer.place(offer_sdp) {
            Ok(PlacedCall { answer_sdp, ends_at }) => Ok(PlacedModelCall { answer_sdp, session_expires_at: ends_at }),
            Err(ModelError::Refused(_)) => Err(RunCallError::Rejected(502)),
            Err(e) => Err(RunCallError::Unavailable(e.to_string())),
        }
    }
}
