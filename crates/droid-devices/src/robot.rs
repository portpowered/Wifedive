//! The robot interface both robots implement: moves, the camera and the speaker; and the
//! stationary run's stand-ins ([`StationaryRobot`], [`SilentSpeaker`]), which refuse every move
//! and sound so a camera-only run never drives the robot or makes a sound.

use std::sync::{Arc, mpsc};
use std::time::{Duration, Instant};

use skydive_sim::{Bounds, Pose};

use crate::pantilt::Direction;

/// What the model is told first in a stationary run.
pub const STATIONARY_GUIDE: &str = "This run is stationary: the robot stays where it is, and every move and sound is refused. Look through the camera and say what you see. ";

/// One move: drive at `velocity` m/s (negative is backwards) while turning at `omega` rad/s
/// (positive is left) for `duration_ms`.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MoveCmd {
    pub velocity: f64,
    pub omega: f64,
    pub duration_ms: u32,
}

/// A move the robot carried out.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Moved {
    /// The `seq` the move was sent with.
    pub seq: u64,
    /// Path length covered, in metres (never negative).
    pub distance_m: f64,
    /// Signed turn in degrees, positive to the left.
    pub turned_deg: f64,
    /// Signed tilt in degrees, positive up (a pan-tilt camera; 0 for a robot).
    pub tilted_deg: f64,
    /// Where the robot ended up, when the robot reports it.
    pub pose: Option<Pose>,
}

/// Why a robot call failed.
#[derive(Clone, Debug, PartialEq, thiserror::Error)]
pub enum RobotError {
    /// Another move is running; nothing was changed and no move was queued.
    #[error("another move is in progress")]
    MoveInProgress,
    /// No remote-control session: start one first.
    #[error("remote control is not active")]
    NotActive,
    /// A velocity, turn rate or duration outside the robot's bounds.
    #[error("out of range: {0}")]
    OutOfRange(String),
    /// The move ran but did not get far enough (blocked, or too small a turn).
    #[error("move not carried out: {0}")]
    NotCarriedOut(String),
    /// Another sound is playing.
    #[error("a sound is already playing")]
    SoundBusy,
    /// The robot cannot be reached; nothing was sent.
    #[error("robot unavailable: {0}")]
    Unavailable(String),
    /// No usable sign-in for the robot's service (no link, or an injected token that expired or
    /// was refused); nothing was sent, and no retry fixes it.
    #[error("not signed in: {0}")]
    NotSignedIn(String),
    /// The robot's service no longer accepts this computer's link; nothing was sent. Link again.
    #[error("link revoked: {0}")]
    LinkRevoked(String),
    /// The call may have reached the robot, but its reply was lost: whether it acted is unknown.
    #[error("outcome unknown: {0}")]
    OutcomeUnknown(String),
    /// Refused before any motion: it would run past the time the request has left (a batch too
    /// long for it).
    #[error("out of time: {0}")]
    OutOfTime(String),
    /// A stationary run (`--stationary`): the camera only. Refused here, nothing was sent.
    #[error("stationary run: moves and sounds are off")]
    Stationary,
}

/// How much one `move-batch` may carry, as the route reports it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BatchLimits {
    /// The most moves in one batch.
    pub max_moves: u32,
    /// The longest one batch may run, in milliseconds.
    pub max_ms: u32,
}

/// A robot under remote control. Calls block until the robot answers.
///
/// The robot's own rules (spec 3.1): a move is answered once it is accepted, a newer move takes
/// over a running one, and stopping halts at once, even mid-move.
pub trait Robot: Send + Sync {
    /// The limits a move must respect.
    fn bounds(&self) -> Bounds;
    /// The limits a drive button's step is fitted to: [`bounds`](Robot::bounds), or narrower where
    /// the robot drives some durations better (a held button chains steps on their replies).
    fn step_bounds(&self) -> Bounds {
        self.bounds()
    }
    /// Opens (or refreshes) the remote-control session.
    fn start_session(&self) -> Result<(), RobotError>;
    /// Sends one move and waits until it is done (the drive buttons' one-step-at-a-time). A move
    /// while another of these runs may fail with [`RobotError::MoveInProgress`] at once.
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError>;
    /// Sends one move and returns once the robot accepts it. A newer move takes over a running one,
    /// so the caller times a chain of moves itself.
    fn send_move(&self, seq: u64, m: MoveCmd) -> Result<(), RobotError>;
    /// Halts at once, even mid-move, without waiting for a running move's reply. The robot stays in
    /// remote control, so the next move drives again.
    fn stop(&self) -> Result<(), RobotError>;
    /// Halts, leaves remote control and drives back to the dock. The next move needs
    /// [`start_session`](Robot::start_session) first.
    fn go_home(&self) -> Result<(), RobotError>;
    /// Whether the robot is on its dock, when it says (`None` when it does not).
    fn docked(&self) -> Result<Option<bool>, RobotError> {
        Ok(None)
    }
    /// What [`send_batch`](Robot::send_batch) takes, when the robot runs a list of moves back to
    /// back; `None` when it does not.
    fn batch_limits(&self) -> Option<BatchLimits> {
        None
    }
    /// Sends `moves` to be run back to back (within [`batch_limits`](Robot::batch_limits)). It
    /// takes over a running move or batch, and is answered after it has run (about its total
    /// duration); a stop drops the rest. A newer move or batch, or a stop, need not wait for it.
    fn send_batch(&self, seq: u64, moves: &[MoveCmd]) -> Result<(), RobotError> {
        let _ = (seq, moves);
        Err(RobotError::Unavailable("no move-batch".into()))
    }
    /// Closes the remote-control session. A running move still finishes.
    fn end_session(&self) -> Result<(), RobotError>;
    /// How long the robot may go without a move before it should get a zero move (no speed, no
    /// turn, its shortest duration) to stay in remote control; `None` when it stays without one.
    fn keep_alive(&self) -> Option<Duration> {
        None
    }
    /// Whether this is a stationary run's robot, which refuses every move
    /// ([`RobotError::Stationary`]).
    fn stationary(&self) -> bool {
        false
    }
    /// Whether this is a pan-tilt camera: it turns and tilts where it is, cannot drive, and has no
    /// dock.
    fn pan_tilts(&self) -> bool {
        false
    }
    /// Tilts a pan-tilt camera by `degrees` (positive up) and waits until it has. A robot cannot.
    ///
    /// # Errors
    /// [`RobotError::OutOfRange`] for anything that cannot tilt; otherwise as [`Robot::move_and_wait`].
    fn tilt(&self, seq: u64, degrees: f64) -> Result<Moved, RobotError> {
        let _ = (seq, degrees);
        Err(RobotError::OutOfRange("this robot cannot tilt: U and D are for a pan-tilt camera".into()))
    }
    /// Whether this can turn `way` until it is told to stop ([`start_turn`](Robot::start_turn)). Where
    /// it cannot, a held button repeats steps.
    fn turns_on(&self, way: Direction) -> bool {
        let _ = way;
        false
    }
    /// Starts turning `way` and returns once it turns. It goes on, without a pause, until
    /// [`stop_turn`](Robot::stop_turn), [`stop`](Robot::stop) or the end of its range.
    ///
    /// # Errors
    /// [`RobotError::OutOfRange`] for anything that cannot; otherwise as [`Robot::send_move`].
    fn start_turn(&self, seq: u64, way: Direction) -> Result<(), RobotError> {
        let _ = (seq, way);
        Err(RobotError::OutOfRange("this robot cannot turn until it is stopped".into()))
    }
    /// [`stop`](Robot::stop) for a turn `way` that [`start_turn`](Robot::start_turn) began: how far it
    /// went, when that is reported.
    ///
    /// # Errors
    /// As [`Robot::stop`].
    fn stop_turn(&self, seq: u64, way: Direction) -> Result<Moved, RobotError> {
        let _ = way;
        self.stop().map(|()| Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: 0.0, pose: None })
    }
    /// What the model is told about this robot before the panel guide, when it is not a robot
    /// that drives (a stationary run, a pan-tilt camera).
    fn first_note(&self) -> Option<&'static str> {
        None
    }
    /// The timeline's line for a started session.
    fn start_note(&self) -> &'static str {
        "remote control started"
    }
}

/// A stationary run's robot: the camera only. Every move, batch and go home is refused with
/// [`RobotError::Stationary`] and nothing is sent; starting, stopping and ending remote control do
/// nothing, and it needs no keep-alive.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct StationaryRobot {
    bounds: Bounds,
}

impl StationaryRobot {
    /// A robot that would take moves within `bounds` (the panel still lays out its steps), but
    /// refuses them all.
    #[must_use]
    pub fn new(bounds: Bounds) -> StationaryRobot {
        StationaryRobot { bounds }
    }
}

impl Robot for StationaryRobot {
    fn bounds(&self) -> Bounds {
        self.bounds
    }
    /// Nothing: remote control is never started.
    fn start_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn move_and_wait(&self, _seq: u64, _m: MoveCmd) -> Result<Moved, RobotError> {
        Err(RobotError::Stationary)
    }
    fn send_move(&self, _seq: u64, _m: MoveCmd) -> Result<(), RobotError> {
        Err(RobotError::Stationary)
    }
    fn send_batch(&self, _seq: u64, _moves: &[MoveCmd]) -> Result<(), RobotError> {
        Err(RobotError::Stationary)
    }
    /// Nothing to halt: the robot was never moved.
    fn stop(&self) -> Result<(), RobotError> {
        Ok(())
    }
    /// Refused: going home drives the robot.
    fn tilt(&self, _seq: u64, _degrees: f64) -> Result<Moved, RobotError> {
        Err(RobotError::Stationary)
    }
    fn go_home(&self) -> Result<(), RobotError> {
        Err(RobotError::Stationary)
    }
    /// Nothing: remote control was never started.
    fn end_session(&self) -> Result<(), RobotError> {
        Ok(())
    }
    fn stationary(&self) -> bool {
        true
    }
    fn first_note(&self) -> Option<&'static str> {
        Some(STATIONARY_GUIDE)
    }
    fn start_note(&self) -> &'static str {
        "stationary: camera only, remote control not started"
    }
}

/// Runs `halt` (a robot's `stop`) on its own thread and waits at most `limit` for its answer: the
/// last thing a process does before it exits (a second Ctrl-C). `None` when no answer came in time.
#[must_use]
pub fn stop_within(halt: impl FnOnce() -> Result<(), RobotError> + Send + 'static, limit: Duration) -> Option<Result<(), RobotError>> {
    let (tx, rx) = mpsc::channel();
    let spawned = std::thread::Builder::new().name("skydive-last-stop".into()).spawn(move || {
        let _ = tx.send(halt());
    });
    if let Err(e) = spawned {
        tracing::warn!(error = %e, "could not send the last stop");
        return None;
    }
    rx.recv_timeout(limit).ok()
}

/// One picture from the robot's camera.
#[derive(Clone, Debug)]
pub struct CameraFrame {
    /// RGBA8, `width * height * 4` bytes.
    pub rgba: Arc<Vec<u8>>,
    pub width: u32,
    pub height: u32,
    /// When the picture was taken (or received).
    pub captured: Instant,
}

impl CameraFrame {
    /// Whether `rgba` holds a whole `width * height` picture.
    #[must_use]
    pub fn is_complete(&self) -> bool {
        let need = u64::from(self.width) * u64::from(self.height) * 4;
        self.width > 0 && self.height > 0 && u64::try_from(self.rgba.len()).is_ok_and(|len| len >= need)
    }
}

/// The robot's camera: the latest picture, if any has come.
pub trait Camera: Send + Sync {
    fn latest(&self) -> Option<CameraFrame>;
}

/// Samples in one frame of a [`Line`]: 20 ms at 48 kHz.
pub const SOUND_FRAME: usize = 960;

/// The robot's speaker.
pub trait Speaker: Send + Sync {
    /// Plays 48 kHz mono PCM. [`RobotError::SoundBusy`] while another sound plays.
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError>;
    /// The speaker as a line for sound that is made while it plays, such as a held piano key; `None`
    /// for one that only takes whole sounds.
    fn line(&self) -> Option<&dyn Line> {
        None
    }
}

/// A speaker that takes sound frame by frame, at the pace it plays. A few frames ahead of time are fine: they
/// play one after the other.
pub trait Line: Send + Sync {
    /// Whether it takes a frame now.
    fn connected(&self) -> bool;
    /// Hands over one frame; `false` when it was not taken.
    fn send(&self, frame: &[i16; SOUND_FRAME]) -> bool;
    /// Frames that have gone out since the line was opened, by anybody.
    fn sent(&self) -> u64;
}

/// The device a panel drives: its moves, camera and speaker.
#[derive(Clone)]
pub struct Parts {
    pub robot: Arc<dyn Robot>,
    pub camera: Arc<dyn Camera>,
    pub speaker: Arc<dyn Speaker>,
}

/// A stationary run's speaker: every sound is refused with [`RobotError::Stationary`] and nothing
/// is sent.
#[derive(Clone, Copy, Debug, Default)]
pub struct SilentSpeaker;

impl Speaker for SilentSpeaker {
    fn play(&self, _pcm: &[i16]) -> Result<(), RobotError> {
        Err(RobotError::Stationary)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_frame_is_complete_only_with_all_its_bytes() {
        let frame =
            |w: u32, h: u32, len: usize| CameraFrame { rgba: Arc::new(vec![0; len]), width: w, height: h, captured: Instant::now() };
        assert!(frame(4, 3, 48).is_complete());
        assert!(!frame(4, 3, 47).is_complete());
        assert!(!frame(0, 3, 48).is_complete());
    }

    /// A robot whose `stop` waits until the sender of `release` is dropped.
    struct SlowStop {
        release: std::sync::Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl Robot for SlowStop {
        fn bounds(&self) -> Bounds {
            Bounds::default()
        }
        fn start_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn move_and_wait(&self, seq: u64, _m: MoveCmd) -> Result<Moved, RobotError> {
            Ok(Moved { seq, distance_m: 0.0, turned_deg: 0.0, tilted_deg: 0.0, pose: None })
        }
        fn send_move(&self, _seq: u64, _m: MoveCmd) -> Result<(), RobotError> {
            Ok(())
        }
        fn stop(&self) -> Result<(), RobotError> {
            let release = self.release.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
            let _ = release.recv_timeout(Duration::from_secs(30));
            Ok(())
        }
        fn go_home(&self) -> Result<(), RobotError> {
            Ok(())
        }
        fn end_session(&self) -> Result<(), RobotError> {
            Ok(())
        }
    }

    #[test]
    fn a_last_stop_waits_only_so_long() {
        let (release, waits) = std::sync::mpsc::channel();
        let slow = Arc::new(SlowStop { release: std::sync::Mutex::new(waits) });
        let started = Instant::now();
        let robot = Arc::clone(&slow);
        assert!(stop_within(move || robot.stop(), Duration::from_millis(100)).is_none(), "no answer in time");
        assert!(started.elapsed() < Duration::from_secs(10), "it gave up: {:?}", started.elapsed());
        drop(release);
        let answered = stop_within(move || slow.stop(), Duration::from_secs(30));
        assert_eq!(answered, Some(Ok(())), "a stop answered in time is reported");
    }

    #[test]
    fn errors_read_well() {
        assert_eq!(RobotError::MoveInProgress.to_string(), "another move is in progress");
        assert_eq!(RobotError::OutcomeUnknown("reply lost".into()).to_string(), "outcome unknown: reply lost");
        assert_eq!(RobotError::OutOfTime("2 s left".into()).to_string(), "out of time: 2 s left");
        assert_eq!(RobotError::Stationary.to_string(), "stationary run: moves and sounds are off");
    }

    #[test]
    fn a_stationary_robot_refuses_every_move_and_sound() {
        let robot = StationaryRobot::new(Bounds::default());
        let m = MoveCmd { velocity: 0.2, omega: 0.0, duration_ms: 1000 };
        assert!(robot.stationary());
        assert_eq!(robot.start_session(), Ok(()), "remote control is never started");
        assert_eq!(robot.move_and_wait(1, m), Err(RobotError::Stationary));
        assert_eq!(robot.send_move(2, m), Err(RobotError::Stationary));
        assert_eq!(robot.send_batch(3, &[m, m]), Err(RobotError::Stationary));
        assert_eq!(robot.go_home(), Err(RobotError::Stationary), "going home drives");
        assert_eq!((robot.stop(), robot.end_session()), (Ok(()), Ok(())), "halting is a no-op");
        assert_eq!((robot.keep_alive(), robot.batch_limits()), (None, None));
        assert_eq!(SilentSpeaker.play(&[0; 480]), Err(RobotError::Stationary));
    }
}
