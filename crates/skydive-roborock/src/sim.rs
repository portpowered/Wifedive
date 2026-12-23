//! [`LocalSim`]: the simulated robot run in real time on its own thread, as a [`Robot`],
//! [`Camera`] and [`Speaker`].

use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use skydive_sim::{Bounds, MoveOutcome, Pose, SimError, SimOptions, SimRobot, World};

use crate::robot::{Camera, CameraFrame, MoveCmd, Moved, Robot, RobotError, Speaker};
use crate::sounds::SAMPLE_RATE;

/// How often the simulation advances.
const TICK: Duration = Duration::from_millis(10);
/// Camera frames per second.
const FPS: u32 = 15;
/// Camera picture size.
pub const CAMERA_WIDTH: u32 = 640;
pub const CAMERA_HEIGHT: u32 = 360;

struct State {
    robot: SimRobot,
    /// The moves a `move_and_wait` waits for: only their replies are kept.
    waiting: Vec<u64>,
    /// Replies not yet collected by their `move_and_wait`.
    outcomes: Vec<MoveOutcome>,
    frame: Option<CameraFrame>,
    stopped: bool,
}

struct Shared {
    state: Mutex<State>,
    changed: Condvar,
    epoch: Instant,
}

impl Shared {
    fn lock(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn now(&self) -> Duration {
        self.epoch.elapsed()
    }
}

/// The simulated robot vacuum in its room, advanced every 10 ms of real time by a thread named
/// `skydive-sim`, which also renders the camera at 15 fps at 640x360.
pub struct LocalSim {
    shared: Arc<Shared>,
    thread: Mutex<Option<JoinHandle<()>>>,
}

impl LocalSim {
    /// Starts the simulation of `world` with a robot that takes moves within `bounds`.
    #[must_use]
    pub fn start(world: World, bounds: Bounds) -> Arc<LocalSim> {
        LocalSim::start_with(world, bounds, SimOptions::default())
    }

    /// [`start`](Self::start) with the simulated robot's `options`.
    #[must_use]
    pub fn start_with(world: World, bounds: Bounds, options: SimOptions) -> Arc<LocalSim> {
        let robot = SimRobot::with_options(world, bounds, options);
        let shared = Arc::new(Shared {
            state: Mutex::new(State { robot, waiting: Vec::new(), outcomes: Vec::new(), frame: None, stopped: false }),
            changed: Condvar::new(),
            epoch: Instant::now(),
        });
        let for_thread = Arc::clone(&shared);
        let thread = match std::thread::Builder::new().name("skydive-sim".into()).spawn(move || run(&for_thread)) {
            Ok(handle) => Some(handle),
            Err(e) => {
                tracing::error!(error = %e, "could not start the simulator thread");
                shared.lock().stopped = true;
                None
            }
        };
        Arc::new(LocalSim { shared, thread: Mutex::new(thread) })
    }

    /// The robot's pose now.
    #[must_use]
    pub fn pose(&self) -> Pose {
        self.shared.lock().robot.pose()
    }

    /// Whether a move is running.
    #[must_use]
    pub fn moving(&self) -> bool {
        self.shared.lock().robot.moving()
    }

    /// Whether a sound is playing.
    #[must_use]
    pub fn sound_playing(&self) -> bool {
        let now = self.shared.now();
        self.shared.lock().robot.sound_playing(now)
    }

    /// Whether the robot is driving home.
    #[must_use]
    pub fn going_home(&self) -> bool {
        self.shared.lock().robot.going_home()
    }

    /// Stops the simulation thread and waits for it. A move still waiting for its reply fails with
    /// [`RobotError::OutcomeUnknown`]; later calls fail with [`RobotError::Unavailable`].
    pub fn shutdown(&self) {
        self.shared.lock().stopped = true;
        self.shared.changed.notify_all();
        let thread = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take();
        if let Some(handle) = thread
            && handle.join().is_err()
        {
            tracing::error!("the simulator thread panicked");
        }
    }

    /// The state, or `Unavailable` once stopped.
    fn running(&self) -> Result<MutexGuard<'_, State>, RobotError> {
        let state = self.shared.lock();
        if state.stopped { Err(stopped()) } else { Ok(state) }
    }
}

impl Drop for LocalSim {
    fn drop(&mut self) {
        self.shutdown();
    }
}

impl Robot for LocalSim {
    fn bounds(&self) -> Bounds {
        self.shared.lock().robot.bounds()
    }

    fn start_session(&self) -> Result<(), RobotError> {
        let now = self.shared.now();
        self.running()?.robot.start_session(now).map_err(from_sim)
    }

    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError> {
        let now = self.shared.now();
        let mut state = self.running()?;
        state.robot.begin_move(now, m.velocity, m.omega, m.duration_ms, seq).map_err(from_sim)?;
        state.waiting.push(seq);
        loop {
            if let Some(i) = state.outcomes.iter().position(|o| o.seq == seq) {
                let outcome = state.outcomes.swap_remove(i);
                state.waiting.retain(|&s| s != seq);
                return outcome
                    .result
                    .map(|r| Moved { seq, distance_m: r.distance_m, turned_deg: r.turned_deg, tilted_deg: 0.0, pose: Some(r.pose) })
                    .map_err(from_sim);
            }
            if state.stopped {
                state.waiting.retain(|&s| s != seq);
                return Err(RobotError::OutcomeUnknown("the simulator stopped during the move".into()));
            }
            state = self.shared.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError> {
        let now = self.shared.now();
        self.running()?.robot.begin_move(now, m.velocity, m.omega, m.duration_ms, seq).map_err(from_sim)
    }

    fn stop(&self) -> Result<(), RobotError> {
        let now = self.shared.now();
        self.running()?.robot.stop(now);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn go_home(&self) -> Result<(), RobotError> {
        let now = self.shared.now();
        self.running()?.robot.go_home(now);
        self.shared.changed.notify_all();
        Ok(())
    }

    fn docked(&self) -> Result<Option<bool>, RobotError> {
        Ok(Some(self.running()?.robot.docked()))
    }

    fn end_session(&self) -> Result<(), RobotError> {
        self.running()?.robot.end_session();
        Ok(())
    }
}

impl Camera for LocalSim {
    fn latest(&self) -> Option<CameraFrame> {
        self.shared.lock().frame.clone()
    }
}

impl Speaker for LocalSim {
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError> {
        let samples = u64::try_from(pcm.len()).unwrap_or(u64::MAX);
        let len = Duration::from_micros(samples.saturating_mul(1_000_000) / u64::from(SAMPLE_RATE));
        let now = self.shared.now();
        self.running()?.robot.begin_sound(now, len).map_err(from_sim)
    }
}

fn stopped() -> RobotError {
    RobotError::Unavailable("the simulator is stopped".into())
}

fn from_sim(e: SimError) -> RobotError {
    match e {
        SimError::NotActive => RobotError::NotActive,
        SimError::OutOfRange(why) => RobotError::OutOfRange(why),
        e @ SimError::NotCarriedOut { .. } => RobotError::NotCarriedOut(e.to_string()),
        SimError::SoundBusy => RobotError::SoundBusy,
    }
}

/// The simulation thread: advance every tick, render every 1/15 s, until stopped.
fn run(shared: &Shared) {
    let frame_every = Duration::from_secs(1) / FPS;
    let mut next_frame = Duration::ZERO;
    let mut next_tick = Duration::ZERO;
    let mut pixels = Vec::new();
    loop {
        let snapshot = {
            let mut state = shared.lock();
            if state.stopped {
                return;
            }
            let now = shared.now();
            let mut answered = false;
            while let Some(outcome) = state.robot.advance(now) {
                // Only a `move_and_wait` collects a reply; a `send_move` was answered on accept.
                if state.waiting.contains(&outcome.seq) {
                    state.outcomes.push(outcome);
                    answered = true;
                }
            }
            if answered {
                shared.changed.notify_all();
            }
            (now >= next_frame).then(|| state.robot.clone())
        };
        if let Some(robot) = snapshot {
            let captured = Instant::now();
            robot.render(CAMERA_WIDTH, CAMERA_HEIGHT, &mut pixels);
            let frame = CameraFrame { rgba: Arc::new(pixels.clone()), width: CAMERA_WIDTH, height: CAMERA_HEIGHT, captured };
            shared.lock().frame = Some(frame);
            next_frame += frame_every;
            let now = shared.now();
            if next_frame < now {
                next_frame = now; // rendering fell behind: skip frames rather than burst
            }
        }
        next_tick += TICK;
        let state = shared.lock();
        let wait = next_tick.saturating_sub(shared.now());
        if state.stopped {
            return;
        }
        if !wait.is_zero() {
            // Woken early only by `stop` (or a reply notification); the loop re-checks either way.
            drop(shared.changed.wait_timeout(state, wait).unwrap_or_else(PoisonError::into_inner));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEADLINE: Duration = Duration::from_secs(20);

    fn until(what: &str, f: impl Fn() -> bool) {
        let deadline = Instant::now() + DEADLINE;
        while !f() {
            assert!(Instant::now() < deadline, "timed out waiting for {what}");
            std::thread::yield_now();
        }
    }

    fn sim() -> Arc<LocalSim> {
        LocalSim::start(World::demo(), Bounds::default())
    }

    #[test]
    fn a_move_blocks_until_its_reply_and_moves_the_robot() {
        let sim = sim();
        assert_eq!(sim.start_session(), Ok(()));
        let started = Instant::now();
        let moved = sim.move_and_wait(1, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 500 });
        assert!(started.elapsed() >= Duration::from_millis(500), "returned after {:?}", started.elapsed());
        let moved = match moved {
            Ok(m) => m,
            Err(e) => unreachable!("move failed: {e}"),
        };
        assert_eq!(moved.seq, 1);
        assert!((moved.distance_m - 0.15).abs() < 0.01, "{moved:?}");
        let pose = sim.pose();
        assert!((pose.x - 1.15).abs() < 0.01, "{pose:?}");
        assert_eq!(moved.pose, Some(pose));
        assert!(!sim.moving());
        sim.shutdown();
    }

    #[test]
    fn a_move_during_another_takes_over_and_the_first_reply_comes_cut_short() {
        let sim = sim();
        assert_eq!(sim.start_session(), Ok(()));
        let first = {
            let sim = Arc::clone(&sim);
            std::thread::spawn(move || sim.move_and_wait(1, MoveCmd { velocity: 0.0, omega: 0.785, duration_ms: 3000 }))
        };
        until("the first move to turn", || sim.pose().heading > 0.1);
        let second = sim.move_and_wait(2, MoveCmd { velocity: 0.3, omega: 0.0, duration_ms: 500 });
        assert!(second.as_ref().is_ok_and(|m| m.seq == 2 && (m.distance_m - 0.15).abs() < 0.01), "{second:?}");
        let first = first.join().ok().and_then(Result::ok);
        assert!(first.is_some_and(|m| m.seq == 1 && m.turned_deg > 5.0 && m.turned_deg < 120.0), "{first:?}");
    }

    #[test]
    fn errors_map_from_the_simulator() {
        let sim = sim();
        let cmd = MoveCmd { velocity: 0.1, omega: 0.0, duration_ms: 1000 };
        assert_eq!(sim.move_and_wait(1, cmd), Err(RobotError::NotActive));
        assert_eq!(sim.start_session(), Ok(()));
        assert!(matches!(sim.move_and_wait(1, MoveCmd { duration_ms: 150, ..cmd }), Err(RobotError::OutOfRange(_))));
        let tiny = sim.move_and_wait(2, MoveCmd { velocity: 0.0, omega: 0.05, duration_ms: 100 });
        assert!(matches!(tiny, Err(RobotError::NotCarriedOut(ref why)) if why.contains("not carried out")), "{tiny:?}");
        assert_eq!(sim.end_session(), Ok(()));
        assert_eq!(sim.move_and_wait(3, cmd), Err(RobotError::NotActive));
    }

    #[test]
    fn the_camera_renders_640x360_and_keeps_coming() {
        let sim = sim();
        until("a first frame", || sim.latest().is_some());
        let first = sim.latest();
        let Some(first) = first else { unreachable!("checked above") };
        assert_eq!((first.width, first.height), (CAMERA_WIDTH, CAMERA_HEIGHT));
        assert_eq!(first.rgba.len(), 640 * 360 * 4);
        assert!(first.is_complete());
        until("a later frame", || sim.latest().is_some_and(|f| f.captured > first.captured));
    }

    #[test]
    fn a_sound_while_another_plays_is_busy() {
        let sim = sim();
        let long = vec![0_i16; SAMPLE_RATE as usize * 5];
        assert_eq!(sim.play(&long), Ok(()));
        assert!(sim.sound_playing());
        assert_eq!(sim.play(&long), Err(RobotError::SoundBusy));
        let sim2 = LocalSim::start(World::demo(), Bounds::default());
        let short = vec![0_i16; SAMPLE_RATE as usize / 20];
        assert_eq!(sim2.play(&short), Ok(()));
        until("the 50 ms sound to end", || !sim2.sound_playing());
        assert_eq!(sim2.play(&short), Ok(()));
    }

    #[test]
    fn stop_during_a_move_gives_outcome_unknown_and_later_calls_unavailable() {
        let sim = sim();
        assert_eq!(sim.start_session(), Ok(()));
        let waiter = {
            let sim = Arc::clone(&sim);
            std::thread::spawn(move || sim.move_and_wait(1, MoveCmd { velocity: 0.0, omega: 0.5, duration_ms: 10_000 }))
        };
        until("the move to start", || sim.moving());
        sim.shutdown();
        let result = waiter.join().ok();
        assert!(matches!(result, Some(Err(RobotError::OutcomeUnknown(_)))), "{result:?}");
        assert!(matches!(sim.start_session(), Err(RobotError::Unavailable(_))));
        assert!(matches!(sim.play(&[0; 10]), Err(RobotError::Unavailable(_))));
        sim.shutdown(); // twice is fine
    }
}
