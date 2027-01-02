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
//! One loop ([`Run::look`]) sees to that, ten times a second. So nothing it does may take long: the
//! reports, the call to the model, the camera and the agent's folder each have a thread of their own.
//!
//! Everything a run touches is passed in ([`Deps`]), so a test runs it against mocks, on a clock it
//! moves itself.

mod agent;
pub mod builder;
pub mod device;
mod ending;
pub mod env;
pub mod folder;
pub mod hearing;
pub mod instructions;
pub mod journal;
mod keeper;
mod outside;
mod own;
pub mod pocket;
pub mod profile;
pub mod real;
mod recording;
pub mod records;
pub mod reporter;
pub mod speech;
pub mod talking;
pub mod tasks;
pub mod time;
pub mod watch;

use std::collections::HashSet;
use std::fmt::Write as _;
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_apps::home::{self, Home};
use droid_apps::notes::Found;
use droid_apps::{me, midi};
use droid_devices::{DeviceDriver, Robot as _};
use droid_model::{CallSetup, Effort, EndKind, Ended, Frames, Model, Size, Stop, Writes};
use droid_own::Maker;
use portos_cloud::agent_runs::{
    ControlPlane, DesiredState, Directions, Exit, ExitReason, RunCallError, RunStatus, TaskStatus, ViewerOffer,
};
use serde_json::json;

use self::device::{DeviceSlot, Hold};
use self::env::RunEnv;
use self::folder::{EventKind, Folder, Save, SavedState};
use self::hearing::Hearing;
use self::instructions::{Facts, opening, started_by};
use self::journal::Journal;
use self::keeper::Keeper;
use self::profile::Saved;
use self::records::Records;
use self::reporter::Reporter;
use self::speech::{Speech, Voice};
use self::talking::{Eyes, speaker};
use self::tasks::{OBEY_STOP, Tasks, behavior};
use self::time::{RunTime, parse};
use self::watch::{CallNews, CallWatch, CameraNews, CameraWatch, Fatal};
use crate::app::App;
use crate::apps::{Given, Tab};
use crate::panel::Panel;
use crate::viewers::Viewers;

/// Where the notebook is worked on, in the run's own folder on this computer.
const NOTEBOOK: &str = "notebook";
/// The panel the model sees, a size it is sent unscaled.
const PANEL: Size = Size::new(1024, 576);
/// How often the run looks at everything.
const TICK: Duration = Duration::from_millis(100);
/// How long the agent may have nothing to do before the run ends.
const QUIET_LIMIT: Duration = Duration::from_mins(10);
/// The same for a session that a flow started, without anybody speaking either: nobody is there to come back to it, and
/// it keeps the device from everybody else.
const FLOW_QUIET_LIMIT: Duration = Duration::from_mins(1);
/// How long the model must have done nothing, free to act, for its tasks to count as done: it does not
/// say so itself, and a task that stays open is handed to it again by the next run.
const FINISHED_AFTER: Duration = Duration::from_secs(15);
/// How long without an answer from Port OS stops the device.
const OFFLINE_AFTER: Duration = Duration::from_secs(5);
/// How long without one ends the run.
const OFFLINE_LIMIT: Duration = Duration::from_secs(120);
/// How often a held device that may be moving is stopped again.
const STOP_EVERY: Duration = Duration::from_secs(3);
/// How long the way home counts as moving. A real vacuum does not say that it has arrived.
const HOME_FOR: Duration = Duration::from_mins(3);
/// How long a model may move the device over a call that is not open yet: opening one takes moments
/// after its first action, unless the call has been refused and is being made again.
const EARLY_LIMIT: Duration = Duration::from_secs(2);
/// How long the run waits for remote control to be left before it looks at other things again.
const LEAVE_GRACE: Duration = Duration::from_millis(100);
const EVENTS_EVERY: Duration = Duration::from_secs(10);
const SAVE_EVERY: Duration = Duration::from_mins(5);
/// How long a save waits for a quiet moment.
const SAVE_PATIENCE: Duration = Duration::from_mins(1);
/// How long an agent that ends the session may go on speaking first.
const LAST_WORDS: Duration = Duration::from_secs(20);
/// How long before the session's end the agent is told to finish, and gets no more tasks.
const WARN_BEFORE: Duration = Duration::from_mins(5);
/// How long before the session's end the run goes home: enough to dock, save and say so.
const LEAVE_BEFORE: Duration = Duration::from_mins(1);
/// The same two for a session that is short.
const WARN_BEFORE_SHORT: Duration = Duration::from_secs(30);
const LEAVE_BEFORE_SHORT: Duration = Duration::from_secs(10);
/// A session that may last less than this is short, and so is each with a model that talks.
const SHORT: Duration = Duration::from_mins(10);
/// How long a run has to open the call to a model that talks: the visitor is waiting.
const CALL_WITHIN: Duration = Duration::from_mins(1);
/// How long nobody may speak, neither the agent nor a visitor, before such a call is over.
const SILENCE_LIMIT: Duration = Duration::from_secs(15);
/// The longest note about a visit, in characters.
const NOTE_MAX: usize = 500;
/// The note about a visit that the agent did not hang up itself.
const NOBODY_SPOKE: &str = "Nobody spoke";
/// How long before its first key runs out the run looks for a quiet moment to end, and when it stops
/// looking.
const RENEW_BEFORE: Duration = Duration::from_mins(10);
const RENEW_LATEST: Duration = Duration::from_mins(2);
/// How long before then a macro that is held is waited for no longer: its pass takes a minute at most.
const RENEW_NOW: Duration = Duration::from_mins(1);
/// What counts as a quiet moment: not before the tasks at hand count as done, or the next run is handed
/// them again.
const LULL: Duration = FINISHED_AFTER;

const TAKEN_OVER: &str = "A person has taken over the device. Wait until they hand it back. What you are asked aloud meanwhile is not for \
     later: do not do it then.";
const HANDED_BACK: &str = "The person has handed the device back. It may be somewhere else now: look around, then carry \
     on with the tasks below. Whatever else you were asked until now is off.";
const HANDED_BACK_IDLE: &str = "The person has handed the device back. Whatever you were asked until now is off, also what you \
     were asked while they had it.";
/// How the event about the music that played at the end begins: a line of its own, for a run without a MIDI tab to leave out.
const PLAYED: &str = "Music played until the run ended: ";
/// What the panel shows once the agent has ended the session.
const ENDING: &str = "the session is ending";
const HUNG_UP: &str = "the agent has hung up";
const CALLED_OFF: &str = "the task was called off";
const MOVES_ON: &str = "the session moves to a new container";
const CLOSING: &str = "The session ends in five minutes. Finish what you are doing.";
const CLOSING_SHORT: &str = "The session ends in 30 seconds. Finish what you are doing.";
const CLOSING_TALK: &str = "The call ends in 30 seconds. Say goodbye and hang up.";

/// What a run touches.
pub struct Deps {
    pub control: Arc<dyn ControlPlane>,
    pub model: Arc<dyn Model>,
    /// Its command log should be the journal's ([`Journal::commands`]).
    pub driver: Arc<dyn DeviceDriver>,
    /// The owner's other devices and address book, for the tabs that reach them.
    pub home: Arc<dyn Home>,
    /// Makes the agent's own apps, when its owner lets it have some.
    pub maker: Arc<dyn Maker>,
    /// Says aloud what the model writes; without one the droid is silent, and is told so.
    pub voice: Option<Arc<dyn Voice>>,
    pub journal: Journal,
    pub time: RunTime,
    /// Set when the container is told to stop.
    pub stop: Stop,
    /// An empty folder on the container's own disk, for the model's memory while the run lasts.
    pub work: PathBuf,
    /// Takes the run's trace, and writes it and the log. The caller [finishes](Records::finish) it.
    pub records: Records,
}

/// Runs until something ends the run, reports that and returns it.
#[must_use]
pub fn serve(env: &RunEnv, deps: Deps) -> Exit {
    let journal = deps.journal.clone();
    let reporter = match Reporter::start(Arc::clone(&deps.control), Arc::clone(&deps.model), deps.time.clone()) {
        Ok(reporter) => reporter,
        Err(e) => return Exit { reason: ExitReason::InternalError, message: format!("The reports could not be started: {e}") },
    };
    journal.note(EventKind::StatusChanged, "The run is starting", None);
    let folder = Folder::new(&env.folder, &env.model_runtime, &env.session, env.run_number);
    let keeper = match Keeper::start(folder.clone(), deps.stop.clone()) {
        Ok(keeper) => keeper,
        Err(e) => {
            let exit = Exit { reason: ExitReason::InternalError, message: format!("The run could not be started: {e}") };
            reporter.exited(exit.clone());
            return exit;
        }
    };
    let mut run = Run::new(env, deps, reporter, folder, keeper);
    let ended = catch_unwind(AssertUnwindSafe(|| run.go())).unwrap_or_else(|_| {
        tracing::error!("the run panicked");
        End::now(ExitReason::InternalError, "The runner hit a bug")
    });
    let exit = catch_unwind(AssertUnwindSafe(|| run.finish(&ended))).unwrap_or_else(|_| {
        // It costs money for as long as it is open.
        run.end_call();
        Exit { reason: ExitReason::InternalError, message: "The runner hit a bug while ending".into() }
    });
    // Reported already, unless something went wrong on the way.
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

impl End {
    /// Without another run after it: one would greet the visitor again.
    fn for_good(mut self) -> End {
        if matches!(self.exit.reason, ExitReason::Renew | ExitReason::Standby | ExitReason::ModelTokenRefused) {
            self.exit.reason = ExitReason::InternalError;
        }
        self
    }
}

impl From<Fatal> for End {
    fn from(f: Fatal) -> End {
        End::new(f.reason, f.message)
    }
}

/// What the agent's tabs begin with, until the panel has it: of the apps that are on, what they kept.
struct Kept {
    midi: Option<midi::Found>,
    notebook: Option<Found>,
    messages: Option<home::Found>,
    devices: Option<home::Found>,
    own: Option<droid_own::Given>,
    /// How loud the agent is on this device, in percent.
    volume: u32,
    /// When the session began, if an earlier run did that.
    began: Option<::time::OffsetDateTime>,
}

/// The panel and the device behind it, from the first time the device opens.
struct Live {
    app: Arc<App>,
    slot: Arc<DeviceSlot>,
    speech: Option<Speech>,
}

/// When things are due, on the run's clock.
struct Due {
    events: Duration,
    save: Duration,
    /// A save is wanted as soon as there is a quiet moment, since then.
    save_wanted: Option<Duration>,
    /// The next stop, when the device is held and may be moving all the same.
    stop: Duration,
    session_ends: Duration,
    keys_end: Duration,
}

#[allow(clippy::struct_excessive_bools, reason = "independent facts about one run, not one state")]
struct Run<'a> {
    env: &'a RunEnv,
    model: Arc<dyn Model>,
    /// The model talks, in one call for the whole session ([`talking`]). Another run would know nothing of it, so none
    /// is asked for.
    talks: bool,
    control: Arc<dyn ControlPlane>,
    journal: Journal,
    time: RunTime,
    stop: Stop,
    /// `None` once the last report is being sent.
    reporter: Option<Reporter>,
    folder: Folder,
    keeper: Keeper,
    records: Records,
    memory: PathBuf,
    camera: CameraWatch,
    call: CallWatch,
    home: Arc<dyn Home>,
    maker: Arc<dyn Maker>,
    voice: Option<Arc<dyn Voice>>,
    hearing: Hearing,
    frames: Frames,
    live: Option<Live>,
    viewers: Arc<Viewers>,
    /// Viewers whose offer was taken up.
    greeted: HashSet<String>,
    tasks: Tasks,
    /// What the agent changes about itself for its next session.
    saved: Arc<Saved>,
    /// The agent clicked End session.
    asked_to_end: (Sender<()>, Receiver<()>),
    /// The session is ending because of that, since then.
    ending: Option<Duration>,
    /// The model hung up, then.
    hung_up: Option<Duration>,
    /// The note a model that talks hangs up with, on its way from the call; the call goes on until it has said goodbye.
    hanging_up: (Sender<String>, Receiver<String>),
    visit_note: Option<String>,
    /// What a model that talks sees.
    eyes: Option<Eyes>,
    away: bool,
    /// What the call is told about the runs before this one, and the tasks its first message has.
    background: String,
    told: Vec<usize>,
    /// Tasks that were called off while there was no call to say so.
    called_off: Vec<usize>,
    /// What was going on by itself when the run let go of it to end, see [`Run::held`].
    let_go: Option<[Option<String>; 2]>,
    /// The device moves for a call that is still being made, since then.
    early: Option<Instant>,
    /// Remote control is being left, for the device to be handed back.
    returning: Option<JoinHandle<()>>,
    status: RunStatus,
    paused: bool,
    /// The device was handed back while there was no call to say so.
    back_untold: bool,
    /// Port OS has answered a report. Until then another container may have been started for this run:
    /// this one leaves the device and the agent's folder alone.
    accepted: bool,
    /// Port OS answers, and no other run may have the agent's folder now.
    in_charge: bool,
    kept: Option<Kept>,
    /// The agent gets no more tasks: the session is about to end.
    closing: bool,
    forgot: bool,
    answered_at: Duration,
    active_at: Duration,
    /// When somebody last spoke, the agent or a person, and [`Hearing::spoken`] then.
    spoke_at: Duration,
    spoken: u64,
    /// [`CallState::speech`](droid_model::CallState::speech) then.
    speech: u64,
    /// When the run started, and whether a call has been open since.
    began_at: Duration,
    called: bool,
    /// The call has said when the session ends.
    end_known: bool,
    actions: u64,
    /// The last call was ended because nothing happened. Until something does, the next one goes on with the same
    /// quiet time.
    idle_call: bool,
    /// The texts that the agent has written, and how many of them had been counted as something it did.
    texts: Arc<AtomicU64>,
    texts_seen: u64,
    /// When the device was last held: until then the model could not act.
    held_at: Duration,
    note: Option<String>,
    due: Due,
    /// Since when the device is on its way home, or since then on its dock without saying so.
    home_since: Option<Duration>,
}

impl<'a> Run<'a> {
    fn new(env: &'a RunEnv, deps: Deps, reporter: Reporter, folder: Folder, keeper: Keeper) -> Run<'a> {
        let Deps { control, model, driver, home, maker, voice, journal, time, stop, work, records } = deps;
        let now = time.now();
        let (_, frames) = droid_model::surface(PANEL);
        let saved = Arc::new(Saved::new(Arc::clone(&control), journal.clone()));
        let hearing = Hearing::new(env.microphone, records.heard());
        hearing.mute(model.voice_agent() || model.audio_only());
        Run {
            env,
            camera: CameraWatch::new(driver, now),
            call: CallWatch::new(Arc::clone(&model)),
            home,
            maker,
            voice,
            hearing,
            talks: !model.calls_again(),
            model,
            control,
            journal,
            stop,
            reporter: Some(reporter),
            folder,
            keeper,
            records,
            memory: work,
            frames,
            live: None,
            viewers: Arc::new(Viewers::new(env.relay.clone())),
            greeted: HashSet::new(),
            tasks: Tasks::default(),
            saved,
            asked_to_end: channel(),
            ending: None,
            hung_up: None,
            hanging_up: channel(),
            visit_note: None,
            eyes: None,
            away: false,
            background: String::new(),
            told: Vec::new(),
            called_off: Vec::new(),
            let_go: None,
            early: None,
            returning: None,
            status: RunStatus::Starting,
            paused: false,
            back_untold: false,
            accepted: false,
            in_charge: false,
            kept: None,
            closing: false,
            forgot: false,
            answered_at: now,
            active_at: now,
            spoke_at: now,
            spoken: 0,
            speech: 0,
            began_at: now,
            called: false,
            end_known: false,
            actions: 0,
            idle_call: false,
            texts: Arc::default(),
            texts_seen: 0,
            held_at: now,
            note: None,
            home_since: None,
            due: Due {
                events: now + EVENTS_EVERY,
                save: now + SAVE_EVERY,
                save_wanted: None,
                stop: now,
                session_ends: time.at(env.visit_deadline()),
                keys_end: time.at(env.run_expires_at),
            },
            time,
        }
    }

    /// Everything until something ends the run.
    fn go(&mut self) -> End {
        loop {
            if let Err(end) = self.look() {
                return if self.talks { end.for_good() } else { end };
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
        self.open_tabs();
        let events = self.folder.events_after(found.save.as_ref());
        match (&found.save, found.damaged) {
            (None, true) => self.journal.note(EventKind::HistoryLost, "No saved memory could be read: the agent starts without it", None),
            (Some(_), true) => {
                self.journal.note(EventKind::HistoryLost, "The newest saved memory could not be read: an older one is used", None);
            }
            _ => {}
        }
        if let Some(Save { state, .. }) = found.save {
            // A Grok visit can target a different endpoint from the previous
            // run. Its shutdown authority begins and ends with this visit.
            self.away = state.away_from_dock && !self.model.voice_agent() && !self.model.audio_only();
            self.tasks = Tasks::after(state.tasks);
            self.background.push_str(
                "\n\nYou have done this before. Time has passed and things may have been moved. Whatever you were asked then, in messages \
                 or aloud, is off, unless it is listed below as a task.",
            );
        }
        if !events.is_empty() {
            self.background.push_str("\n\nWhat happened lately, oldest first:");
            // A droid whose MIDI tab is off knows of no patterns.
            let midi = self.kept.as_ref().is_some_and(|kept| kept.midi.is_some());
            for event in events.iter().filter(|event| midi || !event.summary.starts_with(PLAYED)) {
                let _ = write!(self.background, "\n- {}: {}", event.occurred_at, event.summary);
            }
        }
    }

    /// Reads what the apps that are on have kept. The file of one that is off is left alone.
    fn open_tabs(&mut self) {
        const APPS: [&str; 5] = ["MIDI", "NOTES", "MESSAGES", "DEVICES", "OWN"];
        /// Those that a droid has unless its owner turns them off. What reaches people and the home is only for one whose
        /// owner has turned it on, and so is what is built on the owner's account.
        const USUAL: [&str; 2] = ["MIDI", "NOTES"];
        for name in self.env.apps.iter().flatten().filter(|name| !APPS.contains(&name.as_str())) {
            tracing::warn!(name, "an app that this version does not have is left out");
        }
        let [midi, notes, messages, devices, own] = APPS.map(|app| match &self.env.apps {
            Some(on) => on.iter().any(|name| name == app),
            None => USUAL.contains(&app),
        });
        self.kept = Some(Kept {
            midi: midi.then(|| self.open_midi()),
            notebook: notes.then(|| self.open_notebook()),
            messages: messages.then(|| self.open_marks(Tab::Messages)),
            devices: devices.then(|| self.open_marks(Tab::Devices)),
            own: own.then(|| self.open_own(devices)),
            volume: self.folder.volume(&self.env.endpoint_id),
            began: self.folder.session_began().and_then(|day| parse(&day)),
        });
    }

    fn open_midi(&self) -> midi::Found {
        match self.folder.midi() {
            Ok((pads, damaged)) => {
                if damaged {
                    self.journal.note(EventKind::Error, "The pads and patterns were damaged: they were set aside and new ones begun", None);
                }
                Ok(pads)
            }
            Err(e) => {
                tracing::warn!(error = %e, "the pads and patterns could not be read");
                self.journal.note(EventKind::Error, "The pads and patterns could not be read: changes are not saved in this run", None);
                Err("Your pads and patterns could not be read. They are safe, but nothing here is saved in this session.".to_owned())
            }
        }
    }

    /// The agent's own apps, which are read while it begins: they are many files.
    fn open_own(&self, devices: bool) -> droid_own::Given {
        let (tell, found) = channel();
        let (root, run, time) = (self.folder.root().to_owned(), self.env.run_number, self.time.clone());
        let read = move || {
            let shelf = own::read(&root, run).map_err(|e| {
                tracing::warn!(error = %e, "the agent's own apps could not be read: none are made in this run");
                "the folder did not answer".to_owned()
            });
            let _ = tell.send(shelf);
        };
        // When it cannot be started the tab hears that nobody reads them.
        if let Err(e) = std::thread::Builder::new().name("droid-own-apps".into()).spawn(read) {
            tracing::error!(error = %e, "the agent's own apps are not read: a thread could not be started");
        }
        let home = devices.then(|| Arc::clone(&self.home));
        droid_own::Given { found, maker: Arc::clone(&self.maker), home, now: Arc::new(move || time.day()) }
    }

    fn open_marks(&self, tab: Tab) -> home::Found {
        self.folder.marks(&tab.label().to_lowercase()).map_err(|e| {
            tracing::warn!(?tab, error = %e, "what the tab keeps could not be read: changes are not saved in this run");
            e.to_string()
        })
    }

    fn open_notebook(&self) -> Found {
        let local = self.memory.join(NOTEBOOK);
        let book = match self.folder.notebook(&local) {
            Ok((book, damaged)) => {
                if damaged {
                    self.journal.note(EventKind::Error, "The notebook was damaged: it was set aside and a new one begun", None);
                }
                Ok(book)
            }
            Err(e) => {
                tracing::warn!(error = %e, "the notebook could not be read");
                self.journal.note(EventKind::Error, "The notebook could not be read: there is none in this run", None);
                Err("The notebook could not be read. It is safe, but not here today.".to_owned())
            }
        };
        (book, local)
    }

    /// Looks at everything once.
    fn look(&mut self) -> Result<(), End> {
        let now = self.time.now();
        if self.stop.is_stopped() {
            // Another container would call an agent back that is done.
            let end = if self.hung_up.or(self.ending).is_some() || self.visit_note.is_some() {
                self.through(now)
            } else {
                End::now(ExitReason::Renew, "The container was told to stop")
            };
            return Err(End { hurry: true, ..end });
        }
        if (self.model.voice_agent() || self.model.audio_only()) && now >= self.due.session_ends {
            return Err(End::now(ExitReason::TimeLimit, "The visit's access expired"));
        }
        self.listen(now)?;
        if !self.accepted {
            return self.check_time(now);
        }
        self.watch_camera(now)?;
        self.watch_call(now)?;
        self.hear_end(now);
        self.hand_out_tasks(now);
        self.finish_tasks(now);
        self.end_when_asked(now)?;
        self.show_note();
        self.check_time(now)?;
        self.stop_again(now);
        self.report_often(now);
        self.write_down(now);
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
    fn hold(&mut self, hold: Hold, on: bool) {
        if let Some(live) = &self.live
            && live.slot.hold(hold, on)
        {
            if self.model.voice_agent() || self.model.audio_only() {
                self.hearing.mute(!self.called || live.slot.held().is_some());
            }
            self.records.trace().row("hold", json!({ "why": hold.why(), "on": on }));
            if !on {
                return;
            }
            let why = hold.why();
            let short = why.split_once(':').map_or(why, |(what, _)| what);
            live.app.controls().stop_because(short);
            if hold.silences() {
                self.hush(short);
            }
            self.due.stop = self.time.now() + STOP_EVERY;
        }
    }

    /// Ends the music and what is being said.
    fn hush(&self, why: &str) {
        if let Some(live) = &self.live {
            live.app.hush(why);
            if let Some(speech) = &live.speech {
                speech.hush();
            }
        }
    }

    /// Stops a held device again while it may be moving: a stop can get lost, and a move that was on
    /// its way when the hold came on can arrive after it.
    fn stop_again(&mut self, now: Duration) {
        if let Some(live) = &self.live
            && now >= self.due.stop
            && live.slot.held().is_some()
            && live.slot.may_move()
        {
            live.app.controls().stop();
            self.due.stop = now + STOP_EVERY;
        }
    }

    /// Reports more often while there is something for a person to stop.
    fn report_often(&mut self, now: Duration) {
        if let (Some(reporter), Some(live)) = (&self.reporter, &self.live) {
            let app = &live.app;
            let status = app.controls().status();
            self.home_since = status.going_home.then(|| self.home_since.unwrap_or(now));
            let goes_home = self.home_since.is_some_and(|since| now.saturating_sub(since) < HOME_FOR);
            // Not `may_move`: that stays on after a move that ended by itself.
            let goes_on = || status.moves() || goes_home || app.playing().is_some() || app.singing();
            reporter.active(!live.slot.silenced() && goes_on());
        }
    }

    /// Does what the answers to the reports say.
    fn listen(&mut self, now: Duration) -> Result<(), End> {
        while let Some(answer) = self.reporter.as_ref().and_then(|r| r.answers.try_recv().ok()) {
            match answer {
                Ok(directions) => {
                    if !self.accepted {
                        // Not before: a run before this one may have been saving until now.
                        self.remember();
                        self.accepted = true;
                        self.records.begin(PANEL);
                        self.camera.begin(self.time.now());
                    }
                    // Not `now`: reading the saves can have taken minutes.
                    self.answered_at = self.time.now();
                    self.in_charge = true;
                    self.hold(Hold::Offline, false);
                    self.follow(directions, now)?;
                }
                Err(RunCallError::Replaced) => {
                    self.in_charge = false;
                    return Err(End::now(ExitReason::InternalError, "Another run has taken this one's place"));
                }
                Err(RunCallError::SessionEnded) => {
                    self.in_charge = false;
                    return Err(End::now(ExitReason::UserStopped, "The session had ended"));
                }
                Err(e) => tracing::warn!(error = %e, "a report was not answered"),
            }
        }
        let silent = now.saturating_sub(self.answered_at);
        if silent >= OFFLINE_LIMIT {
            return Err(End::now(ExitReason::InternalError, "Port OS could not be reached for 2 minutes"));
        }
        if silent >= OFFLINE_AFTER {
            self.in_charge = false;
            self.hold(Hold::Offline, true);
            self.retain_viewers(Some(Vec::new()));
        }
        Ok(())
    }

    fn follow(&mut self, directions: Directions, now: Duration) -> Result<(), End> {
        let Directions { desired_state, tasks, viewer_offers, active_viewer_ids, .. } = directions;
        let can_watch = desired_state != DesiredState::Ended
            && !self.model.audio_only()
            && (!self.model.voice_agent() || (self.called && active_viewer_ids.is_some()));
        self.retain_viewers(if can_watch { active_viewer_ids } else { Some(Vec::new()) });
        if can_watch {
            for offer in viewer_offers {
                self.greet(offer);
            }
        }
        let called_off = self.tasks.listed(&tasks);
        for task in called_off {
            self.journal.note(EventKind::TaskChanged, "A task was called off", Some(&task.id));
            if let Some(live) = &self.live {
                live.slot.cancel_tasks();
                live.app.controls().stop_because(CALLED_OFF);
                live.app.hush(CALLED_OFF);
            }
            self.tell_called_off(task.number);
        }
        match desired_state {
            DesiredState::Ended => return Err(End::new(ExitReason::UserStopped, "The session was stopped")),
            DesiredState::Paused if !self.paused => {
                self.paused = true;
                self.active_at = now;
                self.hold(Hold::TakenOver, true);
                if let Some(live) = &self.live {
                    if self.model.voice_agent() || self.model.audio_only() {
                        live.slot.relinquish_docking();
                    } else {
                        live.slot.moved_by_someone();
                    }
                }
                self.journal.note(EventKind::PersonTookOver, "A person took over", None);
                self.tell(TAKEN_OVER);
                self.back_untold = false;
                if self.status == RunStatus::Running {
                    self.say_status(RunStatus::Paused);
                }
            }
            DesiredState::Running if self.paused && self.left_remote_control() => {
                self.paused = false;
                self.active_at = now;
                self.hold(Hold::TakenOver, false);
                self.tell_handed_back();
                // Last: what was clicked before the agent heard of it was clicked while the person had it.
                self.forget_clicks_to_end();
                if self.status == RunStatus::Paused {
                    self.say_status(RunStatus::Running);
                }
            }
            DesiredState::Paused | DesiredState::Running => {}
        }
        Ok(())
    }

    fn tell_handed_back(&mut self) {
        // One it has not been told about yet is handed out after this.
        let tasks: Vec<_> = self.tasks.open().filter(|t| t.status == TaskStatus::InProgress).map(tasks::Task::line).collect();
        let text = if tasks.is_empty() {
            HANDED_BACK_IDLE.to_owned()
        } else if self.model.voice_agent() {
            "Control has returned. Wait for a new request. Do not repeat an interrupted task.".into()
        } else if self.model.audio_only() {
            // One continuous call already has these tasks. Combined they may exceed a single message.
            "The person has handed the device back. Resume the tasks still in progress. Ignore other requests made while they had it."
                .into()
        } else {
            format!("{HANDED_BACK}\n{}", tasks.join("\n"))
        };
        self.back_untold = !self.tell(&text);
    }

    fn tell_called_off(&mut self, number: usize) {
        if !self.tell(&format!("Task {number} was called off. Stop working on it.")) {
            self.called_off.push(number);
        }
    }

    /// Leaves remote control: the person's took over from ours, and the next move enters it anew.
    /// Whether that is done; if not, the device stays held and the next answer asks again.
    fn left_remote_control(&mut self) -> bool {
        let Some(live) = &self.live else { return true };
        if self.returning.is_none() {
            let slot = Arc::clone(&live.slot);
            match std::thread::Builder::new().name("droid-hand-back".into()).spawn(move || slot.leave()) {
                Ok(thread) => self.returning = Some(thread),
                Err(e) => {
                    tracing::error!(error = %e, "a thread could not be started");
                    return false;
                }
            }
        }
        let deadline = Instant::now() + LEAVE_GRACE;
        while !self.returning.as_ref().is_none_or(JoinHandle::is_finished) {
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
        }
        self.returning = None;
        true
    }

    fn retain_viewers(&mut self, active: Option<Vec<String>>) {
        if let Some(close) = self.viewers.retain_active(active) {
            self.keeper.queue(move |_| close());
        }
    }

    /// Answers somebody who wants to watch, on a thread: the relay may take its time.
    fn greet(&mut self, offer: ViewerOffer) {
        if !self.greeted.insert(offer.viewer_id.clone()) {
            return;
        }
        let (viewers, control) = (Arc::clone(&self.viewers), Arc::clone(&self.control));
        let greeting = move || {
            let ViewerOffer { viewer_id, offer_sdp, voice } = offer;
            let answered = match viewers.answer(&viewer_id, &offer_sdp, voice) {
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
        // An SFU can still forward pictures after Port OS has ended a
        // shared attachment. They cannot authorize more work or a reopen.
        let direct = self.model.voice_agent() || self.model.audio_only();
        let news = if direct && self.camera.revoked() { None } else { self.camera.look(now)? };
        if direct && self.camera.revoked() {
            self.hold(Hold::Lost, true);
            return Err(End::now(ExitReason::DeviceLost, "Port OS ended access to the camera"));
        }
        match news {
            None => {}
            Some(CameraNews::Opened(device)) => {
                self.hearing.listen(device.as_ref());
                match &self.live {
                    Some(live) => live.slot.replace(Some(device.as_ref())),
                    None => self.go_live(&DeviceSlot::new(device.as_ref(), self.away))?,
                }
            }
            Some(CameraNews::Seeing) => {
                self.hold(Hold::Blind, false);
                self.hold(Hold::Lost, false);
                tracing::info!("the camera is on");
            }
            Some(CameraNews::Frozen) => {
                self.hold(Hold::Blind, true);
                self.journal.note(EventKind::Error, "The camera stopped; waiting for it to come back", None);
            }
            Some(CameraNews::Stopped(device)) => {
                self.hold(Hold::Blind, true);
                // Its speaker goes with it. The next one is not taken to work before its camera shows a picture:
                // Port OS opens a camera that has just dropped out at once, and may never reach it.
                self.hold(Hold::Lost, true);
                self.journal.note(EventKind::Error, "The camera stopped; opening it again", None);
                let slot = self.live.as_ref().map(|live| Arc::clone(&live.slot));
                if let Some(slot) = &slot {
                    slot.replace(None);
                }
                let theirs = self.paused;
                let microphone = self.hearing.stop();
                // The stop goes before the goodbye, and the device may answer neither.
                let close = move || {
                    if let Some(Err(e)) = slot.map(|slot| slot.stop()) {
                        tracing::warn!(error = %e, "the device did not take the stop");
                    }
                    drop(microphone);
                    if theirs { device.let_go() } else { device.close() }
                };
                if let Err(e) = std::thread::Builder::new().name("droid-device-close".into()).spawn(close) {
                    tracing::error!(error = %e, "the old camera session could not be closed");
                }
            }
        }
        Ok(())
    }

    /// Draws the panel over the device, now that it is known what the device can do.
    fn go_live(&mut self, slot: &Arc<DeviceSlot>) -> Result<(), End> {
        slot.hold(Hold::Blind, true);
        slot.hold(Hold::Lost, true);
        slot.hold(Hold::NoModel, true);
        slot.hold(Hold::TakenOver, self.paused);
        let taken_over = self.paused.then_some(Hold::TakenOver);
        for hold in [Hold::Blind, Hold::Lost, Hold::NoModel].into_iter().chain(taken_over) {
            self.records.trace().row("hold", json!({ "why": hold.why(), "on": true }));
        }
        let macros = self.folder.device(&self.env.endpoint_id);
        let panel = Panel::new(PANEL.width, PANEL.height);
        let app = App::start_with(slot.parts(), self.frames.clone(), panel, Arc::clone(self.records.trace()), &macros)
            .map_err(|e| End::now(ExitReason::InternalError, format!("The panel could not be started: {e}")))?;
        app.controls().on_hold(self.journal.holds());
        if !self.talks {
            let viewers = Arc::clone(&self.viewers);
            app.on_frame(move |w, h, rgba| viewers.push_frame(w, h, rgba));
        }
        let asked_to_end = self.asked_to_end.0.clone();
        app.on_end(move || _ = asked_to_end.send(()));
        let app = Arc::new(app);
        let speech = self.voice.clone().and_then(|voice| {
            Speech::start(voice, Arc::clone(slot), Arc::clone(&app), self.journal.clone(), self.time.clone())
                .inspect_err(|e| tracing::error!(error = %e, "the droid cannot speak: a thread could not be started"))
                .ok()
        });
        if let Some(Kept { midi, notebook, messages, devices, own, volume, began }) = self.kept.take() {
            let running = self.running(&app, speech.is_some());
            let before = began.map_or(self.time.now(), |day| self.time.since(day));
            app.offer_apps(
                Arc::clone(slot) as _,
                Given {
                    midi,
                    notebook,
                    messages,
                    devices,
                    own,
                    home: Arc::clone(&self.home),
                    voice: speech.is_some(),
                    volume,
                    before,
                    running,
                    store: Arc::clone(&self.saved) as _,
                },
            );
        }
        self.live = Some(Live { app, slot: Arc::clone(slot), speech });
        Ok(())
    }

    /// What this session was started with, for the agent to read.
    fn running(&self, app: &App, speaks: bool) -> me::Running {
        let env = self.env;
        let hears = self.hearing.on();
        me::Running {
            profile: me::Profile {
                name: env.name.clone(),
                instructions: env.standing_instructions.clone(),
                behavior: env.replaced.behavior.clone(),
                effort: env.effort.and_then(|e| me::Effort::named(e.as_str())),
            },
            device: env.replaced.device(app.pan_tilts()).unwrap_or_else(|| app.device_guide()),
            behavior: behavior(speaks, hears),
            always: if hears { OBEY_STOP.into() } else { String::new() },
        }
    }

    fn watch_call(&mut self, now: Duration) -> Result<(), End> {
        if self.hung_up.is_some() {
            // The device is not held for that: it may be saying the last words.
            return Ok(());
        }
        let news = self.call.look(now)?;
        self.hear_note();
        match news {
            None => {}
            Some(CallNews::Open) => {
                self.called = true;
                if self.model.voice_agent() || self.model.audio_only() {
                    self.hearing.mute(self.live.as_ref().is_none_or(|live| live.slot.held().is_some()));
                }
                self.records.trace().row("model", json!({ "what": "open" }));
                let told = std::mem::take(&mut self.told);
                for number in told {
                    self.started(number, now);
                }
                if !self.idle_call {
                    self.active_at = now;
                }
                self.early = None;
                self.hold(Hold::NoModel, false);
                if let Some(live) = &self.live {
                    live.app.disarm_end();
                }
                // What happened while there was no call.
                for number in std::mem::take(&mut self.called_off) {
                    self.tell_called_off(number);
                }
                if self.paused {
                    self.tell(TAKEN_OVER);
                } else if self.back_untold {
                    self.tell_handed_back();
                }
                if self.closing {
                    self.tell(self.closing_words());
                }
                self.say_status(if self.paused { RunStatus::Paused } else { RunStatus::Running });
            }
            Some(CallNews::Ended(ended)) => self.call_ended(ended, now)?,
        }
        if self.hung_up.is_some() {
            return Ok(());
        }
        // Off from the moment a call is being made: the model may act before this side has seen that
        // the call is open. The device obeys nobody else, and the calls before this one are over.
        if !self.call.calling() {
            self.early = None;
        } else if self.early.is_none() && self.driving() {
            self.early = Some(Instant::now());
        }
        let early = self.early.is_some_and(|since| since.elapsed() >= EARLY_LIMIT);
        self.hold(Hold::NoModel, self.call.idle() || early);
        if self.call.wants_call(now) && self.camera.seeing() && self.live.is_some() {
            self.call_model(now)?;
        }
        self.look_at_call(now);
        if self.driving() {
            self.active_at = now;
        }
        Ok(())
    }

    /// Makes a call to the model.
    fn call_model(&mut self, now: Duration) -> Result<(), End> {
        let Some(live) = &self.live else { return Ok(()) };
        let open: Vec<_> = self.tasks.open().cloned().collect();
        if self.talks {
            // Only calls placed by Port OS already include the oldest open task.
            if !self.model.audio_only() && !self.model.voice_agent() {
                self.told = open.first().map(|t| t.number).into_iter().collect();
            }
            let setup = self.talking()?;
            self.records.trace().row("model", json!({ "what": "calling" }));
            self.hold(Hold::NoModel, false);
            self.call.start(setup, now);
            return Ok(());
        }
        self.told = open.iter().map(|t| t.number).collect();
        let named = self.saved.named();
        let tabs = live.app.tabs_guide();
        let mut instructions = opening(Facts {
            device: self.env.replaced.device(live.app.pan_tilts()).unwrap_or_else(|| live.app.device_guide()),
            behavior: self.env.replaced.behavior.as_deref(),
            book: &live.app.book(),
            tabs,
            speaks: live.speech.is_some(),
            hears: self.hearing.on(),
            may_pick_name: self.env.ask_for_name && named.is_none(),
            by_flow: self.env.started_by_flow,
        });
        // One without a name goes by the one it picks at once.
        let name = if self.env.name.is_empty() { named.unwrap_or_default() } else { self.env.name.clone() };
        let own = me::Profile { name, instructions: self.env.standing_instructions.clone(), ..me::Profile::default() };
        instructions.push_str(&own.told());
        instructions.push_str(&self.background);
        if let Some(input) = &self.env.input {
            instructions.push_str(&started_by(input));
        }
        for task in &open {
            instructions.push_str("\n\n");
            instructions.push_str(&task.line());
        }
        self.records
            .trace()
            .row("model", json!({ "what": "calling", "instructions": instructions, "effort": self.env.effort.map(Effort::as_str) }));
        let setup = CallSetup {
            surface: self.frames.surface(),
            hears: self.hearing.for_call(),
            input: Box::new(live.app.input()),
            writes: Some(self.noted(live.speech.as_ref().map(Speech::writer))),
            instructions,
            effort: self.env.effort,
            sent: self.records.pictures(),
            speaker: None,
            end_call: None,
            voice_device: None,
            greeting: None,
            memory: Some(self.memory.clone()),
            stop: Stop::new(),
        };
        self.hold(Hold::NoModel, false);
        self.call.start(setup, now);
        Ok(())
    }

    /// A call placed by Port OS already has instructions. A direct voice call needs ours.
    fn talking(&mut self) -> Result<CallSetup, End> {
        let Some(live) = &self.live else { return Err(End::now(ExitReason::InternalError, "There is no device to talk through")) };
        let failed = |e| End::now(ExitReason::InternalError, format!("The camera's picture could not be passed on: {e}"));
        let surface = if self.model.audio_only() || self.model.voice_agent() {
            live.slot.interruptible_speech();
            // The voice transport never sees pictures. An authorized viewer
            // can watch only in agent mode, with a configured relay.
            if self.model.voice_agent() && self.env.relay.is_some() {
                self.eyes = Some(Eyes::watch(Arc::clone(&live.slot), Arc::clone(&self.viewers), None).map_err(failed)?);
            }
            droid_model::surface(Size::new(2, 2)).0
        } else {
            let (eyes, surface) = Eyes::open(Arc::clone(&live.slot), Arc::clone(&self.viewers)).map_err(failed)?;
            self.eyes = Some(eyes);
            surface
        };
        let device = self.model.voice_agent().then(|| {
            agent::Device::new(
                Arc::clone(&live.slot),
                Arc::clone(&live.app),
                self.stop.clone(),
                self.env.allow_movement && self.hearing.on(),
            )
        });
        let mut instructions = String::new();
        if let Some(agent) = &device {
            instructions = agent.instructions();
            if let Some(text) = self.env.replaced.device(live.slot.pan_tilts() || live.slot.stationary()) {
                let _ = write!(instructions, "\n\n{text}");
            }
        } else if self.model.audio_only() {
            instructions.push_str(
                "You are an automated assistant on an audio-only call. You cannot see or control devices. \
                Greet the visitor as instructed. When finished or asked to stop, say goodbye and call end_call.",
            );
        }
        if !instructions.is_empty() {
            let profile =
                me::Profile { name: self.env.name.clone(), instructions: self.env.standing_instructions.clone(), ..Default::default() };
            instructions.push_str(&profile.told());
            if let Some(behavior) = &self.env.replaced.behavior {
                let _ = write!(instructions, "\n\n{behavior}");
            }
            if let Some(input) = &self.env.input {
                instructions.push_str(&started_by(input));
            }
        }
        let voice_device: Option<Arc<dyn droid_model::VoiceDevice>> = if let Some(device) = device {
            Some(Arc::new(device))
        } else if self.model.audio_only() {
            Some(Arc::new(talking::Talkback(Arc::clone(&live.slot))))
        } else {
            None
        };
        let hanging_up = self.hanging_up.0.clone();
        let setup = CallSetup {
            surface,
            hears: self.hearing.for_call(),
            input: Box::new(live.app.input()),
            writes: None,
            sent: None,
            speaker: Some(speaker(Arc::clone(&live.slot), Arc::clone(&self.viewers), self.journal.clone())),
            end_call: Some(Box::new(move |note| _ = hanging_up.send(note))),
            voice_device,
            greeting: self.env.greeting.clone(),
            instructions,
            effort: None,
            memory: None,
            stop: Stop::new(),
        };
        Ok(setup)
    }

    /// Takes the note that a model which talks hangs up with. It says goodbye after that.
    fn hear_note(&mut self) {
        for note in self.hanging_up.1.try_iter() {
            self.visit_note.get_or_insert_with(|| note.trim().chars().take(NOTE_MAX).collect());
        }
    }

    /// How long before the session's end the agent is told, and the run ends.
    fn before_the_end(&self) -> (Duration, Duration) {
        if self.talks || self.env.max_time.is_some_and(|max| max < SHORT) {
            (WARN_BEFORE_SHORT, LEAVE_BEFORE_SHORT)
        } else {
            (WARN_BEFORE, LEAVE_BEFORE)
        }
    }

    fn closing_words(&self) -> &'static str {
        match self.before_the_end().0 {
            WARN_BEFORE_SHORT if self.talks => CLOSING_TALK,
            WARN_BEFORE_SHORT => CLOSING_SHORT,
            _ => CLOSING,
        }
    }

    /// Notes whether the model does something, and whether it has lost its memory.
    fn look_at_call(&mut self, now: Duration) {
        if let Some(state) = self.call.state() {
            let forgot = state.forgot;
            // A delegated observation can take longer than the visitor's silence limit.
            // The delegate has its own deadline, and the session's hard expiry still applies.
            if state.speech != self.speech || self.model.voice_agent() && state.thinking {
                self.speech = state.speech;
                self.spoke_at = now;
                self.active_at = now;
            }
            let ends_at = state.ends_at.clone().filter(|_| !self.end_known);
            let texts = self.texts.load(Ordering::Relaxed);
            let acts = state.actions != self.actions || texts != self.texts_seen;
            // A model that has just been called thinks about what it is told, and need not do anything.
            if acts || state.thinking && !self.idle_call {
                self.idle_call &= !acts;
                self.actions = state.actions;
                self.texts_seen = texts;
                self.active_at = now;
            }
            if forgot && !self.forgot {
                self.forgot = true;
                self.journal.note(EventKind::HistoryLost, "The model did not take its saved memory and started without it", None);
            }
            if let Some(ends_at) = ends_at {
                self.ends_with_call(&ends_at);
            }
        }
    }

    /// Takes over when the session ends from the call: its time counts from when it was placed.
    fn ends_with_call(&mut self, ends_at: &str) {
        self.end_known = true;
        let Some(day) = parse(ends_at) else {
            return tracing::warn!("when the session ends is not readable: it ends as it was to at its start");
        };
        self.due.session_ends = if self.model.voice_agent() || self.model.audio_only() {
            self.due.session_ends.min(self.time.at(day))
        } else {
            self.time.at(day)
        };
        self.closing = false;
    }

    /// What the end of a call means for the run. An `Ok` without `hung_up` is another call.
    fn call_ended(&mut self, Ended { why, reason }: Ended, now: Duration) -> Result<(), End> {
        self.actions = 0;
        self.idle_call = why == EndKind::Idle;
        let what = if why == EndKind::HungUp { "hung up" } else { "dropped" };
        self.records.trace().row("model", json!({ "what": what, "why": reason }));
        match why {
            EndKind::HungUp => {
                self.hung_up = Some(now);
                if let Some(live) = &self.live {
                    live.app.controls().stop_because(HUNG_UP);
                }
                return Ok(());
            }
            EndKind::Expired if self.talks => {
                return Err(End::new(ExitReason::TimeLimit, "The call reached its time limit"));
            }
            EndKind::Refused if self.talks => {
                return Err(End::new(ExitReason::ModelRefused, format!("The call was ended: {reason}")));
            }
            _ if self.talks => {
                return Err(End::new(ExitReason::ModelLost, format!("The call to the model was lost ({reason})")));
            }
            EndKind::Refused => {
                return Err(End::new(ExitReason::ModelRefused, format!("The model's service ended the call ({reason})")));
            }
            EndKind::Idle if self.env.started_by_flow => {
                return Err(End::new(ExitReason::AgentFinished, "The model's service ended the call: nothing happened any more"));
            }
            EndKind::Idle | EndKind::Expired | EndKind::Lost => {}
        }
        self.journal.note(EventKind::Error, format!("The call to the model ended ({reason}); calling again"), None);
        Ok(())
    }

    fn driving(&self) -> bool {
        self.live.as_ref().is_some_and(|live| {
            let status = live.app.controls().status();
            status.running.is_some()
                || status.queued_ms > 0
                || status.held.is_some()
                || status.turning.is_some()
                || status.holding.is_some()
                || live.app.playing().is_some()
        })
    }

    /// What goes on by itself, in words for the next run: the move that is held, and the music.
    fn held(&self) -> Option<[Option<String>; 2]> {
        let app = &self.live.as_ref()?.app;
        let held = app.controls().status().holding.map(|held| format!("{} was being repeated", held.name));
        let music = app.playing().map(|name| format!("{PLAYED}{name}"));
        (held.is_some() || music.is_some()).then_some([held, music])
    }

    /// `text` as the trace may have it: nothing of a visit is kept, and a task can name the visitor.
    fn traced<'t>(&self, text: &'t str) -> Option<&'t str> {
        (!self.talks).then_some(text)
    }

    /// Says something to the model, if it is there.
    fn tell(&mut self, text: &str) -> bool {
        self.tell_at(text, None)
    }

    fn tell_at(&mut self, text: &str, requested: Option<Instant>) -> bool {
        let ok = self.call.say(text, requested);
        self.records.trace().row("told", json!({ "text": self.traced(text), "ok": ok }));
        ok
    }

    /// `writes`, if anything is, with what the model writes counted and in the trace too.
    fn noted(&self, mut writes: Option<Writes>) -> Writes {
        let trace = Arc::clone(self.records.trace());
        let texts = Arc::clone(&self.texts);
        Box::new(move |text| {
            texts.fetch_add(1, Ordering::Relaxed);
            trace.row("wrote", json!({ "text": text }));
            if let Some(writes) = &mut writes {
                writes(text);
            }
        })
    }

    fn started(&mut self, number: usize, now: Duration) {
        let id = self.tasks.open().find(|t| t.number == number && t.status == TaskStatus::Queued).map(|t| t.id.clone());
        self.tasks.started(number);
        self.idle_call = false;
        if let Some(id) = id {
            self.journal.note(EventKind::TaskChanged, "The agent started on a task", Some(&id));
        }
        self.active_at = now;
    }

    fn hand_out_tasks(&mut self, now: Duration) {
        while !self.paused
            && !self.closing
            && self.ending.is_none()
            && self.visit_note.is_none()
            && self.call.open()
            // Delayed server speech from before a hold can still interrupt
            // work until the provider confirms the old input has been cleared.
            && (!(self.model.voice_agent() || self.model.audio_only()) || self.live.as_ref().is_some_and(|live| live.slot.voice_ready()))
            && let Some(task) = self.tasks.next()
        {
            // Check the complete instruction (including the task number) before queuing it.
            // A permanent refusal would otherwise block this task and everything behind it.
            let line = task.line();
            if line.len() > self.model.max_text_bytes() {
                self.tasks.reject(task.number);
                self.journal.note(EventKind::TaskChanged, "A task was too long for the model and was dropped", Some(&task.id));
                self.due.save_wanted.get_or_insert(now);
                continue;
            }
            if !self.tell_at(&line, Some(Instant::now())) {
                return;
            }
            self.started(task.number, now);
        }
    }

    /// Takes the tasks the agent was told about for done once it has come to rest.
    fn finish_tasks(&mut self, now: Duration) {
        if !self.call.open() || self.live.as_ref().is_none_or(|live| live.slot.held().is_some()) {
            self.held_at = now;
        }
        if now.saturating_sub(self.active_at.max(self.held_at)) < FINISHED_AFTER {
            return;
        }
        self.settle_tasks(now);
    }

    fn settle_tasks(&mut self, now: Duration) {
        let finished = self.tasks.finished();
        for task in finished {
            self.journal.note(EventKind::TaskChanged, "The agent finished with a task", Some(&task.id));
            self.due.save_wanted.get_or_insert(now);
        }
    }

    /// Notes that the agent clicked End session. Not while a person has the device: the session is theirs
    /// then.
    fn hear_end(&mut self, now: Duration) {
        let asked = self.asked_to_end.1.try_iter().count() > 0;
        if self.paused {
            self.ending = None;
        } else if asked {
            self.ending.get_or_insert(now);
        }
    }

    /// Clicks on End session from while a person had the device count for nothing.
    fn forget_clicks_to_end(&mut self) {
        if let Some(live) = &self.live {
            live.app.disarm_end();
        }
        self.asked_to_end.1.try_iter().for_each(drop);
        self.ending = None;
    }

    /// Whether something the agent wrote is being said, or waits for it.
    fn speaking(&self) -> bool {
        self.live.as_ref().and_then(|live| live.speech.as_ref()).is_some_and(|speech| !speech.quiet())
    }

    /// The end after the agent hung up or clicked End session. It is through with what it was told to do, or it would
    /// not have.
    fn through(&mut self, now: Duration) -> End {
        self.settle_tasks(now);
        if self.hung_up.is_some() || self.visit_note.is_some() {
            return End::new(ExitReason::AgentFinished, "The agent hung up");
        }
        End::new(ExitReason::AgentFinished, "The agent ended the session")
    }

    /// Ends the session once the agent has clicked End session or hung up, and has said its last words.
    fn end_when_asked(&mut self, now: Duration) -> Result<(), End> {
        let Some(since) = self.hung_up.or(self.ending) else { return Ok(()) };
        if self.speaking() && now.saturating_sub(since) < LAST_WORDS {
            return Ok(());
        }
        Err(self.through(now))
    }

    /// Shows on the panel what holds the device, or else that the session is ending, that a text could not be said a
    /// moment ago, or the task at hand.
    fn show_note(&mut self) {
        let Some(live) = &self.live else { return };
        let task = self.tasks.open().last().map(tasks::Task::line);
        let ending = self.hung_up.or(self.ending).map(|_| ENDING.to_owned());
        let note = live.slot.held().map(|h| h.why().to_owned()).or(ending).or_else(|| live.speech.as_ref()?.trouble()).or(task);
        if note != self.note {
            live.app.set_note(note.clone());
            self.records.trace().row("note", json!({ "text": note.as_deref().and_then(|note| self.traced(note)) }));
            self.note = note;
        }
    }

    fn check_time(&mut self, now: Duration) -> Result<(), End> {
        if self.live.as_ref().is_some_and(|live| live.app.making()) {
            // It waits for that, and ends by itself after some minutes.
            self.active_at = now;
        }
        let quiet = now.saturating_sub(self.active_at);
        let (warn, leave) = self.before_the_end();
        if now + leave >= self.due.session_ends {
            return Err(End::new(ExitReason::TimeLimit, "The session reached its time limit"));
        }
        if now + warn >= self.due.session_ends && !self.closing {
            self.closing = true;
            self.tell(self.closing_words());
        }
        if self.talks {
            return self.check_talk(now);
        }
        let keys_left = self.due.keys_end.saturating_sub(now);
        // Not while the agent says its last words: another run would know nothing of the end.
        if self.ending.is_none()
            && self.hung_up.is_none()
            && self.due.keys_end < self.due.session_ends
            && (keys_left <= RENEW_LATEST || keys_left <= RENEW_BEFORE && quiet >= LULL)
        {
            if keys_left > RENEW_NOW
                && let (Some(held), Some(live)) = (self.held(), &self.live)
            {
                live.app.controls().release_hold(MOVES_ON);
                live.app.hush(MOVES_ON);
                // The music has ended by the next look, while the hold may still finish its pass.
                self.let_go.get_or_insert(held);
                return Ok(());
            }
            return Err(End::new(ExitReason::Renew, "One of the run's keys is about to run out"));
        }
        if self.status == RunStatus::Starting {
            // Opening the camera and the call have limits of their own.
            return Ok(());
        }
        if self.env.started_by_flow {
            let spoken = self.hearing.spoken();
            if self.speaking() || std::mem::replace(&mut self.spoken, spoken) != spoken {
                self.spoke_at = now;
            }
            // Not while a person drives, or the model or the camera is on its way back: that has limits of its own.
            let quiet_since = self.active_at.max(self.spoke_at).max(self.held_at);
            if now.saturating_sub(quiet_since) >= FLOW_QUIET_LIMIT {
                return Err(End::new(ExitReason::AgentFinished, "Quiet for a minute"));
            }
            if quiet >= QUIET_LIMIT {
                return Err(End::new(ExitReason::AgentFinished, "Quiet for 10 minutes"));
            }
        }
        if quiet >= QUIET_LIMIT {
            return Err(End::new(ExitReason::Standby, "Quiet for 10 minutes"));
        }
        Ok(())
    }

    /// The limits of a session with a model that talks.
    fn check_talk(&mut self, now: Duration) -> Result<(), End> {
        if !self.called {
            if !self.accepted || now.saturating_sub(self.began_at) < CALL_WITHIN {
                return Ok(());
            }
            let (reason, message) = if self.camera.seeing() {
                (ExitReason::ModelLost, "The call to the model did not open within a minute")
            } else {
                (ExitReason::DeviceLost, "No camera picture within a minute")
            };
            return Err(End::new(reason, message));
        }
        // Nobody can be heard while the device is held, and a call that the agent has hung up ends by itself.
        if self.visit_note.is_none() && now.saturating_sub(self.spoke_at.max(self.held_at)) >= SILENCE_LIMIT {
            self.visit_note = Some(NOBODY_SPOKE.into());
            return Err(End::new(ExitReason::AgentFinished, "Nobody spoke for 15 seconds"));
        }
        Ok(())
    }

    /// Writes events and saves when they are due and the writes before them are done.
    fn write_down(&mut self, now: Duration) {
        if now >= self.due.save {
            self.due.save_wanted.get_or_insert(now);
        }
        if !self.keeper.idle() {
            return;
        }
        // What was made took minutes: it is written at once.
        self.save_own(false);
        if now >= self.due.events {
            self.due.events = now + EVENTS_EVERY;
            self.write_events();
            self.save_tabs();
            self.records.write();
            // Closing a viewer's connection may take a moment too.
            let viewers = Arc::clone(&self.viewers);
            self.keeper.run(move |_| viewers.tidy());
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

    fn write_events(&mut self) {
        if self.accepted {
            self.keeper.events(&self.journal);
        }
    }

    /// Writes the pads, the notebook and what else the tabs keep if they have changed, unless another run may have them by now: each
    /// is one file, and that run's would be lost. One that cannot be written is tried again, and stays as it is
    /// for this run.
    fn save_tabs(&mut self) {
        if !self.in_charge {
            return;
        }
        let Some(app) = self.live.as_ref().map(|live| Arc::clone(&live.app)) else { return };
        if let Some(pads) = app.midi_changes() {
            let (app, journal) = (Arc::clone(&app), self.journal.clone());
            self.keeper.run(move |folder| {
                let saved = folder.save_midi(&pads);
                if let Err(e) = &saved {
                    tracing::warn!(error = %e, "the pads and patterns could not be written");
                }
                if app.midi_stored(saved.is_ok()) {
                    journal.note(EventKind::Error, "The pads and patterns could not be saved", None);
                }
            });
        }
        if let Some(volume) = app.volume_changes() {
            let (app, endpoint) = (Arc::clone(&app), self.env.endpoint_id.clone());
            self.keeper.run(move |folder| {
                if let Err(e) = folder.save_volume(&endpoint, volume) {
                    tracing::warn!(error = %e, "the volume could not be written");
                    app.volume_unsaved();
                }
            });
        }
        for tab in [Tab::Messages, Tab::Devices] {
            if let Some(marks) = app.marks_changes(tab) {
                let app = Arc::clone(&app);
                self.keeper.run(move |folder| {
                    if let Err(e) = folder.save_marks(&tab.label().to_lowercase(), &marks) {
                        tracing::warn!(?tab, error = %e, "what the tab keeps could not be written");
                        app.marks_unsaved(tab);
                    }
                });
            }
        }
        self.save_own(true);
        let Some(book) = app.notebook_changes() else { return };
        let (local, journal) = (self.memory.join(NOTEBOOK), self.journal.clone());
        self.keeper.run(move |folder| {
            let saved = folder.save_notebook(&book, &local);
            if let Err(e) = &saved {
                tracing::warn!(error = %e, "the notebook could not be written");
            }
            if app.notebook_stored(saved.is_ok()) {
                journal.note(EventKind::Error, "The notebook could not be saved", None);
            }
        });
    }

    /// Writes the agent's own apps; with `all` also what they keep.
    fn save_own(&mut self, all: bool) {
        let Some(app) = self.live.as_ref().filter(|_| self.in_charge).map(|live| Arc::clone(&live.app)) else { return };
        let changes = app.own_changes(all);
        if changes.is_empty() {
            return;
        }
        self.keeper.run(move |folder| {
            for change in changes {
                if let Err(e) = own::write(folder.root(), &change) {
                    tracing::warn!(error = %e, "an app of the agent's own could not be written");
                    app.own_unwritten(change);
                }
            }
        });
    }

    /// Writes a save. One that fails is tried again when the next is due.
    fn save(&mut self) {
        if !self.accepted {
            return;
        }
        self.hear_note();
        let state = SavedState {
            last_event: self.journal.last(),
            tasks: self.tasks.saved(),
            note: self.visit_note.clone().filter(|note| !note.is_empty()),
            away_from_dock: !self.model.voice_agent()
                && !self.model.audio_only()
                && self.live.as_ref().map_or(self.away, |l| l.slot.away()),
            ..SavedState::default()
        };
        self.keeper.save(&self.model, self.memory.clone(), state, self.time.stamp(), &self.journal);
    }
}
