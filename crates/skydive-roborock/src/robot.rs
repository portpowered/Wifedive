//! The robot interface both robots implement: moves, the camera and the speaker.

use std::sync::Arc;
use std::time::Instant;

use skydive_sim::{Bounds, Pose};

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
    /// The call may have reached the robot, but its reply was lost: whether it acted is unknown.
    #[error("outcome unknown: {0}")]
    OutcomeUnknown(String),
}

/// A robot that takes one move at a time. Calls block; a move cannot be preempted.
pub trait Robot: Send + Sync {
    /// The limits a move must respect.
    fn bounds(&self) -> Bounds;
    /// Opens (or refreshes) the remote-control session.
    fn start_session(&self) -> Result<(), RobotError>;
    /// Sends one move and waits for its reply. A move while another runs fails with
    /// [`RobotError::MoveInProgress`] at once.
    fn move_and_wait(&self, seq: u64, m: MoveCmd) -> Result<Moved, RobotError>;
    /// Closes the remote-control session. A running move still finishes.
    fn end_session(&self) -> Result<(), RobotError>;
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

/// The robot's speaker.
pub trait Speaker: Send + Sync {
    /// Plays 48 kHz mono PCM. [`RobotError::SoundBusy`] while another sound plays.
    fn play(&self, pcm: &[i16]) -> Result<(), RobotError>;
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

    #[test]
    fn errors_read_well() {
        assert_eq!(RobotError::MoveInProgress.to_string(), "another move is in progress");
        assert_eq!(RobotError::OutcomeUnknown("reply lost".into()).to_string(), "outcome unknown: reply lost");
    }
}
