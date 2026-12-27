//! A pan-tilt camera (such as a Ring Stick Up Cam Pan-Tilt) driven as the panel's robot.
//!
//! The panel and the model keep their move grammar: a turn pans the camera by the same angle
//! (`L45` pans 45° left, `R90` 90° right) through `camera/step-ptz`, and STOP sends
//! `camera/stop-ptz`. The move line's `U20` and `D20` tilt it. A button held down turns it without a
//! pause, through `camera/move-ptz` and, on release, `camera/stop-ptz`. Driving (`F`, `B`, a speed) and
//! GO HOME are refused with a reason the model can read: the camera cannot move from its spot. Every message names the run's own RTC
//! session, as Port OS asks.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use skydive_sim::Bounds;

use crate::portos::{Messenger, body_of, robot_error};
use crate::robot::{MoveCmd, Moved, Robot, RobotError};

/// What the model is told first in a pan-tilt run.
pub const PAN_TILT_GUIDE: &str = "You are a camera. You stand in one place and look around: a turn (L45, R90, Turn left) pans you \
by that angle, and Tilt up, Tilt down or U20/D20 on the move line tilt you. You cannot drive and have no dock. Sounds \
play on your speaker. ";

/// How long a `step-ptz` may take to answer: the camera turns at most 360° a step.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a `move-ptz` may take to say that the camera turns.
const START_TIMEOUT: Duration = Duration::from_secs(5);
/// How long a `stop-ptz` may take to answer.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// The smallest and largest pan or tilt Port OS takes in one step, in degrees.
const MIN_DEGREES: f64 = 1.0;
const MAX_DEGREES: f64 = 360.0;

/// How long after a step the camera is sent the next one. It answers a step after [`ANSWER`], while it
/// still turns, and a step that comes then is answered as done and ignored. Measured on a Ring in
/// December 2026: with 0.25 s between ups and downs the picture ended two steps off, with 1 s and with 1.9 s
/// where it began; between 0.25 and 1 s nothing was tried. Its answer cannot show a lost step: it counts
/// the steps that were sent.
pub const STEP_TIME: Duration = Duration::from_secs(1);
/// How long a camera takes to answer a step.
const ANSWER: Duration = Duration::from_millis(200);
/// How long it still turns after its answer. A step that is slow to reach it is answered late, and its turn
/// ends late too.
pub const STILL_TURNS: Duration = STEP_TIME.saturating_sub(ANSWER);
/// One step of a Ring. Port OS makes a larger turn of the nearest number of them.
const STEP_DEGREES: f64 = 15.4;
/// What each further step of a larger turn adds: Port OS sends it 0.7 s after the answer to the last one.
const FURTHER_STEP: Duration = Duration::from_millis(700).saturating_add(ANSWER);

/// How long the camera turns for `degrees` of pan or tilt, in milliseconds: nothing else is sent to it before.
#[must_use]
pub fn turn_ms(degrees: f64) -> u32 {
    #[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // at most 24, and never negative
    let further = (degrees.abs().min(MAX_DEGREES) / STEP_DEGREES).round().max(1.0) as u32 - 1;
    u32::try_from((STEP_TIME + FURTHER_STEP * further).as_millis()).unwrap_or(u32::MAX)
}

/// The same turn, as long as the camera needs for it.
#[must_use]
pub fn paced(m: MoveCmd) -> MoveCmd {
    let angle = m.omega * f64::from(m.duration_ms) / 1000.0;
    let duration_ms = turn_ms(angle.to_degrees());
    MoveCmd { omega: angle / f64::from(duration_ms) * 1000.0, duration_ms, ..m }
}

/// Whether the camera came to the end of its range: it turned `turned` of the `asked` degrees. Half a step
/// less is only the nearest number of steps.
#[must_use]
pub fn at_the_end(asked: f64, turned: f64) -> bool {
    turned.abs() < 1.0 || turned.abs() + STEP_DEGREES / 2.0 + 1.0 < asked.abs()
}

/// Which way a step turns the camera: a pan (left, right) or a tilt (up, down).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Direction {
    Left,
    Right,
    Up,
    Down,
}

impl Direction {
    /// Every direction, in the order [`PanTiltCamera::turning_on`] takes them.
    pub const ALL: [Direction; 4] = [Direction::Up, Direction::Down, Direction::Left, Direction::Right];

    /// Whether this is a pan (left, right), not a tilt.
    #[must_use]
    pub fn pans(self) -> bool {
        matches!(self, Direction::Left | Direction::Right)
    }

    fn wire(self) -> &'static str {
        match self {
            Direction::Left => "LEFT",
            Direction::Right => "RIGHT",
            Direction::Up => "UP",
            Direction::Down => "DOWN",
        }
    }

    /// The sign of a step this way: left and up are positive.
    fn sign(self) -> f64 {
        match self {
            Direction::Left | Direction::Up => 1.0,
            Direction::Right | Direction::Down => -1.0,
        }
    }
}

/// The pan a move asks for: its turn (`omega` × duration) as degrees and a direction. Refused
/// when the move drives, or turns less than a degree.
///
/// # Errors
/// [`RobotError::OutOfRange`] with a reason the model can act on.
pub fn pan_of(m: MoveCmd) -> Result<(Direction, f64), RobotError> {
    if m.velocity != 0.0 {
        return Err(RobotError::OutOfRange("this camera cannot drive; turn it (L45, R90) to look around".into()));
    }
    let degrees = (m.omega * f64::from(m.duration_ms) / 1000.0).to_degrees();
    step_of("pan", degrees, Direction::Left, Direction::Right)
}

/// The tilt `degrees` (positive up) asks for: a direction and a size.
///
/// # Errors
/// [`RobotError::OutOfRange`] for a tilt under a degree.
pub fn tilt_of(degrees: f64) -> Result<(Direction, f64), RobotError> {
    step_of("tilt", degrees, Direction::Up, Direction::Down)
}

fn step_of(what: &str, degrees: f64, positive: Direction, negative: Direction) -> Result<(Direction, f64), RobotError> {
    if !degrees.is_finite() || degrees.abs() < MIN_DEGREES {
        return Err(RobotError::OutOfRange(format!("a {what} of {degrees:.1}° is under the camera's 1° step")));
    }
    let way = if degrees > 0.0 { positive } else { negative };
    Ok((way, (degrees.abs() * 10.0).round() / 10.0))
}

/// A pan-tilt camera as the panel's robot: turns pan it, STOP stops it, and nothing drives.
pub struct PanTiltCamera {
    messenger: Arc<dyn Messenger>,
    session_id: String,
    bounds: Bounds,
    /// Which of [`Direction::ALL`] it turns until stopped.
    turns_on: [bool; 4],
}

impl PanTiltCamera {
    /// A camera reached through `messenger`, panned inside the RTC session `session_id`. `bounds`
    /// lay out the panel's steps and the move line's turns, as for a robot.
    #[must_use]
    pub fn new(messenger: Arc<dyn Messenger>, session_id: impl Into<String>, bounds: Bounds) -> PanTiltCamera {
        PanTiltCamera { messenger, session_id: session_id.into(), bounds, turns_on: [false; 4] }
    }

    /// The camera also turns in these of [`Direction::ALL`] until it is stopped (`move-ptz`).
    #[must_use]
    pub fn turning_on(self, turns_on: [bool; 4]) -> PanTiltCamera {
        PanTiltCamera { turns_on, ..self }
    }

    /// `stop-ptz` on both axes: its reply.
    fn halt(&self) -> Result<Value, RobotError> {
        let body = json!({ "sessionId": self.session_id });
        self.messenger.send("camera", "stop-ptz", body, STOP_TIMEOUT).map_err(robot_error)
    }

    /// One `step-ptz` of `degrees` `way`, answered once the camera has moved: the signed angle
    /// it reports.
    fn step(&self, way: Direction, degrees: f64) -> Result<f64, RobotError> {
        let body = json!({ "direction": way.wire(), "degrees": degrees.min(MAX_DEGREES), "sessionId": self.session_id });
        let reply = self.messenger.send("camera", "step-ptz", body, STEP_TIMEOUT).map_err(robot_error)?;
        Ok(moved(way, degrees, &reply))
    }

    fn pan(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        let (way, degrees) = pan_of(m)?;
        Ok(Moved { seq, distance_m: 0.0, turned_deg: self.step(way, degrees)?, tilted_deg: 0.0, pose: None })
    }
}

/// The signed angle (left and up positive) a `ptz-position` reply reports, or the one asked for
/// when it says nothing: `movedDegrees` is short of it at the end of the camera's range.
fn moved(way: Direction, asked: f64, reply: &Value) -> f64 {
    way.sign() * body_of(reply).get("movedDegrees").and_then(Value::as_f64).unwrap_or(asked)
}

impl Robot for PanTiltCamera {
    fn bounds(&self) -> Bounds {
        self.bounds
    }
    /// Nothing: a camera has no remote-control session.
    fn start_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    /// Pans and waits for the camera's `ptz-position` reply.
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        self.pan(seq, m)
    }
    /// The same step: Port OS answers it once the camera has turned.
    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        self.pan(seq, m).map(|_| ())
    }
    /// `camera/stop-ptz` on both axes.
    fn stop(&self) -> Result<(), RobotError> {
        self.halt().map(|_| ())
    }
    fn turns_on(&self, way: Direction) -> bool {
        Direction::ALL.iter().zip(self.turns_on).any(|(d, on)| on && *d == way)
    }
    /// `camera/move-ptz` without a length: it answers once the camera turns. Port OS stops it at the
    /// end of its range, whatever becomes of us.
    fn start_turn(&self, seq: u64, way: Direction) -> Result<(), RobotError> {
        tracing::debug!(seq, ?way, "the camera turns until it is stopped");
        let body = json!({ "direction": way.wire(), "sessionId": self.session_id });
        self.messenger.send("camera", "move-ptz", body, START_TIMEOUT).map(|_| ()).map_err(robot_error)
    }
    /// `camera/stop-ptz` on both axes. A camera that had already come to the end of its range
    /// reports no degrees.
    fn stop_turn(&self, seq: u64, way: Direction) -> Result<Moved, RobotError> {
        let degrees = moved(way, 0.0, &self.halt()?);
        let (turned_deg, tilted_deg) = if way.pans() { (degrees, 0.0) } else { (0.0, degrees) };
        Ok(Moved { seq, distance_m: 0.0, turned_deg, tilted_deg, pose: None })
    }
    /// Tilts and waits for the camera's `ptz-position` reply.
    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        let (way, degrees) = tilt_of(degrees)?;
        Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: self.step(way, degrees)?, pose: None })
    }
    /// Refused: a camera has no dock.
    fn go_home(&self) -> Result<(), RobotError> {
        Err(RobotError::OutOfRange("this camera has no dock: it stays where it is".into()))
    }
    /// Nothing: a camera has no remote-control session.
    fn end_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn pan_tilts(&self) -> bool {
        true
    }
    fn first_note(&self) -> Option<&'static str> {
        Some(PAN_TILT_GUIDE)
    }
    fn start_note(&self) -> &'static str {
        "pan-tilt camera: turns pan it, U and D tilt it; nothing drives"
    }
}

#[cfg(test)]
mod tests {
    use portos_cloud::controller::{ControllerError, HoldCancel, HoldEnd, Sent};

    use super::*;

    fn turn(omega: f64, duration_ms: u32) -> MoveCmd {
        MoveCmd { velocity: 0.0, omega, duration_ms }
    }

    #[test]
    fn a_turn_pans_by_its_angle_left_positive() {
        let quarter = std::f64::consts::FRAC_PI_2;
        assert_eq!(pan_of(turn(quarter / 2.0, 2000)).unwrap(), (Direction::Left, 90.0));
        assert_eq!(pan_of(turn(-quarter / 2.0, 1000)).unwrap(), (Direction::Right, 45.0));
    }

    #[test]
    fn driving_and_a_tiny_turn_are_refused_with_a_reason() {
        let drive = pan_of(MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 1000 }).unwrap_err();
        assert!(matches!(&drive, RobotError::OutOfRange(why) if why.contains("cannot drive")), "{drive:?}");
        let tiny = pan_of(turn(0.01, 500)).unwrap_err();
        assert!(matches!(&tiny, RobotError::OutOfRange(why) if why.contains("1°")), "{tiny:?}");
    }

    #[test]
    fn the_reported_turn_follows_the_camera_at_its_range_end() {
        let reply = json!({ "header": { "name": "ptz-position" }, "body": { "movedDegrees": 30.0 } });
        assert_eq!(moved(Direction::Right, 90.0, &reply), -30.0);
        assert_eq!(moved(Direction::Left, 45.0, &json!({})), 45.0);
        assert_eq!(moved(Direction::Down, 20.0, &reply), -30.0);
    }

    #[test]
    fn a_turn_takes_a_second_for_its_first_step_and_most_of_one_for_each_more() {
        assert_eq!([5.0, 20.0, -20.0, 30.0, 45.0, 90.0].map(turn_ms), [1000, 1000, 1000, 1900, 2800, 5500]);
        let quick = turn(-std::f64::consts::FRAC_PI_2, 1000);
        let paced = paced(quick);
        assert_eq!((paced.duration_ms, pan_of(paced).unwrap()), (5500, pan_of(quick).unwrap()), "the same angle");
    }

    #[test]
    fn a_step_that_is_cut_short_is_the_end_of_the_range() {
        assert!(!at_the_end(20.0, 15.0) && !at_the_end(-5.0, -15.0) && !at_the_end(90.0, 93.0));
        assert!(at_the_end(20.0, 0.0) && at_the_end(5.0, 0.0) && at_the_end(90.0, 62.0));
    }

    #[test]
    fn a_tilt_is_up_for_positive_and_refused_under_a_degree() {
        assert_eq!(tilt_of(20.0).unwrap(), (Direction::Up, 20.0));
        assert_eq!(tilt_of(-15.04).unwrap(), (Direction::Down, 15.0));
        let tiny = tilt_of(0.5).unwrap_err();
        assert!(matches!(&tiny, RobotError::OutOfRange(why) if why.contains("tilt")), "{tiny:?}");
    }

    #[derive(Default)]
    struct Told(std::sync::Mutex<Vec<(String, Value)>>);

    impl Messenger for Told {
        fn send(&self, interface: &str, message: &str, body: Value, _timeout: Duration) -> Result<Value, ControllerError> {
            self.0.lock().unwrap().push((format!("{interface}/{message}"), body));
            Ok(json!({ "body": { "movedDegrees": 12.0 } }))
        }
        fn send_request(&self, _: &str, _: &str, _: Value, _: Duration) -> Result<Sent, ControllerError> {
            unreachable!("no session is opened")
        }
        fn hold(&self, _: &str, _: &HoldCancel) -> Result<HoldEnd, ControllerError> {
            unreachable!("nothing is held")
        }
    }

    #[test]
    fn a_held_turn_is_one_move_and_one_stop() {
        let sent = Arc::new(Told::default());
        let camera = PanTiltCamera::new(Arc::clone(&sent) as Arc<dyn Messenger>, "s1", Bounds::default());
        assert!(!Direction::ALL.iter().any(|way| camera.turns_on(*way)), "steps only, unless it is told otherwise");
        let camera = camera.turning_on([false, true, true, false]);
        assert_eq!(Direction::ALL.map(|way| camera.turns_on(way)), [false, true, true, false]);
        camera.start_turn(1, Direction::Down).unwrap();
        let stopped = camera.stop_turn(1, Direction::Down).unwrap();
        assert_eq!((stopped.turned_deg, stopped.tilted_deg), (0.0, -12.0));
        assert_eq!(camera.stop_turn(2, Direction::Left).unwrap().turned_deg, 12.0);
        let sent = sent.0.lock().unwrap();
        assert_eq!(sent[0], ("camera/move-ptz".into(), json!({ "direction": "DOWN", "sessionId": "s1" })));
        assert_eq!(sent[1], ("camera/stop-ptz".into(), json!({ "sessionId": "s1" })));
    }

    #[test]
    fn the_model_is_told_that_it_is_the_camera() {
        assert!(PAN_TILT_GUIDE.starts_with("You are a camera."), "{PAN_TILT_GUIDE}");
        assert!(!PAN_TILT_GUIDE.contains("robot"), "{PAN_TILT_GUIDE}");
    }
}
