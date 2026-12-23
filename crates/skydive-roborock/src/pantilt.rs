//! A pan-tilt camera (such as a Ring Stick Up Cam Pan-Tilt) driven as the panel's robot.
//!
//! The panel and the model keep their move grammar: a turn pans the camera by the same angle
//! (`L45` pans 45° left, `R90` 90° right) through `camera/step-ptz`, and STOP sends
//! `camera/stop-ptz`. Driving (`F`, `B`, a speed) and GO HOME are refused with a reason the
//! model can read: the camera cannot move from its spot. Every message names the run's own RTC
//! session, as Port OS asks.

use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};

use skydive_sim::Bounds;

use crate::portos::{Messenger, body_of, robot_error};
use crate::robot::{MoveCmd, Moved, Robot, RobotError};

/// What the model is told first in a pan-tilt run.
pub const PAN_TILT_GUIDE: &str = "This is a pan-tilt camera on a shelf, not a robot: a turn (L45, R90, Turn left) pans it by that \
angle. It cannot drive, so forward, back and GO HOME are refused, and it plays no sound. ";

/// How long a `step-ptz` may take to answer: the camera turns at most 360° a step.
const STEP_TIMEOUT: Duration = Duration::from_secs(15);
/// How long a `stop-ptz` may take to answer.
const STOP_TIMEOUT: Duration = Duration::from_secs(5);
/// The smallest and largest pan Port OS takes in one step, in degrees.
const MIN_DEGREES: f64 = 1.0;
const MAX_DEGREES: f64 = 360.0;

/// Which way a pan turns.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pan {
    Left,
    Right,
}

impl Pan {
    fn wire(self) -> &'static str {
        match self {
            Pan::Left => "LEFT",
            Pan::Right => "RIGHT",
        }
    }
}

/// The pan a move asks for: its turn (`omega` × duration) as degrees and a direction. Refused
/// when the move drives, or turns less than a degree.
///
/// # Errors
/// [`RobotError::OutOfRange`] with a reason the model can act on.
pub fn pan_of(m: MoveCmd) -> Result<(Pan, f64), RobotError> {
    if m.velocity != 0.0 {
        return Err(RobotError::OutOfRange("this camera cannot drive; turn it (L45, R90) to look around".into()));
    }
    let degrees = (m.omega * f64::from(m.duration_ms) / 1000.0).to_degrees();
    if degrees.abs() < MIN_DEGREES {
        return Err(RobotError::OutOfRange(format!("a pan of {degrees:.1}° is under the camera's 1° step")));
    }
    let pan = if degrees > 0.0 { Pan::Left } else { Pan::Right };
    Ok((pan, (degrees.abs() * 10.0).round() / 10.0))
}

/// A pan-tilt camera as the panel's robot: turns pan it, STOP stops it, and nothing drives.
pub struct PanTiltCamera {
    messenger: Arc<dyn Messenger>,
    session_id: String,
    bounds: Bounds,
}

impl PanTiltCamera {
    /// A camera reached through `messenger`, panned inside the RTC session `session_id`. `bounds`
    /// lay out the panel's steps and the move line's turns, as for a robot.
    #[must_use]
    pub fn new(messenger: Arc<dyn Messenger>, session_id: impl Into<String>, bounds: Bounds) -> PanTiltCamera {
        PanTiltCamera { messenger, session_id: session_id.into(), bounds }
    }

    fn step(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        let (pan, degrees) = pan_of(m)?;
        let body = json!({ "direction": pan.wire(), "degrees": degrees.min(MAX_DEGREES), "sessionId": self.session_id });
        let reply = self.messenger.send("camera", "step-ptz", body, STEP_TIMEOUT).map_err(robot_error)?;
        Ok(Moved { seq, distance_m: 0.0, turned_deg: turned(pan, degrees, &reply), pose: None })
    }
}

/// The signed turn (left positive) a `ptz-position` reply reports, or the one asked for when it
/// says nothing: `movedDegrees` is short of it at the end of the camera's range.
fn turned(pan: Pan, asked: f64, reply: &Value) -> f64 {
    let moved = body_of(reply).get("movedDegrees").and_then(Value::as_f64).unwrap_or(asked);
    if pan == Pan::Left { moved } else { -moved }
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
        self.step(seq, m)
    }
    /// The same step: Port OS answers it once the camera has turned.
    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        self.step(seq, m).map(|_| ())
    }
    /// `camera/stop-ptz` on both axes.
    fn stop(&self) -> Result<(), RobotError> {
        let body = json!({ "sessionId": self.session_id });
        self.messenger.send("camera", "stop-ptz", body, STOP_TIMEOUT).map(|_| ()).map_err(robot_error)
    }
    /// Refused: a camera has no dock.
    fn go_home(&self) -> Result<(), RobotError> {
        Err(RobotError::OutOfRange("this camera has no dock: it stays where it is".into()))
    }
    /// Nothing: a camera has no remote-control session.
    fn end_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn first_note(&self) -> Option<&'static str> {
        Some(PAN_TILT_GUIDE)
    }
    fn start_note(&self) -> &'static str {
        "pan-tilt camera: turns pan it; nothing drives"
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(omega: f64, duration_ms: u32) -> MoveCmd {
        MoveCmd { velocity: 0.0, omega, duration_ms }
    }

    #[test]
    fn a_turn_pans_by_its_angle_left_positive() {
        let quarter = std::f64::consts::FRAC_PI_2;
        assert_eq!(pan_of(turn(quarter / 2.0, 2000)).unwrap(), (Pan::Left, 90.0));
        assert_eq!(pan_of(turn(-quarter / 2.0, 1000)).unwrap(), (Pan::Right, 45.0));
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
        assert_eq!(turned(Pan::Right, 90.0, &reply), -30.0);
        assert_eq!(turned(Pan::Left, 45.0, &json!({})), 45.0);
    }
}
