//! The simulated robot vacuum: unicycle kinematics in 10 ms steps and the rules of the Port OS
//! remote-control capability.

use std::f64::consts::{PI, TAU};
use std::time::Duration;

use crate::world::World;

/// The robot's radius, in metres.
pub const ROBOT_RADIUS: f64 = 0.17;

/// Integration step.
const STEP: Duration = Duration::from_millis(10);
/// Remote control drops after this long without a move.
const IDLE_DROP: Duration = Duration::from_secs(30);
/// Re-entering remote control delays the next move's motion by this much.
const REENTRY: Duration = Duration::from_secs(2);
/// A move with a velocity must cover at least this far.
const MIN_DISTANCE_M: f64 = 0.05;
/// A turn in place must turn at least this much.
const MIN_TURN_DEG: f64 = 5.0;
/// Slack for the summed 10 ms steps when comparing with the minimums.
const EPS: f64 = 1e-9;
/// Where the robot starts.
const START: Pose = Pose { x: 1.0, y: 1.0, heading: 0.0 };

/// The limits a move must respect.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Bounds {
    /// Metres per second (negative drives backwards).
    pub min_velocity: f64,
    pub max_velocity: f64,
    /// Radians per second (positive turns left).
    pub min_omega: f64,
    pub max_omega: f64,
    pub min_duration_ms: u32,
    pub max_duration_ms: u32,
    /// Every duration must be a multiple of this.
    pub duration_increment_ms: u32,
}

impl Default for Bounds {
    /// The Roborock's limits: ±0.3 m/s, ±1.57 rad/s, 100 ms to 10 s in steps of 100 ms.
    fn default() -> Self {
        Bounds {
            min_velocity: -0.3,
            max_velocity: 0.3,
            min_omega: -1.57,
            max_omega: 1.57,
            min_duration_ms: 100,
            max_duration_ms: 10_000,
            duration_increment_ms: 100,
        }
    }
}

/// Where the robot is and which way it faces.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    /// Metres east.
    pub x: f64,
    /// Metres north.
    pub y: f64,
    /// Radians in `(-PI, PI]`: 0 faces +x, positive is counter-clockwise (left).
    pub heading: f64,
}

/// Why a call or a move failed.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum SimError {
    /// Another move is running; nothing was changed.
    #[error("another move is in progress")]
    MoveInProgress,
    /// No remote-control session: call `start_session` first.
    #[error("remote control is not active: start a session first")]
    NotActive,
    /// A velocity, turn rate or duration outside the bounds.
    #[error("out of range: {0}")]
    OutOfRange(String),
    /// The move ran but covered less than 0.05 m (or turned less than 5 degrees in place).
    #[error("move not carried out: covered {distance_m:.3} m and turned {turned_deg:.1} degrees")]
    NotCarriedOut { distance_m: f64, turned_deg: f64, pose: Pose },
    /// Another sound is playing.
    #[error("a sound is already playing")]
    SoundBusy,
}

/// The reply to a move, once its duration has passed.
#[derive(Clone, Debug, PartialEq)]
pub struct MoveOutcome {
    pub seq: u64,
    pub result: Result<MoveResult, SimError>,
}

/// A move that was carried out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveResult {
    /// The pose when the move ended.
    pub pose: Pose,
    /// Path length covered, in metres (never negative, also when driving backwards).
    pub distance_m: f64,
    /// Signed turn in degrees, positive to the left.
    pub turned_deg: f64,
}

#[derive(Clone, Debug)]
struct Running {
    seq: u64,
    velocity: f64,
    omega: f64,
    /// When motion starts (after the re-entry delay, if any).
    motion_start: Duration,
    duration: Duration,
    /// How much of `duration` has been integrated.
    integrated: Duration,
    distance: f64,
    turned: f64,
}

/// The simulated robot. Time is whatever monotonic `now` the caller passes.
#[derive(Clone, Debug)]
pub struct SimRobot {
    world: World,
    bounds: Bounds,
    pose: Pose,
    /// `Some(last)` while a remote-control session is open: `last` is when it last saw activity
    /// (the session's start or the end of the last move), for the 30 s drop.
    session: Option<Duration>,
    running: Option<Running>,
    sound_until: Option<Duration>,
}

impl SimRobot {
    /// A robot at (1.0, 1.0) facing +x, with no session.
    #[must_use]
    pub fn new(world: World, bounds: Bounds) -> Self {
        SimRobot { world, bounds, pose: START, session: None, running: None, sound_until: None }
    }

    /// Opens (or refreshes) the remote-control session. Refused while a move runs.
    pub fn start_session(&mut self, now: Duration) -> Result<(), SimError> {
        if self.running.is_some() {
            return Err(SimError::MoveInProgress);
        }
        self.session = Some(now);
        Ok(())
    }

    /// Closes the remote-control session. A running move cannot be preempted: it finishes.
    pub fn end_session(&mut self) {
        self.session = None;
    }

    /// Starts a move of `velocity` m/s and `omega` rad/s for `duration_ms`. Its reply comes from
    /// [`advance`](Self::advance) once the duration (plus the 2 s re-entry delay after 30 s without
    /// a move) has passed.
    pub fn begin_move(&mut self, now: Duration, velocity: f64, omega: f64, duration_ms: u32, seq: u64) -> Result<(), SimError> {
        if self.running.is_some() {
            return Err(SimError::MoveInProgress);
        }
        let Some(last) = self.session else {
            return Err(SimError::NotActive);
        };
        self.check_bounds(velocity, omega, duration_ms)?;
        let delay = if now.saturating_sub(last) >= IDLE_DROP { REENTRY } else { Duration::ZERO };
        self.running = Some(Running {
            seq,
            velocity,
            omega,
            motion_start: now.saturating_add(delay),
            duration: Duration::from_millis(u64::from(duration_ms)),
            integrated: Duration::ZERO,
            distance: 0.0,
            turned: 0.0,
        });
        Ok(())
    }

    /// Integrates the running move up to `now` in 10 ms steps and returns its outcome once, when
    /// its duration has passed. The result does not depend on how often this is called.
    pub fn advance(&mut self, now: Duration) -> Option<MoveOutcome> {
        let mut run = self.running.take()?;
        let target = now.saturating_sub(run.motion_start).min(run.duration);
        loop {
            let dt = run.duration.saturating_sub(run.integrated).min(STEP);
            if dt.is_zero() || run.integrated.saturating_add(dt) > target {
                break;
            }
            self.step(&mut run, dt.as_secs_f64());
            run.integrated = run.integrated.saturating_add(dt);
        }
        if run.integrated < run.duration {
            self.running = Some(run);
            return None;
        }
        if let Some(last) = self.session.as_mut() {
            *last = run.motion_start.saturating_add(run.duration);
        }
        let turned_deg = run.turned.to_degrees();
        let carried_out =
            if run.velocity.abs() > 0.0 { run.distance + EPS >= MIN_DISTANCE_M } else { turned_deg.abs() + EPS >= MIN_TURN_DEG };
        let result = if carried_out {
            Ok(MoveResult { pose: self.pose, distance_m: run.distance, turned_deg })
        } else {
            Err(SimError::NotCarriedOut { distance_m: run.distance, turned_deg, pose: self.pose })
        };
        Some(MoveOutcome { seq: run.seq, result })
    }

    /// The robot's pose now (as of the last [`advance`](Self::advance)).
    #[must_use]
    pub fn pose(&self) -> Pose {
        self.pose
    }

    /// Whether a move is running (including its re-entry delay).
    #[must_use]
    pub fn moving(&self) -> bool {
        self.running.is_some()
    }

    /// The `seq` of the running move.
    #[must_use]
    pub fn running_seq(&self) -> Option<u64> {
        self.running.as_ref().map(|r| r.seq)
    }

    /// Starts a sound of length `len`. Refused while another plays.
    pub fn begin_sound(&mut self, now: Duration, len: Duration) -> Result<(), SimError> {
        if self.sound_playing(now) {
            return Err(SimError::SoundBusy);
        }
        self.sound_until = Some(now.saturating_add(len));
        Ok(())
    }

    /// Whether a sound is playing at `now`.
    #[must_use]
    pub fn sound_playing(&self, now: Duration) -> bool {
        self.sound_until.is_some_and(|until| now < until)
    }

    /// Draws what the robot's camera sees into `out` as RGBA8 (resized to `width * height * 4`
    /// bytes): a first-person view with a 70 degree horizontal field of view.
    pub fn render(&self, width: u32, height: u32, out: &mut Vec<u8>) {
        crate::render::render(&self.world, self.pose, width, height, out);
    }

    /// The room the robot is in.
    #[must_use]
    pub fn world(&self) -> &World {
        &self.world
    }

    /// The limits moves must respect.
    #[must_use]
    pub fn bounds(&self) -> Bounds {
        self.bounds
    }

    fn check_bounds(&self, velocity: f64, omega: f64, duration_ms: u32) -> Result<(), SimError> {
        let b = &self.bounds;
        if !(velocity.is_finite() && (b.min_velocity..=b.max_velocity).contains(&velocity)) {
            return Err(SimError::OutOfRange(format!("velocity {velocity} m/s is outside {}..={}", b.min_velocity, b.max_velocity)));
        }
        if !(omega.is_finite() && (b.min_omega..=b.max_omega).contains(&omega)) {
            return Err(SimError::OutOfRange(format!("omega {omega} rad/s is outside {}..={}", b.min_omega, b.max_omega)));
        }
        if !(b.min_duration_ms..=b.max_duration_ms).contains(&duration_ms) {
            return Err(SimError::OutOfRange(format!(
                "duration_ms {duration_ms} is outside {}..={}",
                b.min_duration_ms, b.max_duration_ms
            )));
        }
        if b.duration_increment_ms != 0 && !duration_ms.is_multiple_of(b.duration_increment_ms) {
            return Err(SimError::OutOfRange(format!("duration_ms {duration_ms} is not a multiple of {}", b.duration_increment_ms)));
        }
        Ok(())
    }

    /// One integration step of `dt` seconds. A step into an obstacle leaves the position where it
    /// is; the heading still turns.
    fn step(&mut self, run: &mut Running, dt: f64) {
        let turn = run.omega * dt;
        if run.velocity.abs() > 0.0 {
            let mid = self.pose.heading + turn / 2.0;
            let travel = run.velocity * dt;
            let (nx, ny) = (self.pose.x + travel * mid.cos(), self.pose.y + travel * mid.sin());
            if self.world.is_free(nx, ny, ROBOT_RADIUS) {
                self.pose.x = nx;
                self.pose.y = ny;
                run.distance += travel.abs();
            }
        }
        self.pose.heading = normalize(self.pose.heading + turn);
        run.turned += turn;
    }
}

/// Wraps an angle into `(-PI, PI]`.
fn normalize(angle: f64) -> f64 {
    let a = angle.rem_euclid(TAU);
    if a > PI { a - TAU } else { a }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ms(n: u64) -> Duration {
        Duration::from_millis(n)
    }

    fn secs(n: u64) -> Duration {
        Duration::from_secs(n)
    }

    fn active() -> SimRobot {
        let mut r = SimRobot::new(World::demo(), Bounds::default());
        assert_eq!(r.start_session(Duration::ZERO), Ok(()));
        r
    }

    fn finish(r: &mut SimRobot, now: Duration) -> MoveOutcome {
        match r.advance(now) {
            Some(o) => o,
            None => unreachable!("the move should have finished by {now:?}"),
        }
    }

    fn done(o: &MoveOutcome) -> MoveResult {
        match &o.result {
            Ok(r) => *r,
            Err(e) => unreachable!("move failed: {e}"),
        }
    }

    #[test]
    fn starts_at_one_one_facing_east() {
        let r = SimRobot::new(World::demo(), Bounds::default());
        assert_eq!(r.pose(), Pose { x: 1.0, y: 1.0, heading: 0.0 });
        assert!(!r.moving());
        assert_eq!(r.running_seq(), None);
    }

    #[test]
    fn default_bounds_match_the_roborock() {
        let b = Bounds::default();
        assert_eq!((b.min_velocity, b.max_velocity, b.min_omega, b.max_omega), (-0.3, 0.3, -1.57, 1.57));
        assert_eq!((b.min_duration_ms, b.max_duration_ms, b.duration_increment_ms), (100, 10_000, 100));
    }

    #[test]
    fn forward_0_2_for_5000ms_covers_about_1m() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 5000, 7), Ok(()));
        assert!(r.moving());
        assert_eq!(r.running_seq(), Some(7));
        assert_eq!(r.advance(ms(4990)), None);
        let o = finish(&mut r, ms(5000));
        assert_eq!(o.seq, 7);
        let m = done(&o);
        assert!((m.distance_m - 1.0).abs() < 0.02, "covered {}", m.distance_m);
        assert!((m.pose.x - 2.0).abs() < 0.02 && (m.pose.y - 1.0).abs() < 1e-9, "{:?}", m.pose);
        assert!(m.turned_deg.abs() < 1e-9);
        assert!(!r.moving());
        assert_eq!(r.advance(ms(6000)), None, "the outcome comes once");
    }

    #[test]
    fn omega_0_785_for_2000ms_turns_about_90_degrees() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.0, 0.785, 2000, 1), Ok(()));
        let m = done(&finish(&mut r, secs(2)));
        assert!((m.turned_deg - 90.0).abs() < 1.0, "turned {}", m.turned_deg);
        assert!((m.pose.heading - PI / 2.0).abs() < 0.02);
        assert_eq!((m.pose.x, m.pose.y), (1.0, 1.0), "a turn in place stays put");
        assert!(m.distance_m.abs() < 1e-12);
    }

    #[test]
    fn right_turn_is_negative_and_backwards_distance_is_positive() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.0, -0.785, 1000, 1), Ok(()));
        let m = done(&finish(&mut r, secs(1)));
        assert!((m.turned_deg + 45.0).abs() < 1.0, "turned {}", m.turned_deg);
        assert!(m.pose.heading < 0.0);

        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, -0.2, 0.0, 2000, 2), Ok(()));
        let m = done(&finish(&mut r, secs(2)));
        assert!((m.distance_m - 0.4).abs() < 0.01, "covered {}", m.distance_m);
        assert!((m.pose.x - 0.6).abs() < 0.01, "{:?}", m.pose);
    }

    #[test]
    fn result_does_not_depend_on_how_often_advance_is_called() {
        let run = |steps: &[u64]| {
            let mut r = active();
            assert_eq!(r.begin_move(Duration::ZERO, 0.3, 0.5, 3000, 1), Ok(()));
            let mut out = None;
            for &t in steps {
                if let Some(o) = r.advance(ms(t)) {
                    out = Some(o);
                }
            }
            out
        };
        let once = run(&[3000]);
        let often = run(&[1, 7, 333, 334, 1000, 1999, 2005, 2999, 3000]);
        assert!(once.is_some());
        assert_eq!(once, often);
    }

    #[test]
    fn move_in_progress_leaves_the_running_move_untouched() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 1), Ok(()));
        assert_eq!(r.advance(ms(500)), None);
        assert_eq!(r.begin_move(ms(500), -0.3, 1.0, 5000, 2), Err(SimError::MoveInProgress));
        assert_eq!(r.start_session(ms(500)), Err(SimError::MoveInProgress));
        assert_eq!(r.running_seq(), Some(1));
        let o = finish(&mut r, ms(1000));
        assert_eq!(o.seq, 1);
        let m = done(&o);
        assert!((m.distance_m - 0.2).abs() < 0.01 && m.turned_deg.abs() < 1e-9, "{m:?}");
        assert_eq!(r.advance(secs(10)), None, "no second move was queued");
    }

    #[test]
    fn out_of_range_moves_are_refused() {
        let mut r = active();
        let refused = |r: &mut SimRobot, v: f64, w: f64, d: u32| match r.begin_move(Duration::ZERO, v, w, d, 1) {
            Err(SimError::OutOfRange(msg)) => msg,
            other => unreachable!("expected OutOfRange for ({v}, {w}, {d}), got {other:?}"),
        };
        assert!(refused(&mut r, 0.2, 0.0, 150).contains("multiple of 100"));
        assert!(refused(&mut r, 0.5, 0.0, 1000).contains("velocity"));
        assert!(refused(&mut r, -0.31, 0.0, 1000).contains("velocity"));
        assert!(refused(&mut r, 0.0, 2.0, 1000).contains("omega"));
        assert!(refused(&mut r, f64::NAN, 0.0, 1000).contains("velocity"));
        assert!(refused(&mut r, 0.1, 0.0, 0).contains("outside"));
        assert!(refused(&mut r, 0.1, 0.0, 10_100).contains("outside"));
        assert!(!r.moving(), "nothing started");
        assert_eq!(r.begin_move(Duration::ZERO, 0.3, -1.57, 10_000, 1), Ok(()), "the bounds are inclusive");
    }

    #[test]
    fn moves_need_an_active_session() {
        let mut r = SimRobot::new(World::demo(), Bounds::default());
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 1), Err(SimError::NotActive));
        assert_eq!(r.start_session(Duration::ZERO), Ok(()));
        r.end_session();
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 1), Err(SimError::NotActive));
        assert!(!r.moving());
    }

    #[test]
    fn ending_the_session_does_not_preempt_a_move() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 1), Ok(()));
        r.end_session();
        assert!(r.moving());
        let m = done(&finish(&mut r, secs(1)));
        assert!((m.distance_m - 0.2).abs() < 0.01);
        assert_eq!(r.begin_move(secs(1), 0.2, 0.0, 1000, 2), Err(SimError::NotActive));
    }

    #[test]
    fn driving_into_a_wall_from_close_is_not_carried_out() {
        let mut r = active();
        r.pose = Pose { x: 0.2, y: 3.0, heading: PI };
        assert_eq!(r.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 3), Ok(()));
        let o = finish(&mut r, secs(1));
        assert_eq!(o.seq, 3);
        match o.result {
            Err(SimError::NotCarriedOut { distance_m, turned_deg, pose }) => {
                assert!((distance_m - 0.03).abs() < 0.003, "covered {distance_m}");
                assert!(turned_deg.abs() < 1e-9);
                assert!(pose.x >= ROBOT_RADIUS && pose.x < ROBOT_RADIUS + 0.003, "{pose:?}");
                assert_eq!(pose, r.pose());
            }
            other => unreachable!("expected NotCarriedOut, got {other:?}"),
        }
    }

    #[test]
    fn driving_into_a_wall_from_afar_stops_at_the_wall() {
        let mut r = active();
        r.pose = Pose { x: 0.5, y: 3.0, heading: PI };
        assert_eq!(r.begin_move(Duration::ZERO, 0.3, 0.0, 3000, 1), Ok(()));
        let m = done(&finish(&mut r, secs(3)));
        assert!((m.distance_m - 0.33).abs() < 0.005, "covered {}", m.distance_m);
        assert!(m.pose.x >= ROBOT_RADIUS && m.pose.x < ROBOT_RADIUS + 0.005, "{:?}", m.pose);
    }

    #[test]
    fn a_tiny_turn_is_not_carried_out() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.0, 0.05, 1000, 1), Ok(()));
        match finish(&mut r, secs(1)).result {
            Err(SimError::NotCarriedOut { distance_m, turned_deg, .. }) => {
                assert!(distance_m.abs() < 1e-12);
                assert!((turned_deg - 0.05_f64.to_degrees()).abs() < 0.01, "turned {turned_deg}");
            }
            other => unreachable!("expected NotCarriedOut, got {other:?}"),
        }
    }

    #[test]
    fn a_short_drive_is_not_carried_out() {
        let mut r = active();
        assert_eq!(r.begin_move(Duration::ZERO, 0.04, 0.0, 1000, 1), Ok(()));
        assert!(matches!(finish(&mut r, secs(1)).result, Err(SimError::NotCarriedOut { .. })));
        assert_eq!(r.begin_move(secs(1), 0.05, 0.0, 1000, 2), Ok(()));
        assert!(finish(&mut r, secs(2)).result.is_ok(), "exactly 0.05 m is enough");
    }

    #[test]
    fn re_entry_adds_2s_after_30s_idle() {
        let mut r = active();
        // 31 s after the session started: remote control was dropped.
        assert_eq!(r.begin_move(secs(31), 0.2, 0.0, 1000, 1), Ok(()));
        assert_eq!(r.advance(ms(32_990)), None);
        assert_eq!(r.pose(), Pose { x: 1.0, y: 1.0, heading: 0.0 }, "no motion during re-entry");
        assert_eq!(r.advance(ms(33_990)), None);
        let m = done(&finish(&mut r, secs(34)));
        assert!((m.distance_m - 0.2).abs() < 0.01);

        // 29 s after the last move ended: still in remote control, no delay.
        assert_eq!(r.begin_move(secs(63), 0.2, 0.0, 1000, 2), Ok(()));
        assert_eq!(finish(&mut r, secs(64)).seq, 2);

        // 30 s after the last move ended: dropped again.
        assert_eq!(r.begin_move(secs(94), 0.2, 0.0, 1000, 3), Ok(()));
        assert_eq!(r.advance(secs(95)), None);
        assert_eq!(finish(&mut r, secs(97)).seq, 3);
    }

    #[test]
    fn a_fresh_session_has_no_re_entry_delay() {
        let mut r = SimRobot::new(World::demo(), Bounds::default());
        assert_eq!(r.start_session(secs(100)), Ok(()));
        assert_eq!(r.begin_move(secs(100), 0.2, 0.0, 1000, 1), Ok(()));
        assert_eq!(finish(&mut r, secs(101)).seq, 1);
    }

    #[test]
    fn a_sound_while_another_plays_is_busy() {
        let mut r = SimRobot::new(World::demo(), Bounds::default());
        assert!(!r.sound_playing(Duration::ZERO));
        assert_eq!(r.begin_sound(Duration::ZERO, secs(1)), Ok(()));
        assert!(r.sound_playing(ms(500)));
        assert_eq!(r.begin_sound(ms(500), secs(1)), Err(SimError::SoundBusy));
        assert!(!r.sound_playing(ms(1000)), "the first sound ends on time");
        assert_eq!(r.begin_sound(ms(1000), secs(1)), Ok(()));
    }

    #[test]
    fn errors_read_well() {
        assert_eq!(SimError::MoveInProgress.to_string(), "another move is in progress");
        let e = SimError::NotCarriedOut { distance_m: 0.012, turned_deg: -1.26, pose: Pose::default() };
        assert_eq!(e.to_string(), "move not carried out: covered 0.012 m and turned -1.3 degrees");
    }

    #[test]
    fn normalize_wraps_into_minus_pi_to_pi() {
        assert!((normalize(3.0 * PI / 2.0) + PI / 2.0).abs() < 1e-12);
        assert!((normalize(-3.0 * PI / 2.0) - PI / 2.0).abs() < 1e-12);
        assert!((normalize(PI) - PI).abs() < 1e-12);
    }
}
