//! One run of a droid against mocks, on a clock the test moves.

#![allow(dead_code, clippy::unwrap_used, clippy::panic, reason = "each test file uses its part")]

use std::path::{Path, PathBuf};
use std::sync::{Arc, Condvar, Mutex};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use droid_apps::bench::{Bench, Drawer, Street, spot};
use droid_apps::canvas::Canvas;
use droid_apps::devices::DevicesApp;
use droid_apps::home::{Device, Marks, People, Person};
use droid_apps::macros::Macros;
use droid_apps::me::{MeApp, Running};
use droid_apps::messages::MessagesApp;
use droid_apps::midi::{Midi, State};
use droid_apps::notebook::Notebook;
use droid_apps::notes::NotesApp;
use droid_devices::Bounds;
use droid_model::{Effort, GptLiveModel, Model, Stop, Timing, UdpPath};
use droid_moves::builtins;
use droid_moves::line::Limits;
use droid_own::{Kept, Maker, MyApps, Shelf, Version};
use droid_runner::apps::{BAR, Tab, tabs};
use droid_runner::controls::Clock;
use droid_runner::log::{Log, LogFormat};
use droid_runner::macros::Book;
use droid_runner::panel::{Panel, PanelButton};
use droid_runner::relay::RelayConfig;
use droid_runner::serve::builder::NoBuilder;
use droid_runner::serve::env::RunEnv;
use droid_runner::serve::folder::{Event, EventKind, Folder, Save};
use droid_runner::serve::instructions::Replaced;
use droid_runner::serve::journal::Journal;
use droid_runner::serve::records::Records;
use droid_runner::serve::speech::Voice;
use droid_runner::serve::talking::ThroughPortOs;
use droid_runner::serve::time::RunTime;
use droid_runner::serve::{Deps, serve};
use portos_cloud::agent_runs::{Exit, ExitReason, RunStatus};
use portos_testkit::droid::{ScriptedDevice, ScriptedModel, ScriptedPortOs, ToneVoice};
use portos_testkit::gpt_live::FakeLive;
use tracing_subscriber::layer::SubscriberExt as _;

pub const DEADLINE: Duration = Duration::from_secs(30);
pub const SECOND: Duration = Duration::from_secs(1);
pub const MINUTE: Duration = Duration::from_mins(1);

/// Waits in real time, without moving the run's clock.
pub fn until(what: &str, mut f: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !f() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// A clock that stands still until the test moves it. The run's two loops wait on it, one turn at a
/// time: the test starts a turn and waits until a loop has been through one that began in it, and so
/// has seen the new time and done what it calls for. In between they look again now and then, for
/// what happens in real time.
#[derive(Default)]
pub struct TestClock {
    hands: Mutex<Hands>,
    moved: Condvar,
}

#[derive(Default)]
struct Hands {
    now: Duration,
    turn: u64,
    /// The turn each loop has begun, and the last it has been all the way through.
    begun: [u64; 2],
    done: [u64; 2],
}

/// The loops, as places in [`Hands`].
const REPORTER: usize = 0;
const RUN: usize = 1;
const RUN_THREAD: &str = "test-run";
/// How often a loop looks again when the test does nothing.
const IDLE: Duration = Duration::from_millis(1);

impl Clock for TestClock {
    fn now(&self) -> Duration {
        self.hands.lock().unwrap().now
    }
    fn block_for(&self, _: Duration) -> Duration {
        let me = match std::thread::current().name() {
            Some("droid-reports") => REPORTER,
            Some(RUN_THREAD) => RUN,
            _ => return Duration::from_micros(50),
        };
        let mut hands = self.hands.lock().unwrap();
        hands.done[me] = hands.begun[me];
        self.moved.notify_all();
        let (mut hands, idled) = self.moved.wait_timeout_while(hands, IDLE, |h| h.turn == h.begun[me]).unwrap();
        hands.begun[me] = hands.turn;
        // Even the shortest wait can take a system many milliseconds: none in a turn. After an idle one
        // the caller waits with its own lock free, for others to get it.
        if idled.timed_out() { Duration::from_micros(50) } else { Duration::ZERO }
    }
}

impl TestClock {
    /// Moves on by `by` and waits until both loops have been through it, the run after the reporter:
    /// it has the answers then. Gives up when `over`.
    fn step(&self, by: Duration, over: impl Fn() -> bool) {
        let mut hands = self.hands.lock().unwrap();
        hands.now += by;
        for one in [REPORTER, RUN] {
            hands.turn += 1;
            let turn = hands.turn;
            self.moved.notify_all();
            let deadline = Instant::now() + DEADLINE;
            while hands.done[one] < turn && !over() {
                assert!(Instant::now() < deadline, "the run is stuck");
                hands = self.moved.wait_timeout(hands, Duration::from_millis(5)).unwrap().0;
            }
        }
    }
}

/// A run, and everything it touches.
pub struct Rig {
    pub clock: Arc<TestClock>,
    pub port_os: ScriptedPortOs,
    pub model: ScriptedModel,
    /// What the calls of a run that `talks` go to.
    pub live: FakeLive,
    pub device: ScriptedDevice,
    pub voice: ToneVoice,
    /// The owner's other devices and address book.
    pub street: Arc<Street>,
    pub stop: Stop,
    pub env: RunEnv,
    /// The log and the trace cannot be written while this is held.
    pub records: Arc<Mutex<()>>,
    folder: Arc<tempfile::TempDir>,
    run: Option<JoinHandle<Exit>>,
}

/// What differs from one test's run to another's.
#[allow(clippy::struct_excessive_bools, reason = "independent facts about one run, not one state")]
pub struct Plan {
    pub number: u64,
    /// The agent's name, if it has one.
    pub name: &'static str,
    /// The keys run out this long from now.
    pub keys: Duration,
    /// The session ends this long from now.
    pub session: Duration,
    /// The droid has a voice.
    pub speaks: bool,
    pub microphone: bool,
    /// What the owner put in place of the built-in instructions and effort.
    pub replaced: Replaced,
    pub effort: Option<Effort>,
    /// The apps that are on, if Port OS says so.
    pub apps: Option<&'static [&'static str]>,
    /// A flow started the session.
    pub by_flow: bool,
    /// What started it, as JSON.
    pub input: Option<&'static str>,
    pub max_time: Option<Duration>,
    pub greeting: Option<&'static str>,
    /// The model is GPT-Live, not the scripted one.
    pub talks: bool,
    /// What viewers are reached through.
    pub relay: Option<RelayConfig>,
    /// A voice provider in place of GPT-Live.
    pub voice_model: Option<Arc<dyn Model>>,
    pub allow_movement: bool,
    pub allow_talkback: bool,
    pub driver: Option<Arc<dyn droid_devices::DeviceDriver>>,
    /// Makes the apps that the droid asks for; without one none are made.
    pub maker: Option<Arc<dyn Maker>>,
}

impl Default for Plan {
    fn default() -> Plan {
        Plan {
            number: 1,
            name: "",
            keys: Duration::from_hours(25),
            session: Duration::from_hours(24),
            speaks: true,
            microphone: true,
            replaced: Replaced::default(),
            effort: None,
            apps: None,
            by_flow: false,
            input: None,
            max_time: None,
            greeting: None,
            talks: false,
            relay: None,
            voice_model: None,
            allow_movement: false,
            allow_talkback: false,
            driver: None,
            maker: None,
        }
    }
}

impl Rig {
    /// A run whose mocks are as `before` left them.
    pub fn start(plan: &Plan, before: impl FnOnce(&Rig)) -> Rig {
        Rig::in_folder(Arc::new(tempfile::tempdir().unwrap()), plan, before)
    }

    fn in_folder(folder: Arc<tempfile::TempDir>, plan: &Plan, before: impl FnOnce(&Rig)) -> Rig {
        let clock = Arc::new(TestClock::default());
        let time = RunTime::new(Arc::clone(&clock) as Arc<dyn Clock>);
        let now = droid_runner::serve::time::parse(&time.stamp()).unwrap();
        let env = RunEnv {
            run_id: format!("run-{}", plan.number),
            run_number: plan.number,
            session: "port1/principals/p/agent-sessions/4f0d".into(),
            endpoint_id: "port1/endpoints/9c1e".into(),
            run_expires_at: now + plan.keys,
            session_expires_at: now + plan.session,
            name: plan.name.into(),
            standing_instructions: "Be kind to the cat.".into(),
            replaced: plan.replaced.clone(),
            effort: plan.effort,
            apps: plan.apps.map(|on| on.iter().map(|name| (*name).to_owned()).collect()),
            started_by_flow: plan.by_flow,
            input: plan.input.map(Into::into),
            max_time: plan.max_time,
            greeting: plan.greeting.map(Into::into),
            ask_for_name: plan.name.is_empty(),
            api_url: String::new(),
            model_runtime: plan.voice_model.as_ref().map_or(if plan.talks { "GPT_LIVE" } else { "SCRIPTED" }, |m| m.runtime()).into(),
            model_url: String::new(),
            folder: folder.path().to_owned(),
            portos_token: String::new(),
            report_token: String::new(),
            chatgpt_token: String::new(),
            chatgpt_account: String::new(),
            relay: plan.relay.clone(),
            grok: None,
            allow_movement: plan.allow_movement,
            allow_talkback: plan.allow_talkback,
            voice_folder: None,
            builder_folder: None,
            microphone: plan.microphone,
            recording: !plan.talks,
            loopback: Some(std::net::Ipv4Addr::LOCALHOST.into()),
        };
        let mut rig = Rig {
            clock,
            port_os: ScriptedPortOs::new(),
            model: ScriptedModel::new(),
            live: FakeLive::new(),
            device: ScriptedDevice::new(),
            voice: ToneVoice::new(),
            street: neighbours(),
            stop: Stop::new(),
            env,
            records: Arc::default(),
            folder,
            run: None,
        };
        before(&rig);
        until("the simulated camera", || droid_devices::Camera::latest(rig.device.sim()).is_some());
        let journal = Journal::new(&rig.env.session, rig.env.run_number, time.clone());
        rig.device.log_to(journal.commands());
        let work = tempfile::tempdir().unwrap();
        let log = Log::new(LogFormat::Json, Box::new(std::io::sink()));
        for secret in rig.env.secrets() {
            log.redact(secret);
        }
        let (agent, held) =
            (Folder::new(&rig.env.folder, &rig.env.model_runtime, &rig.env.session, rig.env.run_number), Arc::clone(&rig.records));
        let put = move |what: &str, part: u32, ending: &str, bytes: &[u8]| {
            drop(held.lock().unwrap());
            agent.write_piece(what, part, ending, bytes)
        };
        let records = Records::through(Arc::new(put), &log, rig.env.recording);
        log.say("state", "the test's run is starting");
        rig.port_os.place_calls_with(rig.live.placer());
        let deps = Deps {
            control: Arc::new(rig.port_os.clone()),
            model: plan.voice_model.clone().unwrap_or_else(|| if plan.talks { talking(&rig.port_os) } else { Arc::new(rig.model.clone()) }),
            driver: plan.driver.clone().unwrap_or_else(|| Arc::new(rig.device.clone())),
            home: Arc::clone(&rig.street) as _,
            maker: plan.maker.clone().unwrap_or_else(|| Arc::new(NoBuilder)),
            voice: plan.speaks.then(|| Arc::new(rig.voice.clone()) as Arc<dyn Voice>),
            journal,
            time,
            stop: rig.stop.clone(),
            work: work.path().to_owned(),
            records: records.clone(),
        };
        let env = rig.env.clone();
        let stop = rig.stop.clone();
        let run = move || {
            let _lines = tracing::subscriber::set_default(tracing_subscriber::registry().with(log.layer()));
            let exit = serve(&env, deps);
            log.say("exit", &exit.message);
            let _ = records.finish(&stop);
            drop(work);
            exit
        };
        rig.run = Some(std::thread::Builder::new().name(RUN_THREAD.into()).spawn(run).unwrap());
        rig
    }

    /// Puts a melody on the MIDI tab, before the run: a note on each beat of 0.3 s, and so quiet that nothing is
    /// heard but what is sung to it.
    pub fn keeps_a_melody(&self) {
        self.keeps_keys(&[(1, 60), (5, 64), (9, 67), (13, 64)], 3);
    }

    /// The same with these keys, each a step and a note, for so many steps of 75 ms.
    pub fn keeps_keys(&self, keys: &[(usize, u8)], steps: usize) {
        let hit = |(step, note): &(usize, u8)| serde_json::json!({ "step": step, "note": note, "steps": steps, "strength": 100 });
        let hits: Vec<_> = keys.iter().map(hit).collect();
        let state = serde_json::json!({
            "version": 1, "tempo": 200, "swing": 0, "master": 0, "pads": [], "patterns": [{ "name": "A", "hits": hits }],
        });
        let folder = self.path().join("apps/midi");
        std::fs::create_dir_all(&folder).unwrap();
        std::fs::write(folder.join("state.json"), state.to_string()).unwrap();
        self.device.stream();
    }

    /// The next run of the same agent, after this one has ended.
    pub fn next(self, before: impl FnOnce(&Rig)) -> Rig {
        self.next_with(Plan::default(), before)
    }

    /// The same, which differs in what `plan` says.
    pub fn next_with(self, plan: Plan, before: impl FnOnce(&Rig)) -> Rig {
        assert!(self.run.is_none(), "a run is still going");
        Rig::in_folder(Arc::clone(&self.folder), &Plan { number: self.env.run_number + 1, ..plan }, before)
    }

    /// A run that knows its first task before it can call the model, which then types `line` as the
    /// call opens.
    pub fn at_once(task: &str, line: &str, before: impl FnOnce(&Rig)) -> Rig {
        let rig = Rig::start(&Plan::default(), |rig| {
            rig.device.offline(Some(droid_devices::OpenError::Unavailable("not yet".into())));
            rig.port_os.ask("t1", task);
            rig.model.enter_at_once(place(Tab::Drive, "MOVE"), line);
            before(rig);
        });
        rig.pass_until("the task to be known", || rig.port_os.reported() > 2);
        rig.device.offline(None);
        rig
    }

    /// A run that has its first task and is working on it.
    pub fn working(plan: &Plan) -> Rig {
        let rig = Rig::start(plan, |rig| rig.port_os.ask("t1", "find the ball"));
        rig.ready();
        // The run hears that the call is open a moment before the model reads its first message.
        until("the task", || rig.told("find the ball"));
        rig
    }

    /// Waits until the agent is ready.
    pub fn ready(&self) {
        until("the agent to be ready", || self.port_os.status() == Some(RunStatus::Running));
    }

    pub fn over(&self) -> bool {
        self.run.as_ref().is_none_or(JoinHandle::is_finished)
    }

    /// Moves the clock on by `by` and waits until the run has seen it.
    pub fn step(&self, by: Duration) {
        self.clock.step(by, || self.over());
    }

    /// Moves the clock on by `by` while the run is stuck and cannot see it.
    pub fn skip(&self, by: Duration) {
        self.clock.hands.lock().unwrap().now += by;
    }

    /// Lets `d` pass, a second at a time, or until the run is over.
    pub fn pass(&self, d: Duration) {
        let mut left = d;
        while !left.is_zero() && !self.over() {
            let by = left.min(SECOND);
            self.step(by);
            left -= by;
        }
    }

    /// Lets time pass, slowly, until `f`: at most twenty times as fast as it does, for the camera and
    /// the robot, which are simulated in real time, to keep up.
    pub fn pass_until(&self, what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !f() {
            assert!(Instant::now() < deadline && !self.over(), "timed out waiting for {what}");
            self.step(Duration::from_millis(100));
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    /// Lets time pass until the run is over; its exit.
    pub fn exit(&mut self) -> Exit {
        let deadline = Instant::now() + DEADLINE;
        while !self.over() {
            assert!(Instant::now() < deadline, "the run does not end");
            self.step(Duration::from_millis(100));
        }
        let exit = self.run.take().unwrap().join().unwrap();
        assert_eq!(self.port_os.status(), if self.port_os_answers() { Some(RunStatus::Exited) } else { self.port_os.status() });
        // A camera that stopped is closed on a thread of its own, which may outlast the run.
        until("every camera session to be closed", || {
            let (opened, closed) = self.device.opened();
            opened == closed
        });
        assert!(!self.model.in_call(), "the call is over");
        exit
    }

    /// The run ends with `reason` for something that happens in real time, as what a service on the network does: the
    /// clock goes no faster until then.
    pub fn ends_in_real_time(&mut self, reason: ExitReason) -> Exit {
        let mut last = Instant::now();
        let deadline = last + DEADLINE;
        while !self.over() {
            assert!(last < deadline, "the run does not end");
            std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
            let now = Instant::now();
            self.step(now - last);
            last = now;
        }
        self.ends(reason)
    }

    fn port_os_answers(&self) -> bool {
        self.port_os.exit().is_some()
    }

    /// The run ends with `reason`.
    pub fn ends(&mut self, reason: ExitReason) -> Exit {
        let exit = self.exit();
        assert_eq!(exit.reason, reason, "{exit:?}");
        exit
    }

    /// The model types `line` on the MOVE line.
    pub fn types(&self, line: &str) {
        assert!(self.model.enter(place(Tab::Drive, "MOVE"), line), "no call to type in");
    }

    /// The model clicks `button`.
    pub fn clicks(&self, button: PanelButton) {
        assert!(self.model.click(middle(button)), "no call to click in");
    }

    /// The model clicks the button of that name on the open tab, which is `tab`.
    pub fn clicks_on(&self, tab: Tab, name: &str) {
        assert!(self.model.click(place(tab, name)), "no call to click in");
    }

    /// The model opens `tab`.
    pub fn opens(&self, tab: Tab) {
        let on = |tab: Tab| match &self.env.apps {
            Some(apps) if tab == Tab::Own => apps.iter().any(|app| app == "OWN"),
            Some(apps) => apps.contains(&tab.label().to_uppercase()),
            None => matches!(tab, Tab::Midi | Tab::Notes),
        };
        let bar = tabs(false, on).draw(&mut Canvas::new(&mut [], 0), Panel::new(1024, 576).scale().rect(BAR), Tab::label);
        let ((x, y, ..), _) = *bar.iter().find(|(_, t)| *t == tab).unwrap();
        assert!(self.model.click((x + 5, y + 5)), "no call to click in");
    }

    /// The model fills in a line of the device's tab.
    pub fn types_in(&self, line: &str, text: &str) {
        assert!(self.model.type_in(place(Tab::Drive, line), text), "no call to type in");
    }

    /// The model writes `text` on the picture.
    pub fn writes(&self, text: &str) {
        assert!(self.model.write(text), "no call to write in");
    }

    /// The robot's speaker has played `sentences` and nothing else, in order.
    pub fn said(&self, sentences: &[&str]) -> bool {
        self.device.played() == sentences.iter().map(|s| ToneVoice::tone(s)).collect::<Vec<_>>()
    }

    /// How often the robot was told to move.
    pub fn moves(&self) -> usize {
        self.device.count("move")
    }

    /// The model drives a little, and the robot has started moving.
    pub fn drives(&self) {
        let before = self.moves();
        self.types("F0.6");
        until("the robot to be told to move", || self.moves() > before);
    }

    /// The model drives over a metre and the robot stands there: its way home takes seconds, however
    /// slow the machine that runs the test.
    pub fn drives_far(&self) {
        let before = self.moves();
        self.types("F0.6 F0.6");
        until("the robot to be told to move", || self.moves() > before);
        let mut still = Instant::now();
        let deadline = Instant::now() + DEADLINE;
        while still.elapsed() < Duration::from_millis(500) {
            assert!(Instant::now() < deadline, "the robot does not arrive");
            if self.device.sim().moving() {
                still = Instant::now();
            }
            std::thread::sleep(Duration::from_millis(5)); // a poll interval inside a deadline loop
        }
        assert_eq!(droid_devices::Robot::docked(self.device.sim()), Ok(Some(false)));
    }

    /// The model tries to drive, and the robot is told nothing.
    pub fn cannot_drive(&self) {
        let before = self.moves();
        self.types("F0.3");
        // The line is refused or run on the panel's own threads: give it the time a move takes.
        std::thread::sleep(Duration::from_millis(300));
        assert_eq!(self.moves(), before, "nothing is sent while it is held");
    }

    pub fn told(&self, text: &str) -> bool {
        self.model.told().iter().any(|t| t.contains(text))
    }

    pub fn path(&self) -> &Path {
        self.folder.path()
    }

    /// The newest save, as the next run finds it.
    pub fn saved(&self) -> Option<Save> {
        Folder::new(self.path(), &self.env.model_runtime, "4f0d", u64::MAX).newest(|_| true).save
    }

    /// The events written, in order.
    pub fn events(&self) -> Vec<Event> {
        let run = format!("{:08}-", self.env.run_number);
        let files = std::fs::read_dir(self.path().join("events/4f0d")).into_iter().flatten().map(|f| f.unwrap().path());
        let files: Vec<PathBuf> = files.filter(|f| f.file_name().unwrap().to_string_lossy().starts_with(&run)).collect();
        let mut events: Vec<Event> = files
            .iter()
            .flat_map(|f| std::fs::read_to_string(f).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<_>>())
            .collect();
        events.sort_by_key(|e| e.sequence);
        assert_eq!(events.iter().map(|e| e.sequence).collect::<Vec<_>>(), (1..=events.len() as u64).collect::<Vec<_>>(), "no gap");
        events
    }

    /// The lines of this run's `logs` or `traces`, in order.
    pub fn recorded(&self, what: &str) -> Vec<serde_json::Value> {
        let piece = |n: u32| self.path().join(format!("{what}/4f0d/{:08}-{n:04}.jsonl", self.env.run_number));
        let pieces = (1..).map_while(|n| std::fs::read_to_string(piece(n)).ok());
        // The run may be in the middle of its last line.
        let whole =
            |p: String| p.split_inclusive('\n').filter(|l| l.ends_with('\n')).map(|l| serde_json::from_str(l).unwrap()).collect::<Vec<_>>();
        pieces.flat_map(whole).collect()
    }

    pub fn wrote(&self, kind: EventKind, text: &str) -> bool {
        self.events().iter().any(|e| e.kind == kind && e.summary.contains(text))
    }
}

/// GPT-Live, whose calls `port_os` places. It waits less than for real calls.
fn talking(port_os: &ScriptedPortOs) -> Arc<dyn Model> {
    let timing = Timing { echo: Duration::from_millis(100), quiet: Duration::from_millis(300), ..Timing::default() };
    let path = || Ok(Box::new(UdpPath::bind(std::net::Ipv4Addr::LOCALHOST.into())?) as _);
    Arc::new(GptLiveModel::new(Box::new(path), Arc::new(ThroughPortOs(Arc::new(port_os.clone())))).with_timing(timing))
}

/// The middle of a button on the panel the model sees.
pub fn middle(button: PanelButton) -> (u32, u32) {
    let (x, y, w, h) = Panel::new(1024, 576).button_rect(button);
    (x + w / 2, y + h / 2)
}

/// A home with a lamp in it, and Anna to write to.
pub fn neighbours() -> Arc<Street> {
    let street = Arc::new(Street::default());
    let takes = vec!["power/turn-on".into(), "power/turn-off".into()];
    street.devices(Ok(vec![Device { id: "lamp".into(), name: "Lamp".into(), kind: "LIGHT".into(), takes }]));
    let anna = Person { address: "anna's".into(), account: "whatsapp".into(), name: "Anna".into() };
    street.people(Ok(People { people: vec![anna], missing: None }));
    street
}

/// An app that the droid had made: it counts the clicks on its button and keeps how many.
pub const COUNTER: &str =
    "// Counter\nlet n = host.load() || 0;\napp = { draw(c) { c.button('More', 10, 10, 200, 60) }, press() { host.save(++n) } };";

/// Where the button of that name is on `tab`, as the tab begins; also one that is there once New is clicked, or the
/// first person or device.
pub fn place(tab: Tab, name: &str) -> (u32, u32) {
    let scale = Panel::new(1024, 576).scale();
    let found = match tab {
        Tab::Camera | Tab::Drive => {
            let mut bench = Bench::new(scale, Macros::new(scale, tab == Tab::Camera, Arc::new(Mutex::new(Book::new(Vec::new())))));
            bench.place(name).or_else(|| {
                bench.click("New");
                bench.place(name)
            })
        }
        Tab::Midi => {
            let book = Book::new(builtins(&Limits::from(&Bounds::default()), true));
            let mut bench = Bench::new(scale, Midi::new(scale, Arc::new(Mutex::new(book)), Ok(State::default())).with_voice(true));
            // It looks at the speaker first.
            bench.run_ms(20);
            bench.place(name)
        }
        Tab::Notes => Bench::new(scale, NotesApp::new(scale, (Ok(Notebook::default()), PathBuf::new()))).place(name),
        Tab::Messages => {
            let mut bench = Bench::new(scale, MessagesApp::new(scale, neighbours(), Ok(Marks::default()), None));
            bench.run_ms(20);
            bench.place(name).or_else(|| {
                bench.click("Anna");
                bench.place(name)
            })
        }
        Tab::Devices => {
            let mut bench = Bench::new(scale, DevicesApp::new(scale, neighbours(), Ok(Marks::default())));
            bench.run_ms(20);
            bench.place(name).or_else(|| {
                bench.click("Lamp");
                bench.place(name)
            })
        }
        Tab::Own => {
            let (tell, found) = std::sync::mpsc::channel();
            let version = Version::new("Counter", "count".into(), COUNTER.into(), time::OffsetDateTime::UNIX_EPOCH);
            let app = Kept { folder: "0001-counter".into(), versions: [(1, version)].into(), data: None };
            tell.send(Ok(Shelf { apps: vec![app], ..Shelf::default() })).unwrap();
            let now = Arc::new(|| time::OffsetDateTime::UNIX_EPOCH);
            let given = droid_own::Given { found, maker: Arc::new(NoBuilder), home: None, now };
            let mut bench = Bench::new(scale, MyApps::new(scale, given));
            bench.run_ms(1000);
            if bench.place(name).is_none() {
                bench.click(if name == "Build" { "New app" } else { "Counter" });
            }
            let deadline = Instant::now() + DEADLINE;
            while bench.place(name).is_none() && Instant::now() < deadline {
                bench.run_ms(40);
                std::thread::sleep(Duration::from_millis(1)); // a poll interval inside a deadline loop
            }
            bench.place(name)
        }
        Tab::Me => Bench::new(scale, MeApp::new(Running::default(), Arc::new(Drawer::default()))).place(name),
    };
    spot(found.unwrap_or_else(|| panic!("no {name} on {tab:?}")))
}
