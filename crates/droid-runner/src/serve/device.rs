//! The device as the panel sees it for the whole run, whatever happens to its camera session, and
//! the gate that decides whether it may move.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::Duration;

use droid_devices::{BatchLimits, Bounds, Camera, CameraFrame, MoveCmd, Moved, OpenDevice, Parts, Robot, RobotError, Speaker};

/// Why the device may not move.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum Hold {
    /// Nobody has asked for anything yet.
    NoTask,
    /// Port OS cannot be reached.
    Offline,
    /// The camera shows nothing new.
    Blind,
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
            Hold::NoTask => "nothing to do yet: wait for a task before moving",
            Hold::Offline => "the connection to Port OS is down: moving is off until it is back",
            Hold::Blind => "the camera has stopped: moving is off until it shows a new picture",
            Hold::NoModel => "the agent is reconnecting: moving is off",
            Hold::TakenOver => "a person has taken over: moving is off until they hand back",
            Hold::Ending => "the run is ending: moving is off",
        }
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

struct State {
    parts: Option<Parts>,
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
}

/// The device behind the panel: a robot, a camera and a speaker that stay the same for the panel
/// while the open device behind them is replaced. While a [`Hold`] is on, moves and sounds are
/// refused here and nothing is sent; a stop always goes through.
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
    first_note: Option<&'static str>,
}

impl DeviceSlot {
    /// A slot holding `device`, with `away` as the last run left it.
    #[must_use]
    pub fn new(device: &dyn OpenDevice, away: bool) -> Arc<DeviceSlot> {
        let parts = device.parts();
        let robot = Arc::clone(&parts.robot);
        Arc::new(DeviceSlot {
            bounds: robot.bounds(),
            step_bounds: robot.step_bounds(),
            batch: robot.batch_limits(),
            keep_alive: robot.keep_alive(),
            stationary: robot.stationary(),
            first_note: robot.first_note(),
            state: Mutex::new(State {
                parts: Some(parts),
                last_robot: robot,
                holds: Vec::new(),
                driving: Driving::Off,
                stops: 0,
                unsure: false,
                away,
            }),
        })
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
        let parts = device.map(OpenDevice::parts);
        let mut state = self.state();
        if let Some(parts) = &parts {
            state.last_robot = Arc::clone(&parts.robot);
        }
        state.parts = parts;
        state.driving = Driving::Off;
        state.unsure = false;
    }

    /// Turns a hold on or off; whether that changed anything.
    pub fn hold(&self, hold: Hold, on: bool) -> bool {
        let mut state = self.state();
        let was = state.holds.contains(&hold);
        if on && !was {
            state.holds.push(hold);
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

    /// Whether the device was driven, in this run or an earlier one, and not sent home since.
    #[must_use]
    pub fn away(&self) -> bool {
        self.state().away
    }

    /// A person drove the device: where it is now is unknown.
    pub fn moved_by_someone(&self) {
        if !self.stationary {
            self.state().away = true;
        }
    }

    /// Leaves remote control, if it was entered: somebody else has had it since.
    pub fn leave(&self) {
        if let Err(e) = self.end_session() {
            tracing::warn!(error = %e, "remote control did not end cleanly");
        }
    }

    /// Sends the device to its dock at the end of a run, past every hold.
    ///
    /// # Errors
    /// As [`Robot::go_home`].
    pub fn dock(&self) -> Result<(), RobotError> {
        let robot = Arc::clone(&self.state().last_robot);
        robot.go_home()?;
        self.went_home();
        Ok(())
    }

    fn went_home(&self) {
        let mut state = self.state();
        state.driving = Driving::Off;
        state.away = false;
    }

    fn robot(&self) -> Result<Arc<dyn Robot>, RobotError> {
        self.state().parts.as_ref().map(|p| Arc::clone(&p.robot)).ok_or_else(|| refused(Hold::Blind))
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
            let stopped = if unsure { robot.stop() } else { Ok(()) };
            let started = stopped.and_then(|()| {
                self.state().unsure = false;
                robot.start_session()
            });
            let mut state = self.state();
            state.driving = if started.is_ok() { Driving::On } else { Driving::Off };
            if matches!(started, Err(RobotError::OutcomeUnknown(_))) {
                // It may be off its dock.
                state.unsure = true;
                state.away |= !self.stationary;
            }
            started?;
            state.away |= !self.stationary;
            if state.stops != stops {
                return Err(RobotError::NotCarriedOut("stopped before it began".into()));
            }
        }
        // Entering takes a vacuum up to 20 s, and much can happen in that time.
        self.free()
    }

    fn noting<T>(&self, result: Result<T, RobotError>) -> Result<T, RobotError> {
        if matches!(result, Err(RobotError::NotActive)) {
            self.state().driving = Driving::Off;
        }
        result
    }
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
        self.noting(robot.move_and_wait(seq, m))
    }

    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        // A keep-alive keeps remote control; it must never be what enters it.
        let keep_alive = m.velocity.abs() < f64::EPSILON && m.omega.abs() < f64::EPSILON;
        if keep_alive && (self.state().driving != Driving::On || self.held().is_some()) {
            return Ok(());
        }
        let robot = self.driving()?;
        self.noting(robot.send_move(seq, m))
    }

    fn send_batch(&self, seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
        let robot = self.driving()?;
        self.noting(robot.send_batch(seq, moves))
    }

    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        let robot = self.driving()?;
        self.noting(robot.tilt(seq, degrees))
    }

    /// Sent whatever is held. A device that was never driven has nothing to stop, and telling a
    /// docked vacuum to would be the first thing anybody did to it.
    fn stop(&self) -> Result<(), RobotError> {
        let robot = {
            let mut state = self.state();
            state.stops += 1;
            if state.driving == Driving::Off && !state.unsure {
                return Ok(());
            }
            state.parts.as_ref().map(|p| Arc::clone(&p.robot))
        };
        robot.map_or(Ok(()), |r| r.stop())
    }

    fn go_home(&self) -> Result<(), RobotError> {
        let robot = self.free()?;
        robot.go_home()?;
        self.went_home();
        Ok(())
    }

    fn docked(&self) -> Result<Option<bool>, RobotError> {
        self.robot()?.docked()
    }

    fn end_session(&self) -> Result<(), RobotError> {
        let was = std::mem::replace(&mut self.state().driving, Driving::Off);
        if was == Driving::On { self.robot()?.end_session() } else { Ok(()) }
    }
}

impl Camera for DeviceSlot {
    fn latest(&self) -> Option<CameraFrame> {
        let camera = self.state().parts.as_ref().map(|p| Arc::clone(&p.camera))?;
        camera.latest()
    }
}

impl Speaker for DeviceSlot {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        if let Some(hold) = self.held() {
            return Err(refused(hold));
        }
        let speaker = self.state().parts.as_ref().map(|p| Arc::clone(&p.speaker)).ok_or_else(|| refused(Hold::Blind))?;
        speaker.play(pcm)
    }
}
