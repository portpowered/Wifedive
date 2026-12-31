//! The device as the panel sees it for the whole run, whatever happens to its camera session, and
//! the gate that decides whether it may move.

use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use droid_devices::{BatchLimits, Bounds, Camera, CameraFrame, Direction, MoveCmd, Moved, OpenDevice, Parts, Robot, RobotError, Speaker};
use droid_sound::mixer::{Begun, Mixer};
use droid_sound::{Delivery, Desk, Voices};

/// How long going home waits for a start of remote control to be answered: it may take 45 s.
const SETTLE: Duration = Duration::from_secs(45);
/// How long after it was sent home a device is taken to be there: not every one says so.
const HOME_WITHIN: Duration = Duration::from_mins(10);

/// The initial action can take a vacuum off its dock. It consumes its own
/// observation and does not include the subsequent directional move.
pub(super) const ENTERED: &str = "Remote control started. Observe again before taking a directional step.";
pub(super) const FRESH: Duration = Duration::from_millis(crate::panel::CAMERA_LOST_MS);
const MIC_LIVE: Duration = Duration::from_secs(1);

#[derive(Default)]
struct VoiceMotion {
    heard: Option<Instant>,
    observed: Option<Instant>,
    dispatched: bool,
    uncertain: bool,
}

impl VoiceMotion {
    fn listening(&self) -> bool {
        self.heard.is_some_and(|at| at.elapsed() < MIC_LIVE)
    }

    /// A cancelled action that may have reached the device is never
    /// repeated. Keep that decision for the full visit, including handback.
    fn finish(&mut self, known: bool) {
        self.observed = None;
        self.uncertain |= self.dispatched && !known;
        self.dispatched = false;
    }
}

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
    mixer: Arc<Mixer>,
}

impl Open {
    fn new(device: &dyn OpenDevice) -> Open {
        let Parts { robot, camera, speaker } = device.parts();
        let mixer = Arc::new(Mixer::default());
        Open { robot, camera, desk: Arc::new(Desk::with_mixer(Arc::clone(&mixer), speaker)), mixer }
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
    voice: Option<VoiceMotion>,
    /// Direct voice calls can retract streaming speech on interruption.
    interruptible_speech: bool,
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
    /// Consume exactly one observation at the worker's point of dispatch,
    /// after queueing, and again for a new step following vacuum entry.
    fn authorize(&mut self) -> Result<(), RobotError> {
        let Some(voice) = &mut self.voice else { return Ok(()) };
        if !self.holds.is_empty()
            || voice.uncertain
            || !voice.listening()
            || voice.dispatched
            || voice.observed.take().is_none_or(|at| at.elapsed() >= FRESH)
            || self.open.as_ref().and_then(|o| o.camera.latest()).is_none_or(|f| !f.is_complete() || f.captured.elapsed() >= FRESH)
        {
            return Err(RobotError::Unavailable("No live microphone or fresh authorized view".into()));
        }
        voice.dispatched = true;
        Ok(())
    }

    fn cancel(&mut self) {
        if let Some(voice) = &mut self.voice {
            voice.finish(false);
        }
        if self.interruptible_speech
            && let Some(open) = &self.open
        {
            open.mixer.interrupt_speech();
        }
    }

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

struct Permission {
    generation: u64,
    since: Instant,
    voice_ready: bool,
}

impl Permission {
    fn revoke(&mut self) {
        self.generation += 1;
        self.since = Instant::now();
        self.voice_ready = false;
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
    /// Serialize a delegated button click with invalidation. The panel can ask for state
    /// while handling a click, so never hold the state lock across a click.
    permission: Mutex<Permission>,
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
            permission: Mutex::new(Permission { generation: 0, since: Instant::now(), voice_ready: false }),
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
                voice: None,
                interruptible_speech: false,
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

    /// Enable interruption for the direct voice call on this slot.
    pub(super) fn interruptible_speech(&self) {
        self.state().interruptible_speech = true;
    }

    /// Goes on with speech that is made while it plays ([`Desk::talk`]), and says how long all of it still plays.
    /// A hold can race a direct call's last frame. Drop it without reporting a speaker failure.
    ///
    /// # Errors
    /// Something silences the device, or its speaker does not take sound as it is made.
    pub fn talk(&self, pcm: &[i16]) -> Result<Duration, RobotError> {
        // Keep the slot locked through enqueue so a hold cannot clear the
        // stream between the permission check and the frame reaching the desk.
        let state = self.state();
        if state.interruptible_speech && !state.holds.is_empty() {
            return Ok(Duration::ZERO);
        }
        state.free_desk()?.talk(pcm)
    }

    /// The mixer waits for every outgoing frame to be submitted to the RTC
    /// writer. A lost packet, unavailable line or muted device fails closed.
    pub(super) fn greeting_drained(&self) -> Option<bool> {
        let state = self.state();
        let open = state.open.as_ref()?;
        if state.volume == 0 || !state.holds.is_empty() || !open.desk.connected() {
            return None;
        }
        let drained = !open.mixer.busy();
        if open.desk.broke_off() {
            return None;
        }
        Some(drained && open.desk.delivery().frames != 0)
    }

    /// How the sound went out so far, on a speaker that takes it frame by frame.
    #[must_use]
    pub fn delivery(&self) -> Delivery {
        let state = self.state();
        state.open.as_ref().map_or(state.delivered, |open| state.delivered + open.desk.delivery())
    }

    /// A task started before a hold cannot resume after handback.
    pub(super) fn permit(&self) -> Option<u64> {
        let permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        self.held().is_none().then_some(permit.generation)
    }

    pub(super) fn response_permit(&self, started: Instant) -> Option<u64> {
        let permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        (started > permit.since && self.held().is_none()).then_some(permit.generation)
    }

    pub(super) fn accepting_voice_tasks(&self, since: Option<Instant>) {
        let mut permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        permit.voice_ready = since.is_some_and(|at| at > permit.since) && self.held().is_none();
    }

    pub(super) fn voice_ready(&self) -> bool {
        self.permission.lock().unwrap_or_else(PoisonError::into_inner).voice_ready
    }

    pub(super) fn cancel_tasks(&self) {
        let mut permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        permit.revoke();
        self.state().cancel();
    }

    /// New speech invalidates a running action. Its own request was already
    /// timestamped by the voice provider, so preserve the external cutoff.
    pub(super) fn barge_in(&self) {
        let mut permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        permit.generation += 1;
        self.state().cancel();
    }

    pub(super) fn guard_motion(&self) {
        self.state().voice = Some(VoiceMotion::default());
    }

    pub(super) fn uncertain(&self) -> bool {
        self.state().voice.as_ref().is_some_and(|voice| voice.uncertain)
    }

    /// Called on every voice tick. Losing the live stop channel during
    /// execution requires an immediate halt and cancels pending work.
    pub(super) fn listening(&self, heard: Option<Instant>) -> bool {
        let mut state = self.state();
        let Some(voice) = &mut state.voice else { return false };
        voice.heard = heard;
        if !voice.listening() && (voice.observed.is_some() || voice.dispatched) {
            voice.finish(false);
            return true;
        }
        false
    }

    pub(super) fn voice_click(&self, token: u64, captured: Instant, action: impl FnOnce()) -> bool {
        let permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        if permit.generation != token || self.held().is_some() || captured.elapsed() >= FRESH {
            return false;
        }
        {
            let mut state = self.state();
            let Some(voice) = &mut state.voice else { return false };
            if voice.uncertain || voice.dispatched || !voice.listening() {
                return false;
            }
            voice.observed = Some(captured);
        }
        action();
        true
    }

    pub(super) fn finish_step(&self, known: bool) {
        if let Some(voice) = &mut self.state().voice {
            voice.finish(known);
        }
    }

    /// Execute only a non-blocking panel action. The worker sending it checks holds again.
    pub(super) fn while_permitted(&self, token: u64, action: impl FnOnce()) -> bool {
        let permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        if permit.generation != token || self.held().is_some() {
            return false;
        }
        action();
        true
    }

    /// Turns a hold on or off and reports whether that changed anything.
    /// A hold interrupts buffered direct voice audio. A silencing hold also
    /// ends music. Whole sentences and sound effects play to their end.
    pub fn hold(&self, hold: Hold, on: bool) -> bool {
        let mut permit = self.permission.lock().unwrap_or_else(PoisonError::into_inner);
        let mut state = self.state();
        let was = state.holds.contains(&hold);
        if on && !was {
            permit.revoke();
            state.cancel();
            state.holds.push(hold);
            // With the state locked: no key can start in between.
            if hold.silences()
                && let Some(open) = &state.open
            {
                open.desk.hush();
            }
        } else if !on && was {
            // Replies begun while the human had control are stale too.
            permit.revoke();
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

    /// The next driver owns the vacuum's position. Do not dock it on their behalf.
    pub(super) fn relinquish_docking(&self) {
        self.state().away = false;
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
        {
            let mut state = self.state();
            state.authorize()?;
            state.moving();
        }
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
                if self.can_leave()
                    && let Err(error) = state.authorize()
                {
                    state.driving = Driving::Off;
                    return Err(error);
                }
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
                Err(_) if before.is_none() && state.voice.is_some() => {}
                // Nothing was sent: the device is where it was, unless a person has moved it since.
                Err(RobotError::NotSignedIn(_) | RobotError::LinkRevoked(_) | RobotError::OutOfTime(_) | RobotError::Stationary) => {
                    if let Some((away, may_move, homeward)) = before {
                        state.away = if state.voice.is_some() && state.holds.contains(&Hold::TakenOver) {
                            false
                        } else {
                            away || (self.can_leave() && state.holds.contains(&Hold::TakenOver))
                        };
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
            if self.can_leave() && state.voice.is_some() {
                return Err(RobotError::NotCarriedOut(ENTERED.into()));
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

#[cfg(test)]
mod tests {
    use super::*;
    use droid_devices::DeviceDriver as _;
    use droid_sound::mixer::{FRAME, KEPT_BACK, length};
    use portos_testkit::droid::ScriptedDevice;

    #[test]
    fn a_direct_visit_drops_buffered_speech_on_holds_and_interruptions() -> Result<(), Box<dyn std::error::Error>> {
        let device = ScriptedDevice::new();
        device.stream();
        let open = device.open()?;
        let slot = DeviceSlot::new(open.as_ref(), false);
        let frame = [500; FRAME];
        let fresh = KEPT_BACK + length(&frame);
        let queued = vec![4000; 100 * FRAME];

        // Ordinary calls can still speak while pictures are frozen.
        assert!(slot.hold(Hold::Blind, true));
        assert_eq!(slot.talk(&frame)?, fresh);
        assert!(slot.hold(Hold::Blind, false));

        slot.interruptible_speech();
        for hold in [Hold::TakenOver, Hold::Blind] {
            slot.talk(&queued)?;
            assert!(slot.hold(hold, true));
            assert_eq!(slot.talk(&queued)?, Duration::ZERO, "a racing frame must be discarded");
            assert!(slot.hold(hold, false));
            assert_eq!(slot.talk(&frame)?, fresh, "no previous audio queued after handback");
        }
        slot.talk(&queued)?;
        slot.barge_in();
        assert_eq!(slot.talk(&frame)?, fresh, "the agent was interrupted");
        slot.talk(&queued)?;
        slot.cancel_tasks();
        assert_eq!(slot.talk(&frame)?, fresh, "the audio-only call was interrupted");
        open.close();
        Ok(())
    }

    #[test]
    fn the_worker_rechecks_the_observed_frame_before_entry_and_the_actual_move() -> Result<(), Box<dyn std::error::Error>> {
        let device = ScriptedDevice::new();
        let open = device.open()?;
        let slot = DeviceSlot::new(open.as_ref(), false);
        slot.guard_motion();
        let now = Instant::now();
        let deadline = now + Duration::from_secs(5);
        while slot.latest().is_none() {
            assert!(Instant::now() < deadline);
            std::thread::park_timeout(Duration::from_millis(10));
        }
        let step = MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 1000 };
        for driving in [Driving::Off, Driving::On] {
            slot.state().driving = driving;
            let now = Instant::now();
            slot.listening(Some(now));
            assert!(slot.voice_click(0, now, || {}), "accepted at queue time");
            // The camera continues producing fresh frames. Only the frame
            // actually seen by the agent has aged in the work queue.
            slot.state().voice.as_mut().ok_or("guard gone")?.observed = Some(now.checked_sub(FRESH).ok_or("clock too young")?);
            assert!(matches!(slot.move_and_wait(1, step), Err(RobotError::Unavailable(_))));
            assert!(!slot.away() && !slot.uncertain());
        }
        assert_eq!((device.count("start"), device.count("move")), (0, 0));
        open.close();
        Ok(())
    }
}
