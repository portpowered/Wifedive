//! What the call engine and each OS's desktop package agree on: key names and codes ([`keys`]) and
//! how long input took ([`input_timing`]).
//!
//! No OS call and no policy is here, and this crate depends on nothing, so an embedded or headless
//! call uses it without pulling in a desktop. The Windows side is `portos-windows-desktop`.

pub mod input_timing;
pub mod keys;
