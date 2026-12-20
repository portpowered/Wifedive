//! A pure, deterministic simulated room and robot vacuum for Skydive's examples and tests.
#![forbid(unsafe_code)]

mod robot;
mod world;

pub use robot::{Bounds, MoveOutcome, MoveResult, Pose, ROBOT_RADIUS, SimError, SimRobot};
pub use world::{Block, Sprite, SpriteShape, World};
