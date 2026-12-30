//! The device as the panel sees it for the whole run, whatever happens to its camera session, and
//! the gate that decides whether it may move.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::{BatchLimits, Bounds, Camera, CameraFrame, Direction, MoveCmd, Moved, OpenDevice, Parts, Robot, RobotError, Speaker};
use droid_sound::mixer::Begun;
use droid_sound::{Delivery, Desk, Voices};

/// How long going home waits for a start of remote control to be answered: it may take 45 s.
const SETTLE: Duration = Duration::from_secs(45);
/// How long after it was sent home a device is taken to be there: not every one says so.
const HOME_WITHIN: Duration = Duration::from_mins(10);

/// Why the device may not move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hold {
    /// Port OS cannot be reached.
    Offline,
    /// The camera shows nothing new.
    Blind,
    /// The camera was given up, or has shown nothing yet: nobody knows that its speaker is reached.
    Lost,
    /// The model is not connected.
    NoModel,
    /// A person has taken over.
    TakenOver,
    /// The run is ending.
    Ending,
}

impl Hold {
    /// What the model is told when it tries to move anyway.
    #[must_use]
    pub fn why(self) -> &'static str {
        match self {
            Hold::Offline => "the connection to Port OS is down: moving is off until it is back",
            Hold::Blind => "the camera has stopped: moving is off until it shows a new picture",
            Hold::Lost => "the camera has stopped: moving and sound are off until it shows a new picture",
            Hold::NoModel => "the agent is reconnecting: moving is off",
            Hold::TakenOver => "a person has taken over: moving is off until they hand back",
            Hold::Ending => "the run is ending: moving is off",
        }
    }

    /// Whether the device makes no sound either. While the picture is frozen it must not move, but nothing speaks
    /// against music: that of a vacuum freezes for some seconds now and then, while its connection stands.
    #[must_use]
    pub fn silences(self) -> bool {
        self != Hold::Blind
    }
}

/// Where remote control of the open device stands.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Driving {
    Off,
    /// Entering it is being tried now.
    Entering,
    On,
}

/// An open device. Its speaker is the desk's alone.
struct Open {
    robot: Arc<dyn Robot>,
    camera: Arc<dyn Camera>,
    desk: Arc<Desk>,
}

impl Open {
    fn new(device: &dyn OpenDevice) -> Open {
        let Parts { robot, camera, speaker } = device.parts();
        Open { robot, camera, desk: Arc::new(Desk::new(speaker)) }
    }
}

#[allow(clippy::struct_excessive_bools, reason = "independent facts about one device, not one state")]
struct State {
    open: Option<Open>,
    /// How the sound went out on the desks of devices that are no longer open.
    delivered: Delivery,
    /// How loud its desk is, and the next one's, in percent.
    volume: u32,
    /// The robot last in the slot: it can be sent home when its camera is gone.
    last_robot: Arc<dyn Robot>,
    holds: Vec<Hold>,
    driving: Driving,
    /// Stops asked for so far.
    stops: u64,
    /// Entering remote control may or may not have worked: a stop must get through before it is
    /// tried again.
    unsure: bool,
    /// The device was driven and not sent home since.
    away: bool,
    /// Something was sent that may still be moving the device, and no stop got through since.
    may_move: bool,
    /// How often something was sent, or answered, that moves it: a stop covers only what came before.
    motions: u64,
    /// It was sent home then, and has not said that it is there.
    homeward: Option<Instant>,
    /// Going home has been asked for and not been answered: that takes several messages.
    homing: bool,
    /// It was sent home for good: a stop now would leave it standing on the way.
    leaving: bool,
}

impl State {
    fn moving(&mut self) {
        self.may_move = true;
        self.motions += 1;
    }

    fn free_desk(&self) -> Result<&Arc<Desk>, RobotError> {
        match self.holds.iter().filter(|hold| hold.silences()).max() {
            Some(hold) => Err(refused(*hold)),
            None => self.open.as_ref().map(|open| &open.desk).ok_or_else(|| refused(Hold::Blind)),
        }
    }
}

/// The device behind the panel: a robot, a camera and a speaker that stay the same for the panel
/// while the open device behind them is replaced. While a [`Hold`] is on, moves are refused here, and
/// sounds unless it [lets the device sound](Hold::silences), and nothing is sent; a stop always goes through.
///
/// Remote control is entered with the first move and not before: entering it takes a vacuum off
/// its dock.
pub struct DeviceSlot {
    state: Mutex<State>,
    bounds: Bounds,
    step_bounds: Bounds,
    batch: Option<BatchLimits>,
    keep_alive: Option<Duration>,
    stationary: bool,
    pan_tilts: bool,
    turns_on: [bool; 4],
    first_note: Option<&'static str>,
}

impl DeviceSlot {
    /// A slot holding `device`, with `away` as the last run left it.
    #[must_use]
    pub fn new(device: &dyn OpenDevice, away: bool) -> Arc<DeviceSlot> {
        let open = Open::new(device);
        let robot = Arc::clone(&open.robot);
        Arc::new(DeviceSlot {
            bounds: robot.bounds(),
            step_bounds: robot.step_bounds(),
            batch: robot.batch_limits(),
            keep_alive: robot.keep_alive(),
            stationary: robot.stationary(),
            pan_tilts: robot.pan_tilts(),
            turns_on: Direction::ALL.map(|way| robot.turns_on(way)),
            first_note: robot.first_note(),
            state: Mutex::new(State {
                open: Some(open),
                delivered: Delivery::default(),
                volume: 100,
                last_robot: Arc::clone(&robot),
                holds: Vec::new(),
                driving: Driving::Off,
                stops: 0,
                unsure: false,
                away: away && !stays(robot.as_ref()),
                may_move: false,
                motions: 0,
                homeward: None,
                homing: false,
                leaving: false,
            }),
        })
    }

    /// Whether the device may still be moving because of something this run sent.
    #[must_use]
    pub fn may_move(&self) -> bool {
        self.state().may_move
    }

    /// Whether the device has been sent home and has not answered yet.
    #[must_use]
    pub fn homing(&self) -> bool {
        self.state().homing
    }

    /// Whether the device may be moving other than on its way home, where a stop would leave it
    /// standing.
    #[must_use]
    pub fn needs_stop(&self) -> bool {
        let state = self.state();
        state.may_move && state.homeward.is_none()
    }

    /// The device as the panel's parts.
    #[must_use]
    pub fn parts(self: &Arc<Self>) -> Parts {
        Parts {
            robot: Arc::clone(self) as Arc<dyn Robot>,
            camera: Arc::clone(self) as Arc<dyn Camera>,
            speaker: Arc::clone(self) as Arc<dyn Speaker>,
        }
    }

    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Puts another open device in the slot, or none while it is being opened again.
    pub fn replace(&self, device: Option<&dyn OpenDevice>) {
        let open = device.map(Open::new);
        let mut state = self.state();
        if let Some(open) = &open {
            state.last_robot = Arc::clone(&open.robot);
            open.desk.set_volume(state.volume);
        }
        let before = std::mem::replace(&mut state.open, open);
        if let Some(before) = &before {
            state.delivered = state.delivered + before.desk.delivery();
        }
        state.driving = Driving::Off;
        state.unsure = false;
        drop(state);
        // Its desk waits for its thread.
        drop(before);
    }

    /// Goes on with speech that is made while it plays ([`Desk::talk`]), and says how long all of it still plays.
    ///
    /// # Errors
    /// Something silences the device, or its speaker does not take sound as it is made.
    pub fn talk(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        self.free_desk()?.talk(pcm)
    }

    /// How the sound went out so far, on a speaker that takes it frame by frame.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        let state = self.state();
        state.open.as_ref().map_or(state.delivered, |open| state.delivered + open.desk.delivery())
    }

    /// Turns a hold on or off; whether that changed anything. One that comes on ends all music;
    /// a sentence or a sound that has started plays to its end.
    pub fn hold(&self, hold: Hold, on: bool) -> bool {
        let mut state = self.state();
        let was = state.holds.contains(&hold);
        if on && !was {
            state.holds.push(hold);
            // With the state locked: no key can start in between.
            if hold.silences()
                && let Some(open) = &state.open
            {
                open.desk.hush();
            }
        } else if !on {
            state.holds.retain(|h| *h != hold);
        }
        was != on
    }

    /// The hold that matters most, if any is on.
    #[must_use]
    pub fn held(&self) -> Option<Hold> {
        self.state().holds.iter().max().copied()
    }

    /// Whether one of them [silences](Hold::silences) it too.
    #[must_use]
    pub fn silenced(&self) -> bool {
        self.state().holds.iter().any(|hold| hold.silences())
    }

    /// Whether the device was driven, in this run or an earlier one, and not sent home since.
    #[must_use]
    pub fn away(&self) -> bool {
        self.state().away
    }

    /// Whether the device can be anywhere but where it stands: one that cannot has no dock to be sent to.
    fn can_leave(&self) -> bool {
        !stays(self)
    }

    /// A person drove the device: where it is now is unknown.
    pub fn moved_by_someone(&self) {
        if self.can_leave() {
            self.state().away = true;
        }
    }

    /// Leaves remote control, if it was entered: somebody else has had it since.
    pub fn leave(&self) {
        if let Err(e) = self.end_session() {
            tracing::warn!(error = %e, "remote control did not end cleanly");
        }
    }

    /// Sends the device to its dock at the end of a run, past every hold. Waits first for a start
    /// of remote control that is still on its way, which would take the device off its dock again, and
    /// for the answer when it was sent home already.
    ///
    /// # Errors
    /// As [`Robot::go_home`].
    pub fn dock(&self) -> Result<(), RobotError> {
        let deadline = Instant::now() + SETTLE;
        while {
            let state = self.state();
            (state.driving == Driving::Entering || state.homing) && Instant::now() < deadline
        } {
            std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
        }
        let robot = {
            let mut state = self.state();
            // The panel's controls stop a device again when a move from before is answered late.
            state.leaving = true;
            if !state.away {
                return Ok(());
            }
            Arc::clone(&state.last_robot)
        };
        self.send_home(&robot).inspect_err(|_| self.state().leaving = false)
    }

    /// Forgets remote control without ending it: a person has it now.
    pub fn disown(&self) {
        self.state().driving = Driving::Off;
    }

    fn send_home(&self, robot: &Arc<dyn Robot>) -> Result<(), RobotError> {
        {
            let mut state = self.state();
            state.moving();
            // From now on, not from the answer: a stop in between would strand it.
            state.homing = true;
            state.homeward = Some(Instant::now());
        }
        let sent = robot.go_home();
        let mut state = self.state();
        state.moving();
        state.homing = false;
        if sent.is_err() {
            state.homeward = None;
        }
        sent?;
        state.driving = Driving::Off;
        // Unless it was stopped in the meantime.
        if state.homeward.is_some() {
            state.away = false;
        }
        Ok(())
    }

    /// Halts the robot with `halt`, whatever is held, also while the camera is being opened again and
    /// when it is on its way home. One that nothing of ours can be moving gets none (`None`): a docked
    /// vacuum is left alone, and so is a person who drives.
    fn halting<T>(&self, halt: impl FnOnce(&dyn Robot) -> Result<T, RobotError>) -> Result<Option<T>, RobotError> {
        let (robot, motions) = {
            let mut state = self.state();
            state.stops += 1;
            if state.homeward.is_some_and(|since| since.elapsed() >= HOME_WITHIN) {
                state.homeward = None;
                state.may_move = false;
            }
            // The end of a run leaves a device alone that is on its way home, unless a person has it.
            let goes_home = state.homeward.is_some() && state.holds.contains(&Hold::Ending) && !state.holds.contains(&Hold::TakenOver);
            if !state.may_move || state.leaving || goes_home {
                return Ok(None);
            }
            if state.homeward.take().is_some() {
                // It stands somewhere on the way.
                state.away |= self.can_leave();
            }
            (Arc::clone(&state.last_robot), state.motions)
        };
        let halted = halt(robot.as_ref())?;
        let mut state = self.state();
        if state.motions == motions {
            state.may_move = false;
        }
        Ok(Some(halted))
    }

    /// Sends something that moves the device.
    fn sending<T>(&self, send: impl FnOnce() -> Result<T, RobotError>) -> Result<T, RobotError> {
        self.state().moving();
        let sent = send();
        let mut state = self.state();
        // Its reply may come after a stop that it overtook on the way.
        state.moving();
        if matches!(sent, Err(RobotError::NotActive)) {
            state.driving = Driving::Off;
        }
        sent
    }

    fn robot(&self) -> Result<Arc<dyn Robot>, RobotError> {
        self.state().open.as_ref().map(|open| Arc::clone(&open.robot)).ok_or_else(|| refused(Hold::Blind))
    }

    fn desk(&self) -> Option<Arc<Desk>> {
        self.state().open.as_ref().map(|open| Arc::clone(&open.desk))
    }

    /// The desk, when nothing silences the device.
    fn free_desk(&self) -> Result<Arc<Desk>, RobotError> {
        self.state().free_desk().cloned()
    }

    /// Plays music on the desk when nothing silences the device. Locked to the end: a hold that comes on after this look
    /// finds the sound, and ends it.
    fn on_free_desk(&self, play: impl FnOnce(&Desk) -> Result<Begun, RobotError>) -> Result<Begun, RobotError> {
        let state = self.state();
        play(state.free_desk()?)
    }

    /// The robot, when nothing holds it.
    fn free(&self) -> Result<Arc<dyn Robot>, RobotError> {
        match self.held() {
            Some(hold) => Err(refused(hold)),
            None => self.robot(),
        }
    }

    /// The robot in remote control, ready for a move.
    fn driving(&self) -> Result<Arc<dyn Robot>, RobotError> {
        let robot = self.free()?;
        let (entered, unsure, stops) = {
            let mut state = self.state();
            let entered = state.driving == Driving::On;
            if !entered {
                state.driving = Driving::Entering;
            }
            (entered, state.unsure, state.stops)
        };
        if !entered {
            let mut before = None;
            let stopped = match if unsure { robot.stop() } else { Ok(()) } {
                // It is not in remote control: that is as good.
                Err(RobotError::NotActive) => Ok(()),
                other => other,
            };
            let started = stopped.and_then(|()| {
                let mut state = self.state();
                state.unsure = false;
                before = Some((state.away, state.may_move, state.homeward.take()));
                // It leaves its dock before the answer comes.
                state.away |= self.can_leave();
                state.moving();
                drop(state);
                robot.start_session()
            });
            let mut state = self.state();
            state.driving = if started.is_ok() { Driving::On } else { Driving::Off };
            match &started {
                Ok(()) => state.moving(),
                // Nothing was sent: the device is where it was, unless a person has moved it since.
                Err(RobotError::NotSignedIn(_) | RobotError::LinkRevoked(_) | RobotError::OutOfTime(_) | RobotError::Stationary) => {
                    if let Some((away, may_move, homeward)) = before {
                        state.away = away || (self.can_leave() && state.holds.contains(&Hold::TakenOver));
                        state.may_move = may_move;
                        state.homeward = homeward;
                    }
                }
                // Any other answer can come after it has left its dock.
                Err(_) => {
                    state.moving();
                    state.unsure = true;
                }
            }
            started?;
            if state.stops != stops {
                return Err(RobotError::NotCarriedOut("stopped before it began".into()));
            }
        }
        // Entering takes a vacuum up to 20 s, and much can happen in that time.
        self.free()
    }
}

fn stays(robot: &dyn Robot) -> bool {
    robot.stationary() || robot.pan_tilts()
}

fn refused(hold: Hold) -> RobotError {
    RobotError::Unavailable(hold.why().into())
}

impl Robot for DeviceSlot {
    fn bounds(&self) -> Bounds {
        self.bounds
    }
    fn step_bounds(&self) -> Bounds {
        self.step_bounds
    }
    fn batch_limits(&self) -> Option<BatchLimits> {
        self.batch
    }
    fn keep_alive(&self) -> Option<Duration> {
        self.keep_alive
    }
    fn stationary(&self) -> bool {
        self.stationary
    }
    fn pan_tilts(&self) -> bool {
        self.pan_tilts
    }
    fn first_note(&self) -> Option<&'static str> {
        self.first_note
    }
    fn start_note(&self) -> &'static str {
        "remote control starts with the first move"
    }

    /// Nothing yet: the first move enters remote control.
    fn start_session(&self) -> Result<(), RobotError> {
        Ok(())
    }

    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        let robot = self.driving()?;
        self.sending(|| robot.move_and_wait(seq, m))
    }

    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        // A keep-alive keeps remote control; it must never be what enters it.
        let keep_alive = m.velocity.abs() < f64::EPSILON && m.omega.abs() < f64::EPSILON;
        if keep_alive && (self.state().driving != Driving::On || self.held().is_some()) {
            return Ok(());
        }
        let robot = self.driving()?;
        if keep_alive {
            return robot.send_move(seq, m);
        }
        self.sending(|| robot.send_move(seq, m))
    }

    fn send_batch(&self, seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
        let robot = self.driving()?;
        self.sending(|| robot.send_batch(seq, moves))
    }

    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        let robot = self.driving()?;
        self.sending(|| robot.tilt(seq, degrees))
    }

    fn turns_on(&self, way: Direction) -> bool {
        Direction::ALL.iter().zip(self.turns_on).any(|(d, on)| on && *d == way)
    }

    fn start_turn(&self, seq: u64, way: Direction) -> Result<(), RobotError> {
        let robot = self.driving()?;
        self.sending(|| robot.start_turn(seq, way))
    }

    fn stop_turn(&self, seq: u64, way: Direction) -> Result<Moved, RobotError> {
        let still = Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: 0.0, pose: None };
        Ok(self.halting(|robot| robot.stop_turn(seq, way))?.unwrap_or(still))
    }

    /// See [`DeviceSlot::halting`].
    fn stop(&self) -> Result<(), RobotError> {
        self.halting(|robot| robot.stop()).map(|_| ())
    }

    fn go_home(&self) -> Result<(), RobotError> {
        let robot = self.free()?;
        self.send_home(&robot)
    }

    fn docked(&self) -> Result<Option<bool>, RobotError> {
        let docked = self.robot()?.docked()?;
        let mut state = self.state();
        if docked == Some(true) && state.homeward.is_some() {
            state.homeward = None;
            state.may_move = false;
        }
        Ok(docked)
    }

    fn end_session(&self) -> Result<(), RobotError> {
        let was = std::mem::replace(&mut self.state().driving, Driving::Off);
        if was == Driving::On { self.robot()?.end_session() } else { Ok(()) }
    }
}

impl Camera for DeviceSlot {
    fn latest(&self) -> Option<CameraFrame> {
        let camera = self.state().open.as_ref().map(|open| Arc::clone(&open.camera))?;
        camera.latest()
    }
}

impl Speaker for DeviceSlot {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        self.free_desk()?.play(pcm)
    }
}

/// The desk of the device in the slot, shut while a hold [silences](Hold::silences) the device.
impl Voices for DeviceSlot {
    fn mixes(&self) -> bool {
        self.desk().is_some_and(|desk| desk.mixes())
    }

    fn connected(&self) -> bool {
        self.desk().is_some_and(|desk| desk.connected())
    }

    fn say(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        self.free_desk()?.say(pcm)
    }

    fn press(&self, sound: Vec<i16>, key: Option<usize>, at: Instant) -> Result<Begun, RobotError> {
        self.on_free_desk(|desk| desk.press(sound, key, at))
    }

    fn sing(&self, word: Vec<i16>, key: usize, at: Instant) -> Result<Begun, RobotError> {
        self.on_free_desk(|desk| desk.sing(word, key, at))
    }

    fn release(&self, key: usize) {
        if let Some(desk) = self.desk() {
            desk.release(key);
        }
    }

    fn hush(&self) {
        if let Some(desk) = self.desk() {
            desk.hush();
        }
    }

    /// Also while the device is held or away: it is a setting, and sounds nothing.
    fn set_volume(&self, percent: u32) {
        let mut state = self.state();
        state.volume = percent;
        if let Some(open) = &state.open {
            open.desk.set_volume(percent);
        }
    }

    fn broke_off(&self) -> bool {
        self.desk().is_some_and(|desk| desk.broke_off())
    }
}
