//! The drive buttons' moves: one short step each, fitted to the robot's [`Bounds`].

use std::f64::consts::PI;

use skydive_sim::Bounds;

use crate::robot::MoveCmd;

/// A drive button.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Motion {
    Forward,
    Back,
    TurnLeft,
    TurnRight,
    TurnAround,
}

impl Motion {
    /// Every drive button, in panel order.
    pub const ALL: [Motion; 5] = [Motion::Forward, Motion::Back, Motion::TurnLeft, Motion::TurnRight, Motion::TurnAround];

    /// The button's label.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Motion::Forward => "Forward",
            Motion::Back => "Back",
            Motion::TurnLeft => "Turn left",
            Motion::TurnRight => "Turn right",
            Motion::TurnAround => "Turn around",
        }
    }
}

/// How far a drive step goes, in metres.
pub const STEP_M: f64 = 0.3;
/// How far a turn step turns, in radians (30 degrees).
pub const TURN_RAD: f64 = PI / 6.0;
/// The fastest a step drives, in m/s.
pub const DRIVE_SPEED: f64 = 0.3;
/// The fastest a step turns, in rad/s.
pub const TURN_SPEED: f64 = 0.785;

/// The move for one step of `m`: 0.3 m forward or back at up to 0.3 m/s, 30 degrees left or right
/// or 180 degrees around at up to 0.785 rad/s. The duration is the nearest multiple of the
/// bounds' increment (rounded up instead if the nearest would need more than the bounds allow),
/// within the bounds' durations; the speed is then set so the step covers its distance, clamped
/// to the bounds.
#[must_use]
pub fn step(m: Motion, b: &Bounds) -> MoveCmd {
    step_with(m, b, Steps::default())
}

/// How far one button step goes: `drive_m` for Forward and Back, `turn_deg` for Turn left and
/// right (Turn around is always 180 degrees).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Steps {
    pub drive_m: f64,
    pub turn_deg: f64,
}

impl Default for Steps {
    fn default() -> Self {
        Steps { drive_m: STEP_M, turn_deg: TURN_RAD.to_degrees() }
    }
}

impl Steps {
    /// Steps within reason: a drive of more than 0 and at most 2 m, a turn of more than 0 and at most
    /// 180 degrees.
    ///
    /// # Errors
    /// Either is out of that range (or not a number).
    pub fn new(drive_m: f64, turn_deg: f64) -> Result<Steps, String> {
        if !(drive_m > 0.0 && drive_m <= 2.0) {
            return Err(format!("a drive step is more than 0 and at most 2 m, not {drive_m}"));
        }
        if !(turn_deg > 0.0 && turn_deg <= 180.0) {
            return Err(format!("a turn step is more than 0 and at most 180 degrees, not {turn_deg}"));
        }
        Ok(Steps { drive_m, turn_deg })
    }
}

/// [`step`] with step sizes of the caller's.
#[must_use]
pub fn step_with(m: Motion, b: &Bounds, steps: Steps) -> MoveCmd {
    let turn = steps.turn_deg.to_radians();
    let (distance, angle) = match m {
        Motion::Forward => (steps.drive_m, 0.0),
        Motion::Back => (-steps.drive_m, 0.0),
        Motion::TurnLeft => (0.0, turn),
        Motion::TurnRight => (0.0, -turn),
        Motion::TurnAround => (0.0, PI),
    };
    if distance == 0.0 {
        let (duration_ms, omega) = fit(angle, TURN_SPEED, b.min_omega, b.max_omega, b);
        MoveCmd { velocity: 0.0, omega, duration_ms }
    } else {
        let (duration_ms, velocity) = fit(distance, DRIVE_SPEED, b.min_velocity, b.max_velocity, b);
        MoveCmd { velocity, omega: 0.0, duration_ms }
    }
}

/// What a button step of `steps` falls short by on a robot with bounds `b`, when one move cannot
/// cover it (the step is then clamped to the longest move): a warning for people, `None` when
/// both step sizes fit.
#[must_use]
pub fn steps_beyond(steps: Steps, b: &Bounds) -> Option<String> {
    let travelled = |m: MoveCmd| (m.velocity.abs() + m.omega.abs()) * f64::from(m.duration_ms) / 1000.0;
    let mut short = Vec::new();
    for (motion, wanted, unit, scale) in [
        (Motion::Forward, steps.drive_m, "m", 1.0),
        (Motion::Back, steps.drive_m, "m", 1.0),
        (Motion::TurnLeft, steps.turn_deg, "deg", PI / 180.0),
    ] {
        let got = travelled(step_with(motion, b, steps)) / scale;
        if got + 1e-6 < wanted * 0.99 {
            short.push(format!("{motion:?} {wanted} {unit} goes only {got:.2} {unit}"));
        }
    }
    (!short.is_empty()).then(|| format!("a step is longer than one robot move can go: {}", short.join(", ")))
}

/// The step sizes `cmd` (a button's step of `steps` for `m`) actually covers: `steps`, but with
/// the drive or turn shortened when one robot move could not cover it (see [`steps_beyond`]).
#[must_use]
pub fn steps_sent(m: Motion, cmd: &MoveCmd, steps: Steps) -> Steps {
    let secs = f64::from(cmd.duration_ms) / 1000.0;
    let (drive, turn) = ((cmd.velocity * secs).abs(), (cmd.omega * secs).abs().to_degrees());
    match m {
        Motion::Forward | Motion::Back if drive < steps.drive_m * 0.99 => Steps { drive_m: drive, ..steps },
        Motion::TurnLeft | Motion::TurnRight if turn < steps.turn_deg * 0.99 => Steps { turn_deg: turn, ..steps },
        _ => steps,
    }
}

/// The duration and rate that cover `amount` at up to `speed` within `min_rate..=max_rate`.
fn fit(amount: f64, speed: f64, min_rate: f64, max_rate: f64, b: &Bounds) -> (u32, f64) {
    let limit = if amount >= 0.0 { max_rate } else { -min_rate };
    let cap = speed.min(limit);
    let inc = f64::from(b.duration_increment_ms.max(1));
    let lowest = (f64::from(b.min_duration_ms) / inc).ceil().max(1.0) * inc;
    let highest = (f64::from(b.max_duration_ms) / inc).floor() * inc;
    let ideal_ms = if cap > 0.0 { amount.abs() / cap * 1000.0 } else { highest };
    let mut ms = ((ideal_ms / inc).round() * inc).max(inc);
    if amount.abs() / ms * 1000.0 > limit + 1e-9 {
        ms += inc;
    }
    let ms = ms.clamp(lowest, highest.max(lowest));
    let rate = (amount / ms * 1000.0).clamp(min_rate.min(0.0), max_rate.max(0.0));
    (whole_ms(ms), rate)
}

/// `ms` (already a whole, clamped number) as a `u32`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)]
fn whole_ms(ms: f64) -> u32 {
    ms.round().clamp(0.0, f64::from(u32::MAX)) as u32
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f64, b: f64) -> bool {
        (a - b).abs() < 1e-3
    }

    #[test]
    fn step_sizes_are_the_callers() {
        let b = Bounds::default();
        assert_eq!(step_with(Motion::Forward, &b, Steps::default()), step(Motion::Forward, &b));
        let s = Steps::new(0.6, 90.0).unwrap_or_else(|e| unreachable!("{e}"));
        let f = step_with(Motion::Forward, &b, s);
        assert!(close(f.velocity * f64::from(f.duration_ms) / 1000.0, 0.6), "{f:?}");
        let l = step_with(Motion::TurnLeft, &b, s);
        assert!(close(l.omega * f64::from(l.duration_ms) / 1000.0, PI / 2.0), "{l:?}");
        for (d, t) in [(0.0, 30.0), (2.5, 30.0), (0.3, 0.0), (0.3, 181.0), (f64::NAN, 30.0)] {
            assert!(Steps::new(d, t).is_err(), "{d} {t}");
        }
    }

    #[test]
    fn a_step_one_move_cannot_cover_is_named() {
        let b = Bounds::default();
        assert_eq!(steps_beyond(Steps::default(), &b), None);
        let short = Bounds { max_duration_ms: 1000, ..b };
        let warning = steps_beyond(Steps::new(1.0, 30.0).unwrap_or_else(|e| unreachable!("{e}")), &short);
        let warning = warning.unwrap_or_else(|| unreachable!("1 m in at most 1 s at 0.3 m/s"));
        assert!(warning.contains("Forward 1 m goes only 0.30 m") && !warning.contains("TurnLeft"), "{warning}");
    }

    #[test]
    fn a_shortened_step_is_what_was_sent() {
        let short = Bounds { max_duration_ms: 1000, ..Bounds::default() };
        let s = Steps::new(1.0, 30.0).unwrap_or_else(|e| unreachable!("{e}"));
        let sent = steps_sent(Motion::Forward, &step_with(Motion::Forward, &short, s), s);
        assert!(close(sent.drive_m, 0.3) && close(sent.turn_deg, 30.0), "{sent:?}");
        let b = Bounds::default();
        assert_eq!(steps_sent(Motion::TurnLeft, &step_with(Motion::TurnLeft, &b, s), s), s, "a step that fits is the configured one");
    }

    #[test]
    fn default_bounds_steps() {
        let b = Bounds::default();
        let f = step(Motion::Forward, &b);
        assert_eq!(f.duration_ms, 1000);
        assert!(close(f.velocity, 0.3) && f.omega == 0.0, "{f:?}");
        let k = step(Motion::Back, &b);
        assert_eq!(k.duration_ms, 1000);
        assert!(close(k.velocity, -0.3) && k.omega == 0.0, "{k:?}");
        let l = step(Motion::TurnLeft, &b);
        assert_eq!(l.duration_ms, 700);
        assert!(close(l.omega, TURN_RAD / 0.7) && l.velocity == 0.0, "{l:?}");
        let r = step(Motion::TurnRight, &b);
        assert_eq!(r.duration_ms, 700);
        assert!(close(r.omega, -TURN_RAD / 0.7), "{r:?}");
        let a = step(Motion::TurnAround, &b);
        assert_eq!(a.duration_ms, 4000);
        assert!(close(a.omega, PI / 4.0), "{a:?}");
        assert!(a.omega <= b.max_omega);
    }

    #[test]
    fn a_coarser_increment_rounds_to_its_multiples() {
        let b = Bounds { duration_increment_ms: 500, min_duration_ms: 500, ..Bounds::default() };
        assert_eq!(step(Motion::Forward, &b).duration_ms, 1000);
        let l = step(Motion::TurnLeft, &b);
        assert_eq!(l.duration_ms, 500, "667 ms rounds to 500");
        assert!(close(l.omega, TURN_RAD / 0.5), "{l:?}");
        assert_eq!(step(Motion::TurnAround, &b).duration_ms, 4000);
    }

    #[test]
    fn a_slower_robot_takes_longer() {
        let b = Bounds { max_velocity: 0.2, min_velocity: -0.2, ..Bounds::default() };
        let f = step(Motion::Forward, &b);
        assert_eq!(f.duration_ms, 1500);
        assert!(close(f.velocity, 0.2), "{f:?}");
        let k = step(Motion::Back, &b);
        assert!(close(k.velocity, -0.2) && k.duration_ms == 1500, "{k:?}");
    }

    #[test]
    fn rounds_up_rather_than_exceed_the_bounds_speed() {
        // 30 degrees at 0.5 rad/s is 1047 ms: the nearest 1000 ms would need 0.524 rad/s.
        let b = Bounds { max_omega: 0.5, min_omega: -0.5, ..Bounds::default() };
        let l = step(Motion::TurnLeft, &b);
        assert_eq!(l.duration_ms, 1100);
        assert!(l.omega <= 0.5 && close(l.omega, TURN_RAD / 1.1), "{l:?}");
    }

    #[test]
    fn every_step_is_within_the_bounds() {
        for b in [
            Bounds::default(),
            Bounds { duration_increment_ms: 500, min_duration_ms: 500, ..Bounds::default() },
            Bounds { max_duration_ms: 2000, ..Bounds::default() },
            Bounds { duration_increment_ms: 0, ..Bounds::default() },
        ] {
            for m in Motion::ALL {
                let c = step(m, &b);
                assert!((b.min_duration_ms..=b.max_duration_ms).contains(&c.duration_ms), "{m:?} {c:?} {b:?}");
                if b.duration_increment_ms > 0 {
                    assert_eq!(c.duration_ms % b.duration_increment_ms, 0, "{m:?} {c:?}");
                }
                assert!((b.min_velocity..=b.max_velocity).contains(&c.velocity), "{m:?} {c:?}");
                assert!((b.min_omega..=b.max_omega).contains(&c.omega), "{m:?} {c:?}");
            }
        }
    }
}
