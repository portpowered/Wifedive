//! A pure, deterministic simulated room and robot vacuum for Skydive's examples and tests.
//!
//! [`World`] is the room (walls and furniture as axis-aligned boxes, a dock and a ball),
//! [`SimRobot`] is the robot with the same rules as the real Port OS remote-control capability
//! (a newer move takes over, stop halts at once, going home, a busy sound, re-entry after 30 s idle), and
//! [`SimRobot::render`] draws what the robot's camera sees. There is no I/O, no clock and no
//! thread: the caller passes `now` (any monotonic [`Duration`](std::time::Duration)) and polls
//! [`SimRobot::advance`].
//!
//! ```
//! use std::time::Duration;
//! use skydive_sim::{Bounds, SimRobot, World};
//!
//! # fn main() -> Result<(), skydive_sim::SimError> {
//! let mut robot = SimRobot::new(World::demo(), Bounds::default());
//! robot.start_session(Duration::ZERO)?;
//! robot.begin_move(Duration::ZERO, 0.2, 0.0, 1000, 1)?;
//! assert!(robot.advance(Duration::from_millis(500)).is_none());
//! let outcome = robot.advance(Duration::from_millis(1000));
//! let result = outcome.map(|o| o.result);
//! assert!(matches!(result, Some(Ok(ref r)) if (r.distance_m - 0.2).abs() < 0.01));
//!
//! let mut frame = Vec::new();
//! robot.render(64, 48, &mut frame);
//! assert_eq!(frame.len(), 64 * 48 * 4);
//! # Ok(())
//! # }
//! ```
#![forbid(unsafe_code)]

mod render;
mod robot;
mod trail;
mod world;

pub use robot::{Bounds, MoveOutcome, MoveResult, Pose, ROBOT_RADIUS, SimError, SimOptions, SimRobot};
pub use trail::{overlap, trail};
pub use world::{Block, Sprite, SpriteShape, World};
