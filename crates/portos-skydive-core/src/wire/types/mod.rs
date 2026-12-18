//! Typed wire messages: what the server sends (`In`), what the core sends (`Out`), and the command
//! records a `computer.commands` batch is decoded into.
//!
//! Nothing here holds heap memory. Short identifiers are inline [`IdStr`](crate::ids::IdStr)s; text,
//! ink points and command records live in the caller's [`BumpArena`](crate::bounded::BumpArena) as
//! [`ArenaRef`](crate::bounded::ArenaRef)s; large bodies (a `memory.update` body, chunk and
//! attachment data) are [`TextSpan`]s into the text that was decoded, so the caller copies them to
//! the store or job thread without the loop touching the bytes.
//!
//! One file per family; every public name is re-exported here, so callers write `wire::types::X`.

mod commands;
mod inbound;
mod keys;
mod outbound;
mod records;
mod reject;
mod span;
mod tasks;

pub use commands::{Command, CommandUpdate, Coord, DrawForm, Ink, InkStyle, Key, Point, Points, TaskAction, UpdateList, UpdateOp};
pub use inbound::*;
pub use keys::{HeldKey, HeldKeys, KEY_NAMES};
pub use outbound::*;
pub use reject::{RejectReason, Rejected};
pub use span::{TextSpan, arena_str};
pub use tasks::{SubmissionKey, SubmissionTask, TEXT_SUBMISSIONS, TaskChanges, TaskQuery};

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests;
