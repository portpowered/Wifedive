//! The Skydive overlay (windows plan W13, §2.2): a retained [`Scene`] of everything the model has
//! drawn with the ink family, and [`render`], a pure function from that scene to a premultiplied
//! [`Rgba`] buffer.
//!
//! - [`ink`]: the overlay's input vocabulary. The driver (`edge/overlay.rs`) builds a [`Command`]
//!   from the core's `computer.ink`, `computer.angle` and `computer.annotations.clear`, with every
//!   point already mapped from picture pixels at the command's epoch to overlay pixels (I14).
//! - [`scene`]: the scene graph: pens `pen`, `pen2`–`pen7`, `text1`, the `bg` highlighter, the
//!   eraser, the selection (copy, cut and paste of the composited ink), and the angle pointer.
//!   Bounded in size and in the work one render takes ([`scene::FRAME_WORK`]); it never panics.
//! - [`group`]: ink drawn in about the same place is one group with a stable id and bounds,
//!   closable on its own ([`Scene::remove_group`]), and a label written over a label replaces it;
//!   the close control itself is Task 34's.
//! - [`raster`]: [`render`] and the [`Rgba`] buffer, over the in-house anti-aliased coverage
//!   primitives of `coverage`, each with the work estimate the scene's budget sums.
//! - [`reveal`]: how a label writes itself in, left to right, on its rounded background.
//! - [`text`]: the [`Glyphs`] seam. [`BitmapFont`] is a built-in 5×7 face for tests.
//! - [`font`]: [`Manrope`], the brand face the window draws `text1` in: plain text in the
//!   command's colour (black by default), no outline.
//!
//! The scene and renderer are platform independent. The driver supplies the window surface.

mod coverage;
pub mod font;
pub mod group;
pub mod ink;
pub mod raster;
pub mod reveal;
mod review;
pub mod scene;
mod select;
mod smooth;
mod spotlight_box;
pub mod text;
pub mod window;

pub use font::Manrope;
pub use group::{Bounds, GroupId};
pub use ink::{Color, Command, Gesture, Ink, InkError, Point, Pt, Tool};
pub use raster::{BufferError, Rgba, render};
pub use scene::{Counters, Scene};
pub use text::{BitmapFont, Glyphs, Mask};
