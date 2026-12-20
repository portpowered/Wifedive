//! A pure, deterministic simulated room and robot vacuum for Skydive's examples and tests.
#![forbid(unsafe_code)]

mod world;

pub use world::{Block, Sprite, SpriteShape, World};
