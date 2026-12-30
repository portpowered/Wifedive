//! A simulated robot vacuum that fails on cue.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_devices::{
    Bounds, Camera, CameraFrame, CommandLog, CommandOutcome, DeviceDriver, Direction, Line, LocalSim, MicGate, MicPump, MicSink, MoveCmd,
    Moved, OpenDevice, OpenError, Parts, Robot, RobotError, SOUND_FRAME, Speaker, World,
};

use skydive_rtc::AudioChunk;

use super::lock;

/// What goes wrong with the robot's controls until it is taken back.
#[derive(Debug, Clone, PartialEq)]
pub enum Fault {
    /// Every command fails with this, and nothing is carried out.
    Refuse(RobotError),
    /// Moves are carried out, and their replies are lost.
    LoseReplies,
    /// Starting remote control moves the robot off its dock and then says it failed.
    StartFailsLate,
    /// A stop is refused: the robot says it is not in remote control.
    StopNotActive,
    /// The robot goes home, and says so this much later.
    SlowHome(Duration),
    /// The robot does not go home, and says so this much later.
    HomeFailsLate(Duration),
    /// Moves are answered this much later than they end.
    SlowMoves(Duration),
    /// Every command takes this much longer.
    Delay(Duration),
}

#[derive(Default)]
struct Script {
    /// Answers to the next times the device is opened.
    open_errors: VecDeque<OpenError>,
    /// The answer to every time after those, while there is one.
    offline: Option<OpenError>,
    fault: Option<Fault>,
    opened: usize,
    closed: usize,
    sent: Vec<&'static str>,
    played: Vec<Vec<i16>>,
    no_speaker: Option<RobotError>,
    /// What the speaker took frame by frame, on a device that streams.
    streamed: Option<Vec<i16>>,
    refused_sounds: usize,
    /// How long the speaker takes to answer.
    slow_speaker: Duration,
    stays: bool,
    turns_on: bool,
    /// It does not say whether it is docked, as a real vacuum does not.
    silent_dock: bool,
    /// The microphone of the device as it was last opened, once somebody listens.
    microphone: Option<Sender<AudioChunk>>,
    log: Option<CommandLog>,
}

struct Shared {
    sim: Arc<LocalSim>,
    script: Mutex<Script>,
    frozen: AtomicBool,
    over: AtomicBool,
    /// It is frozen when it is opened.
    dark: AtomicBool,
}

/// A robot in a simulated room, opened as a runner opens a device. Clones share it.
#[derive(Clone)]
pub struct ScriptedDevice(Arc<Shared>);

impl Default for ScriptedDevice {
    fn default() -> ScriptedDevice {
        ScriptedDevice::new()
    }
}

impl ScriptedDevice {
    #[must_use]
    pub fn new() -> ScriptedDevice {
        let sim = LocalSim::start(World::demo(), Bounds::default());
        ScriptedDevice(Arc::new(Shared {
            sim,
            script: Mutex::default(),
            frozen: AtomicBool::new(false),
            over: AtomicBool::new(false),
            dark: AtomicBool::new(false),
        }))
    }

    /// The simulated robot itself, for where it is.
    #[must_use]
    pub fn sim(&self) -> &LocalSim {
        &self.0.sim
    }

    /// Tells `log` of every command, as a Port OS device does.
    pub fn log_to(&self, log: CommandLog) {
        lock(&self.0.script).log = Some(log);
    }

    /// The next time it is opened fails with `e`. Several queue up.
    pub fn fail_open(&self, e: OpenError) {
        lock(&self.0.script).open_errors.push_back(e);
    }

    /// Every time it is opened fails with this, until `None`.
    pub fn offline(&self, e: Option<OpenError>) {
        lock(&self.0.script).offline = e;
    }

    /// The camera shows nothing new until it [thaws](ScriptedDevice::thaw) or is opened again.
    pub fn freeze(&self) {
        self.0.frozen.store(true, Ordering::Release);
    }

    /// Pictures come again by themselves.
    pub fn thaw(&self) {
        self.0.frozen.store(false, Ordering::Release);
    }

    /// It opens from now on without showing a picture, until [`ScriptedDevice::thaw`].
    pub fn open_dark(&self) {
        self.0.dark.store(true, Ordering::Release);
    }

    /// The camera session ends: it shows nothing new until it is opened again, and says so.
    pub fn end_camera(&self) {
        self.freeze();
        self.0.over.store(true, Ordering::Release);
    }

    /// From now on it does not say whether it is docked, as a real vacuum does not.
    pub fn hides_its_dock(&self) {
        lock(&self.0.script).silent_dock = true;
    }

    pub fn fault(&self, fault: Option<Fault>) {
        lock(&self.0.script).fault = fault;
    }

    /// The commands sent to the robot, in order: `start`, `move`, `tilt`, `turn`, `stop`, `home`, `end`; and `close`, which stops the
    /// robot and ends remote control.
    #[must_use]
    pub fn sent(&self) -> Vec<&'static str> {
        lock(&self.0.script).sent.clone()
    }

    #[must_use]
    pub fn count(&self, command: &str) -> usize {
        lock(&self.0.script).sent.iter().filter(|c| **c == command).count()
    }

    /// The sounds that started playing, in order.
    #[must_use]
    pub fn played(&self) -> Vec<Vec<i16>> {
        lock(&self.0.script).played.clone()
    }

    /// The speaker answers this much later than it is given a sound.
    pub fn slow_speaker(&self, by: Duration) {
        lock(&self.0.script).slow_speaker = by;
    }

    /// The speaker takes sound frame by frame too, as a camera's does.
    pub fn stream(&self) {
        lock(&self.0.script).streamed = Some(Vec::new());
    }

    /// What the speaker took frame by frame.
    #[must_use]
    pub fn streamed(&self) -> Vec<i16> {
        lock(&self.0.script).streamed.clone().unwrap_or_default()
    }

    /// Every sound fails with this, until `None`.
    pub fn no_speaker(&self, e: Option<RobotError>) {
        lock(&self.0.script).no_speaker = e;
    }

    /// How many sounds failed because of [`ScriptedDevice::no_speaker`].
    #[must_use]
    pub fn refused_sounds(&self) -> usize {
        lock(&self.0.script).refused_sounds
    }

    /// Whether it is a device that drives (as it is at first), or a pan-tilt camera.
    pub fn drives(&self, on: bool) {
        lock(&self.0.script).stays = !on;
    }

    /// A pan-tilt camera that turns until it is stopped, not only in steps.
    pub fn turns_on(&self) {
        let mut script = lock(&self.0.script);
        (script.stays, script.turns_on) = (true, true);
    }

    /// The open device's microphone hears `pcm`; whether anybody listens to it.
    #[must_use]
    pub fn hear(&self, pcm: &[i16]) -> bool {
        let chunk = AudioChunk { pcm: pcm.to_vec(), received: Instant::now() };
        lock(&self.0.script).microphone.as_ref().is_some_and(|m| m.send(chunk).is_ok())
    }

    /// How often it was opened, and closed.
    #[must_use]
    pub fn opened(&self) -> (usize, usize) {
        let script = lock(&self.0.script);
        (script.opened, script.closed)
    }
}

impl DeviceDriver for ScriptedDevice {
    fn open(&self) -> Result<Box<dyn OpenDevice>, OpenError> {
        let mut script = lock(&self.0.script);
        if let Some(e) = script.open_errors.pop_front().or_else(|| script.offline.clone()) {
            return Err(e);
        }
        script.opened += 1;
        self.0.frozen.store(self.0.dark.load(Ordering::Acquire), Ordering::Release);
        self.0.over.store(false, Ordering::Release);
        Ok(Box::new(Session { shared: Arc::clone(&self.0), pictures: AtomicU64::new(0), closed: AtomicBool::new(false) }))
    }
}

/// The device while it is open.
struct Session {
    shared: Arc<Shared>,
    pictures: AtomicU64,
    closed: AtomicBool,
}

impl OpenDevice for Session {
    fn parts(&self) -> Parts {
        let parts = Arc::new(Controls(Arc::clone(&self.shared)));
        Parts { robot: Arc::clone(&parts) as Arc<dyn Robot>, camera: Arc::clone(&parts) as Arc<dyn Camera>, speaker: parts }
    }

    /// One more each time it is asked, unless the camera is frozen: that makes it work with any clock.
    fn pictures(&self) -> u64 {
        if self.shared.frozen.load(Ordering::Acquire) || self.shared.sim.latest().is_none() {
            return self.pictures.load(Ordering::Acquire);
        }
        self.pictures.fetch_add(1, Ordering::AcqRel) + 1
    }

    fn over(&self) -> bool {
        self.shared.over.load(Ordering::Acquire)
    }

    fn hear(&self, sink: MicSink) -> Option<MicPump> {
        let (microphone, heard) = channel();
        lock(&self.shared.script).microphone = Some(microphone);
        MicPump::start(heard, Arc::new(MicGate::open()), sink).ok()
    }

    fn close(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            let mut script = lock(&self.shared.script);
            script.closed += 1;
            // As a Port OS device does.
            script.sent.push("close");
        }
    }

    fn let_go(&self) {
        if !self.closed.swap(true, Ordering::AcqRel) {
            lock(&self.shared.script).closed += 1;
        }
    }
}

struct Controls(Arc<Shared>);

/// Does `run`, and answers `by` later.
fn slowly<T>(by: Duration, run: impl FnOnce() -> T) -> T {
    let result = run();
    std::thread::sleep(by); // what is being simulated, not a wait for state
    result
}

impl Controls {
    fn send<T>(&self, name: &'static str, run: impl FnOnce(&LocalSim) -> Result<T, RobotError>) -> Result<T, RobotError> {
        let (fault, log) = {
            let mut script = lock(&self.0.script);
            script.sent.push(name);
            (script.fault.clone(), script.log.clone())
        };
        let result = match fault {
            Some(Fault::Refuse(e)) => Err(e),
            Some(Fault::LoseReplies) if name == "move" || name == "start" => {
                run(&self.0.sim).and_then(|_| Err(RobotError::OutcomeUnknown("the reply was lost".into())))
            }
            Some(Fault::StartFailsLate) if name == "start" => run(&self.0.sim).and_then(|_| Err(RobotError::NotActive)),
            Some(Fault::StopNotActive) if name == "stop" => Err(RobotError::NotActive),
            Some(Fault::HomeFailsLate(by)) if name == "home" => {
                std::thread::sleep(by); // what is being simulated, not a wait for state
                Err(RobotError::Unavailable("scripted".into()))
            }
            Some(Fault::SlowMoves(by)) if name == "move" => slowly(by, || run(&self.0.sim)),
            Some(Fault::SlowHome(by)) if name == "home" => slowly(by, || run(&self.0.sim)),
            Some(Fault::Delay(by)) => {
                std::thread::sleep(by); // what is being simulated, not a wait for state
                run(&self.0.sim)
            }
            _ => run(&self.0.sim),
        };
        if let Some(log) = log {
            let outcome = match &result {
                Ok(_) => CommandOutcome::Succeeded,
                Err(RobotError::OutcomeUnknown(_)) => CommandOutcome::Unknown,
                Err(_) => CommandOutcome::Refused("SCRIPTED".into()),
            };
            // A camera has no remote control: Port OS turns it in steps.
            let step = name == "tilt" || name == "move" && self.pan_tilts();
            let (interface, message) = if step { ("camera", "step-ptz") } else { ("remote-control", name) };
            log(interface, message, outcome);
        }
        result
    }
}

impl Robot for Controls {
    fn bounds(&self) -> Bounds {
        self.0.sim.bounds()
    }
    fn start_session(&self) -> Result<(), RobotError> {
        self.send("start", Robot::start_session)
    }
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        if self.pan_tilts() {
            let turned_deg = (m.omega * f64::from(m.duration_ms) / 1000.0).to_degrees();
            return self.send("move", |_| Ok(Moved { seq, distance_m: 0.0, turned_deg, tilted_deg: 0.0, pose: None }));
        }
        self.send("move", |sim| sim.move_and_wait(seq, m))
    }
    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        self.send("move", |sim| sim.send_move(seq, m))
    }
    fn stop(&self) -> Result<(), RobotError> {
        self.send("stop", Robot::stop)
    }
    fn go_home(&self) -> Result<(), RobotError> {
        if self.pan_tilts() {
            return self.send("home", |_| Err(RobotError::OutOfRange("it has no dock".into())));
        }
        self.send("home", Robot::go_home)
    }
    fn pan_tilts(&self) -> bool {
        lock(&self.0.script).stays
    }
    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        if !self.pan_tilts() {
            return self.0.sim.tilt(seq, degrees);
        }
        self.send("tilt", |_| Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: degrees, pose: None }))
    }
    fn turns_on(&self, _way: Direction) -> bool {
        lock(&self.0.script).turns_on
    }
    fn start_turn(&self, _seq: u64, _way: Direction) -> Result<(), RobotError> {
        self.send("turn", |_| Ok(()))
    }
    fn docked(&self) -> Result<Option<bool>, RobotError> {
        if lock(&self.0.script).silent_dock {
            return Ok(None);
        }
        self.0.sim.docked()
    }
    fn end_session(&self) -> Result<(), RobotError> {
        self.send("end", Robot::end_session)
    }
}

impl Camera for Controls {
    fn latest(&self) -> Option<CameraFrame> {
        self.0.sim.latest()
    }
}

impl Line for Controls {
    fn connected(&self) -> bool {
        lock(&self.0.script).no_speaker.is_none()
    }
    fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool {
        lock(&self.0.script).streamed.as_mut().map(|s| s.extend(frame)).is_some()
    }
    fn sent(&self) -> u64 {
        lock(&self.0.script).streamed.as_ref().map_or(0, |s| (s.len() / SOUND_FRAME) as u64)
    }
}

impl Speaker for Controls {
    fn line(&self) -> Option<&dyn Line> {
        lock(&self.0.script).streamed.is_some().then_some(self)
    }

    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        {
            let mut script = lock(&self.0.script);
            if let Some(e) = script.no_speaker.clone() {
                script.refused_sounds += 1;
                return Err(e);
            }
        }
        let answers_after = lock(&self.0.script).slow_speaker;
        std::thread::sleep(answers_after);
        self.0.sim.play(pcm)?;
        lock(&self.0.script).played.push(pcm.to_vec());
        Ok(())
    }
}
