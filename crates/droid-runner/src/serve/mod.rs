//! Serve mode: one run of a droid, from its container's start to its last report.
//!
//! The run is told everything it needs in environment variables ([`env`]). It opens the device's
//! camera and a call to the model, then does what the answers to its reports say: work on tasks,
//! pause while a person drives, or end. What must outlive it goes in the agent's folder
//! ([`folder`]). It listens on no port.
//!
//! Whatever goes wrong, the device stops first ([`device::Hold`]): when Port OS cannot be reached,
//! when the camera shows nothing new, when the model is gone and when a person takes over. Then the
//! run tries to mend it for two minutes, and ends with a reason if it cannot.
//!
//! Everything a run touches is passed in ([`Deps`]), so a test runs it against mocks, on a clock it
//! moves itself.

pub mod device;
pub mod env;
pub mod folder;
pub mod journal;
pub mod real;
pub mod reporter;
pub mod tasks;
pub mod time;
pub mod watch;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use droid_devices::DeviceDriver;
use droid_model::{CallSetup, Frames, Model, Size, Stop};
use portos_cloud::agent_runs::{
    ControlPlane, DesiredState, Directions, Exit, ExitReason, RunCallError, RunStatus, TaskStatus, ViewerOffer,
};

use self::device::{DeviceSlot, Hold};
use self::env::RunEnv;
use self::folder::{EventKind, Folder, Save, SavedState};
use self::journal::Journal;
use self::reporter::Reporter;
use self::tasks::{Said, Tasks, guide, read_line};
use self::time::RunTime;
use self::watch::{CallNews, CallWatch, CameraNews, CameraWatch, Fatal};
use crate::app::App;
use crate::panel::Panel;
use crate::timeline::Timeline;
use crate::viewers::Viewers;

/// The panel the model sees, a size it is sent unscaled.
const PANEL: Size = Size::new(1024, 576);
/// How often the run looks at everything.
const TICK: Duration = Duration::from_millis(100);
/// How long the agent may have nothing to do before the run ends.
const QUIET_LIMIT: Duration = Duration::from_mins(10);
/// How long into a quiet spell the model is reminded of tasks it has not settled.
const REMIND_AFTER: Duration = Duration::from_mins(5);
/// How long without an answer from Port OS stops the device: two reports missed.
const OFFLINE_AFTER: Duration = Duration::from_secs(5);
/// How long without one ends the run.
const OFFLINE_LIMIT: Duration = Duration::from_secs(120);
const EVENTS_EVERY: Duration = Duration::from_secs(10);
const SAVE_EVERY: Duration = Duration::from_mins(5);
/// How long a save waits for a quiet moment.
const SAVE_PATIENCE: Duration = Duration::from_mins(1);
/// How long before the session's end the agent is told to finish, and gets no more tasks.
const WARN_BEFORE: Duration = Duration::from_mins(5);
/// How long before the session's end the run goes home: enough to dock, save and say so.
const LEAVE_BEFORE: Duration = Duration::from_mins(1);
/// How long before its first key runs out the run looks for a quiet moment to end, and when it stops
/// looking.
const RENEW_BEFORE: Duration = Duration::from_mins(10);
const RENEW_LATEST: Duration = Duration::from_mins(2);
/// What counts as a quiet moment.
const LULL: Duration = Duration::from_secs(10);

/// What a run touches.
pub struct Deps {
    pub control: Arc<dyn ControlPlane>,
    pub model: Arc<dyn Model>,
    /// Its command log should be the journal's ([`Journal::commands`]).
    pub driver: Arc<dyn DeviceDriver>,
    pub journal: Journal,
    pub time: RunTime,
    /// Set when the container is told to stop.
    pub stop: Stop,
    /// An empty folder on the container's own disk, for the model's memory while the run lasts.
    pub work: PathBuf,
}

/// Runs until something ends the run, reports that and returns it.
#[must_use]
pub fn serve(env: &RunEnv, deps: Deps) -> Exit {
    let journal = deps.journal.clone();
    let reporter = match Reporter::start(Arc::clone(&deps.control), deps.time.clone()) {
        Ok(reporter) => reporter,
        Err(e) => return Exit { reason: ExitReason::InternalError, message: format!("The reports could not be started: {e}") },
    };
    journal.note(EventKind::StatusChanged, "The run is starting", None);
    let mut run = Run::new(env, deps, reporter);
    let ended = catch_unwind(AssertUnwindSafe(|| run.go())).unwrap_or_else(|_| {
        tracing::error!("the run panicked");
        End::now(ExitReason::InternalError, "The runner hit a bug")
    });
    let exit = catch_unwind(AssertUnwindSafe(|| run.finish(&ended)))
        .unwrap_or_else(|_| Exit { reason: ExitReason::InternalError, message: "The runner hit a bug while ending".into() });
    if let Some(reporter) = run.reporter.take() {
        reporter.exited(exit.clone());
    }
    exit
}

/// How the run is to end.
#[derive(Debug, Clone, PartialEq, Eq)]
struct End {
    exit: Exit,
    /// Send the device to its dock, if it is not there.
    dock: bool,
    /// The container has seconds left: stop the device, save, and leave the rest.
    hurry: bool,
}

impl End {
    fn new(reason: ExitReason, message: impl Into<String>) -> End {
        // The next run carries on where this one stopped after these; after the others nobody does.
        let carries_on = matches!(reason, ExitReason::Renew | ExitReason::ModelTokenRefused | ExitReason::InternalError);
        End { exit: Exit { reason, message: message.into() }, dock: !carries_on, hurry: false }
    }

    /// Without sending the device anywhere.
    fn now(reason: ExitReason, message: impl Into<String>) -> End {
        End { dock: false, ..End::new(reason, message) }
    }
}

impl From<Fatal> for End {
    fn from(f: Fatal) -> End {
        End::new(f.reason, f.message)
    }
}

/// The panel and the device behind it, from the first time the device opens.
struct Live {
    app: App,
    slot: Arc<DeviceSlot>,
}

/// When things are due, on the run's clock.
struct Due {
    events: Duration,
    save: Duration,
    /// A save is wanted as soon as there is a quiet moment, since then.
    save_wanted: Option<Duration>,
    session_ends: Duration,
    keys_end: Duration,
}

#[allow(clippy::struct_excessive_bools, reason = "independent facts about one run, not one state")]
struct Run<'a> {
    env: &'a RunEnv,
    model: Arc<dyn Model>,
    control: Arc<dyn ControlPlane>,
    journal: Journal,
    time: RunTime,
    stop: Stop,
    /// `None` once the last report is being sent.
    reporter: Option<Reporter>,
    folder: Folder,
    memory: PathBuf,
    camera: CameraWatch,
    call: CallWatch,
    frames: Frames,
    live: Option<Live>,
    viewers: Arc<Viewers>,
    /// Viewers whose offer was taken up.
    greeted: HashSet<String>,
    tasks: Arc<Mutex<Tasks>>,
    said: (Sender<Said>, Receiver<Said>),
    name: Option<String>,
    away: bool,
    /// What the call is told about the runs before this one, and the tasks its first message has.
    background: String,
    told: Vec<usize>,
    status: RunStatus,
    paused: bool,
    /// The agent gets no more tasks: the session is about to end.
    closing: bool,
    forgot: bool,
    answered_at: Duration,
    active_at: Duration,
    actions: u64,
    reminded: bool,
    note: Option<String>,
    due: Due,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
}

impl<'a> Run<'a> {
    fn new(env: &'a RunEnv, deps: Deps, reporter: Reporter) -> Run<'a> {
        let Deps { control, model, driver, journal, time, stop, work } = deps;
        let now = time.now();
        let folder = Folder::new(&env.folder, &env.model_runtime, &env.session, env.run_number);
        let (_, frames) = droid_model::surface(PANEL);
        Run {
            env,
            camera: CameraWatch::new(driver, now),
            call: CallWatch::new(Arc::clone(&model)),
            model,
            control,
            journal,
            stop,
            reporter: Some(reporter),
            folder,
            memory: work,
            frames,
            live: None,
            viewers: Arc::new(Viewers::new(env.relay.clone())),
            greeted: HashSet::new(),
            tasks: Arc::default(),
            said: channel(),
            name: None,
            away: false,
            background: String::new(),
            told: Vec::new(),
            status: RunStatus::Starting,
            paused: false,
            closing: false,
            forgot: false,
            answered_at: now,
            active_at: now,
            actions: 0,
            reminded: false,
            note: None,
            due: Due {
                events: now + EVENTS_EVERY,
                save: now + SAVE_EVERY,
                save_wanted: None,
                session_ends: time.at(env.session_expires_at),
                keys_end: time.at(env.run_expires_at),
            },
            time,
        }
    }

    /// Everything until something ends the run.
    fn go(&mut self) -> End {
        self.remember();
        loop {
            if let Err(end) = self.look() {
                return end;
            }
            self.time.sleep(TICK);
        }
    }

    /// Loads what earlier runs left.
    fn remember(&mut self) {
        let (model, memory) = (Arc::clone(&self.model), self.memory.clone());
        let found = self.folder.newest(|save| match &save.conversation {
            None => true,
            Some(conversation) => model
                .import(&memory, conversation)
                .inspect_err(|e| tracing::warn!(run = save.run, error = %e, "the model cannot use a save"))
                .is_ok(),
        });
        let events = self.folder.events_after(found.save.as_ref());
        match (&found.save, found.damaged) {
            (None, true) => self.journal.note(EventKind::HistoryLost, "No saved memory could be read: the agent starts without it", None),
            (Some(_), true) => {
                self.journal.note(EventKind::HistoryLost, "The newest saved memory could not be read: an older one is used", None);
            }
            _ => {}
        }
        if let Some(Save { state, .. }) = found.save {
            self.away = state.away_from_dock;
            self.name = state.proposed_name;
            *lock(&self.tasks) = Tasks::after(state.tasks);
            self.background.push_str(
                "\n\nYou have done this before and carry on now. Time has passed and things may have been moved: look around before you act.",
            );
        }
        if !events.is_empty() {
            self.background.push_str("\n\nWhat happened lately, oldest first:");
            for event in events {
                let _ = write!(self.background, "\n- {}: {}", event.occurred_at, event.summary);
            }
        }
    }

    /// Looks at everything once.
    fn look(&mut self) -> Result<(), End> {
        let now = self.time.now();
        if self.stop.is_stopped() {
            return Err(End { hurry: true, ..End::now(ExitReason::Renew, "The container was told to stop") });
        }
        self.listen(now)?;
        self.watch_camera(now)?;
        self.watch_call(now)?;
        self.hear_agent(now);
        self.hand_out_tasks(now);
        self.show_note();
        self.check_time(now)?;
        self.write_down(now);
        self.viewers.tidy();
        Ok(())
    }

    fn say_status(&mut self, status: RunStatus) {
        if self.status != status {
            self.status = status;
            let what = match status {
                RunStatus::Starting => "The run is starting",
                RunStatus::Running => "The agent is ready",
                RunStatus::Paused => "The agent is paused",
                RunStatus::Stopping => "The run is ending",
                RunStatus::Exited => "The run has ended",
            };
            self.journal.note(EventKind::StatusChanged, what, None);
            if let Some(r) = &self.reporter {
                r.say(status);
            }
        }
    }

    /// Turns a hold on or off; one that comes on stops the device.
    fn hold(&self, hold: Hold, on: bool) {
        if let Some(live) = &self.live
            && live.slot.hold(hold, on)
            && on
        {
            live.app.controls().stop();
        }
    }

    /// Does what the answers to the reports say.
    fn listen(&mut self, now: Duration) -> Result<(), End> {
        while let Some(answer) = self.reporter.as_ref().and_then(|r| r.answers.try_recv().ok()) {
            match answer {
                Ok(directions) => {
                    self.answered_at = now;
                    self.hold(Hold::Offline, false);
                    self.follow(directions, now)?;
                }
                Err(RunCallError::Replaced) => {
                    return Err(End::now(ExitReason::InternalError, "Another run has taken this one's place"));
                }
                Err(RunCallError::SessionEnded) => return Err(End::now(ExitReason::UserStopped, "The session had ended")),
                Err(e) => tracing::warn!(error = %e, "a report was not answered"),
            }
        }
        let silent = now.saturating_sub(self.answered_at);
        if silent >= OFFLINE_LIMIT {
            return Err(End::now(ExitReason::InternalError, "Port OS could not be reached for 2 minutes"));
        }
        if silent >= OFFLINE_AFTER {
            self.hold(Hold::Offline, true);
        }
        Ok(())
    }

    fn follow(&mut self, directions: Directions, now: Duration) -> Result<(), End> {
        let Directions { desired_state, tasks, viewer_offers, .. } = directions;
        for offer in viewer_offers {
            self.greet(offer);
        }
        let called_off = lock(&self.tasks).listed(&tasks);
        for task in called_off {
            self.journal.note(EventKind::TaskChanged, "A task was called off", Some(&task.id));
            self.tell(&format!("Task {} was called off. Stop working on it.", task.number));
            if let Some(live) = &self.live {
                live.app.controls().stop();
            }
        }
        match desired_state {
            DesiredState::Ended => return Err(End::new(ExitReason::UserStopped, "The session was stopped")),
            DesiredState::Paused if !self.paused => {
                self.paused = true;
                self.active_at = now;
                self.hold(Hold::TakenOver, true);
                if let Some(live) = &self.live {
                    live.slot.moved_by_someone();
                }
                self.journal.note(EventKind::PersonTookOver, "A person took over", None);
                self.tell("A person has taken over the device. Wait until they hand it back.");
                if self.status == RunStatus::Running {
                    self.say_status(RunStatus::Paused);
                }
            }
            DesiredState::Running if self.paused => {
                self.paused = false;
                self.active_at = now;
                if let Some(live) = &self.live {
                    // The person's remote control took over from ours: the next move enters it anew.
                    live.slot.leave();
                }
                self.hold(Hold::TakenOver, false);
                self.tell("The person has handed the device back. It may be somewhere else now: look around, then carry on.");
                if self.status == RunStatus::Paused {
                    self.say_status(RunStatus::Running);
                }
            }
            DesiredState::Paused | DesiredState::Running => {}
        }
        Ok(())
    }

    /// Answers somebody who wants to watch, on a thread: the relay may take its time.
    fn greet(&mut self, offer: ViewerOffer) {
        if !self.greeted.insert(offer.viewer_id.clone()) {
            return;
        }
        let (viewers, control) = (Arc::clone(&self.viewers), Arc::clone(&self.control));
        let greeting = move || {
            let ViewerOffer { viewer_id, offer_sdp } = offer;
            let answered = match viewers.answer(&viewer_id, &offer_sdp) {
                Ok(answer) => answer,
                Err(e) => return tracing::warn!(error = %e, "a viewer could not be answered"),
            };
            for _ in 0..3 {
                match control.answer_viewer(&viewer_id, &answered) {
                    Ok(()) => return,
                    Err(RunCallError::Unavailable(why)) => tracing::warn!(why, "a viewer's answer did not arrive"),
                    Err(e) => {
                        tracing::warn!(error = %e, "a viewer's answer was not taken");
                        break;
                    }
                }
            }
            viewers.leave(&viewer_id);
        };
        if let Err(e) = std::thread::Builder::new().name("droid-viewer".into()).spawn(greeting) {
            tracing::error!(error = %e, "a viewer's thread could not be started");
        }
    }

    fn watch_camera(&mut self, now: Duration) -> Result<(), End> {
        match self.camera.look(now)? {
            None => {}
            Some(CameraNews::Opened(device)) => match &self.live {
                Some(live) => live.slot.replace(Some(device.as_ref())),
                None => self.go_live(&DeviceSlot::new(device.as_ref(), self.away))?,
            },
            Some(CameraNews::Seeing) => {
                self.hold(Hold::Blind, false);
                tracing::info!("the camera is on");
            }
            Some(CameraNews::Stopped(device)) => {
                self.hold(Hold::Blind, true);
                self.journal.note(EventKind::Error, "The camera stopped; opening it again", None);
                if let Some(live) = &self.live {
                    live.slot.replace(None);
                }
                // Closing says goodbye to the device, which may not answer.
                if let Err(e) = std::thread::Builder::new().name("droid-device-close".into()).spawn(move || device.close()) {
                    tracing::error!(error = %e, "the old camera session could not be closed");
                }
            }
        }
        Ok(())
    }

    /// Draws the panel over the device, now that it is known what the device can do.
    fn go_live(&mut self, slot: &Arc<DeviceSlot>) -> Result<(), End> {
        slot.hold(Hold::Blind, true);
        slot.hold(Hold::NoTask, true);
        slot.hold(Hold::NoModel, true);
        slot.hold(Hold::TakenOver, self.paused);
        let macros = self.folder.device(&self.env.endpoint_id);
        let panel = Panel::new(PANEL.width, PANEL.height);
        let app = App::start_with(slot.parts(), self.frames.clone(), panel, Arc::new(Timeline::memory()), &macros)
            .map_err(|e| End::now(ExitReason::InternalError, format!("The panel could not be started: {e}")))?;
        let viewers = Arc::clone(&self.viewers);
        app.on_frame(move |w, h, rgba| viewers.push_frame(w, h, rgba));
        let (tasks, said, may_pick_name) = (Arc::clone(&self.tasks), self.said.0.clone(), self.env.ask_for_name);
        app.on_line(move |line| {
            let read = read_line(line, &mut lock(&tasks), may_pick_name)?;
            Some(read.map(|what| {
                let told = match &what {
                    Said::Settled(task) if task.status == TaskStatus::Done => format!("task {} is done", task.number),
                    Said::Settled(task) => format!("task {} is dropped", task.number),
                    Said::Tell(_) => "told them".to_owned(),
                    Said::Name(name) => format!("your name is {name}"),
                };
                let _ = said.send(what);
                told
            }))
        });
        self.live = Some(Live { app, slot: Arc::clone(slot) });
        Ok(())
    }

    fn watch_call(&mut self, now: Duration) -> Result<(), End> {
        match self.call.look(now)? {
            None => {}
            Some(CallNews::Open) => {
                let told = std::mem::take(&mut self.told);
                for number in told {
                    self.started(number, now);
                }
                self.active_at = now;
                self.say_status(if self.paused { RunStatus::Paused } else { RunStatus::Running });
            }
            Some(CallNews::Dropped(reason)) => {
                self.actions = 0;
                self.journal.note(EventKind::Error, format!("The call to the model ended ({reason}); calling again"), None);
            }
        }
        // Off from the moment a call is being made: the model may act before this side has seen that
        // the call is open. The device obeys nobody else, and the calls before this one are over.
        self.hold(Hold::NoModel, self.call.idle());
        if self.call.wants_call(now)
            && self.camera.seeing()
            && let Some(live) = &self.live
        {
            let open: Vec<_> = lock(&self.tasks).open().cloned().collect();
            let mut instructions = format!("{}\n\n{}", live.app.guide(), guide(self.env.ask_for_name && self.name.is_none()));
            if !self.env.standing_instructions.trim().is_empty() {
                instructions.push_str("\n\nThe owner's standing instructions:\n");
                instructions.push_str(self.env.standing_instructions.trim());
            }
            instructions.push_str(&self.background);
            for task in &open {
                instructions.push_str("\n\n");
                instructions.push_str(&task.line());
            }
            self.told = open.iter().map(|t| t.number).collect();
            let setup = CallSetup {
                surface: self.frames.surface(),
                input: Box::new(live.app.input()),
                instructions,
                memory: Some(self.memory.clone()),
                stop: Stop::new(),
            };
            if !self.told.is_empty() {
                self.hold(Hold::NoTask, false);
            }
            self.hold(Hold::NoModel, false);
            self.call.start(setup, now);
        }
        if let Some(state) = self.call.state() {
            if state.thinking || state.actions != self.actions {
                self.actions = state.actions;
                self.active_at = now;
            }
            if state.forgot && !self.forgot {
                self.forgot = true;
                self.journal.note(EventKind::HistoryLost, "The model did not take its saved memory and started without it", None);
            }
        }
        if self.driving() {
            self.active_at = now;
        }
        if self.active_at == now {
            self.reminded = false;
        }
        Ok(())
    }

    fn driving(&self) -> bool {
        self.live.as_ref().is_some_and(|live| {
            let status = live.app.controls().status();
            status.running.is_some() || status.queued_ms > 0 || status.held.is_some()
        })
    }

    /// Says something to the model, if it is there.
    fn tell(&self, text: &str) -> bool {
        self.call.open().is_some_and(|call| match call.say(text) {
            Ok(()) => true,
            Err(e) => {
                tracing::debug!(error = %e, "the model could not be told something");
                false
            }
        })
    }

    fn started(&mut self, number: usize, now: Duration) {
        let mut tasks = lock(&self.tasks);
        let id = tasks.open().find(|t| t.number == number && t.status == TaskStatus::Queued).map(|t| t.id.clone());
        tasks.started(number);
        drop(tasks);
        if let Some(id) = id {
            self.journal.note(EventKind::TaskChanged, "The agent started on a task", Some(&id));
        }
        self.active_at = now;
    }

    fn hand_out_tasks(&mut self, now: Duration) {
        while !self.paused
            && !self.closing
            && self.call.open().is_some()
            && let Some(task) = { lock(&self.tasks).next() }
        {
            // Before it hears of the task: it may act on it at once.
            self.hold(Hold::NoTask, false);
            if !self.tell(&task.line()) {
                return;
            }
            self.started(task.number, now);
        }
    }

    /// Notes what the agent typed about its work.
    fn hear_agent(&mut self, now: Duration) {
        while let Ok(said) = self.said.1.try_recv() {
            self.active_at = now;
            match said {
                Said::Settled(task) => {
                    let what = if task.status == TaskStatus::Done { "done" } else { "dropped" };
                    let note = task.note.map_or_else(String::new, |n| format!(": {n}"));
                    self.journal.note(EventKind::TaskChanged, format!("A task was {what}{note}"), Some(&task.id));
                    self.due.save_wanted.get_or_insert(now);
                }
                Said::Tell(text) => self.journal.note(EventKind::AgentMessage, text, None),
                Said::Name(name) => {
                    self.journal.note(EventKind::AgentMessage, format!("The agent picked the name {name}"), None);
                    self.name = Some(name);
                    self.due.save_wanted.get_or_insert(now);
                }
            }
        }
    }

    /// Shows on the panel what holds the device, or else the task at hand.
    fn show_note(&mut self) {
        let Some(live) = &self.live else { return };
        let task = lock(&self.tasks).open().last().map(tasks::Task::line);
        let note = live.slot.held().map(|h| h.why().to_owned()).or(task);
        if note != self.note {
            live.app.set_note(note.clone());
            self.note = note;
        }
    }

    fn check_time(&mut self, now: Duration) -> Result<(), End> {
        let quiet = now.saturating_sub(self.active_at);
        if now + LEAVE_BEFORE >= self.due.session_ends {
            return Err(End::new(ExitReason::TimeLimit, "The session reached its time limit"));
        }
        if now + WARN_BEFORE >= self.due.session_ends && !self.closing {
            self.closing = true;
            self.tell("The session ends in five minutes. Finish what you are doing and settle your tasks; no new ones come.");
        }
        let keys_left = self.due.keys_end.saturating_sub(now);
        if self.due.keys_end < self.due.session_ends && (keys_left <= RENEW_LATEST || keys_left <= RENEW_BEFORE && quiet >= LULL) {
            return Err(End::new(ExitReason::Renew, "One of the run's keys is about to run out"));
        }
        if self.status == RunStatus::Starting {
            // Opening the camera and the call have limits of their own.
            return Ok(());
        }
        if quiet >= QUIET_LIMIT {
            return Err(End::new(ExitReason::Standby, "Quiet for 10 minutes"));
        }
        if quiet >= REMIND_AFTER && !self.reminded && !self.paused {
            self.reminded = true;
            let open: Vec<String> = lock(&self.tasks).open().map(|t| t.number.to_string()).collect();
            if !open.is_empty() {
                self.tell(&format!("Not settled yet: task {}. Carry on, or settle with done or drop.", open.join(", ")));
            }
        }
        Ok(())
    }

    /// Writes events and saves when they are due.
    fn write_down(&mut self, now: Duration) {
        if now >= self.due.events {
            self.due.events = now + EVENTS_EVERY;
            self.journal.write(&self.folder);
        }
        if now >= self.due.save {
            self.due.save_wanted.get_or_insert(now);
        }
        if let Some(since) = self.due.save_wanted {
            let busy = self.driving() || self.call.state().is_some_and(|s| s.thinking);
            if !busy || now.saturating_sub(since) >= SAVE_PATIENCE {
                self.save();
                self.due.save_wanted = None;
                self.due.save = now + SAVE_EVERY;
            }
        }
    }

    /// Writes a save. One that fails is tried again when the next is due; the one before it stands.
    fn save(&mut self) {
        let conversation = self.model.export(&self.memory).unwrap_or_else(|e| {
            tracing::warn!(error = %e, "the model's memory could not be read; the tasks are saved without it");
            None
        });
        let state = SavedState {
            last_event: self.journal.last(),
            tasks: lock(&self.tasks).saved(),
            proposed_name: self.name.clone(),
            away_from_dock: self.live.as_ref().map_or(self.away, |l| l.slot.away()),
            ..SavedState::default()
        };
        match self.folder.save(state, conversation.as_deref(), &self.time.stamp()) {
            Ok(()) => self.journal.note(EventKind::HistorySaved, "Memory saved", None),
            Err(e) => {
                tracing::warn!(error = %e, "a save could not be written");
                self.journal.note(EventKind::Error, "Memory could not be saved", None);
            }
        }
    }

    /// Ends the run: the device first, then what must be kept, then everything else.
    fn finish(&mut self, end: &End) -> Exit {
        self.say_status(RunStatus::Stopping);
        let mut exit = end.exit.clone();
        if let Some(live) = &self.live {
            live.slot.hold(Hold::Ending, true);
            live.app.halt();
            // A person who has taken over keeps the device where they put it.
            if end.dock && !self.paused && live.slot.away() {
                match live.slot.dock() {
                    Ok(()) => exit.message.push_str(". It is on its way back to its dock"),
                    Err(e) => {
                        tracing::warn!(error = %e, "the device could not be sent to its dock");
                        exit.message.push_str(". It could not be sent back to its dock");
                        self.journal.note(EventKind::Error, "The device could not be sent back to its dock", None);
                    }
                }
            }
        }
        if !end.hurry {
            // An ended call has written down all it remembers.
            self.call.end();
        }
        self.save();
        self.journal.note(EventKind::StatusChanged, format!("The run ended: {}", exit.message), None);
        self.journal.write(&self.folder);
        if end.hurry {
            self.call.end();
        }
        if let Some(live) = self.live.take() {
            live.app.stop();
        }
        if let Some(device) = self.camera.take() {
            device.close();
        }
        exit
    }
}
