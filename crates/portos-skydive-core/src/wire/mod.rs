//! Wire codec (C1): the only place `serde_json` dynamic values may appear.
//!
//! [`decode_text`] turns one data-channel text message into a typed [`In`]; [`encode`] turns an
//! [`Out`] into the compact JSON the service's clients send, with the same
//! key order. History replies built by the store are in [`history`].
//!
//! Allocation: decoding allocates nothing (spec 3.4). It validates the text once and reads it in
//! place ([`json`]); everything the result keeps is inline, a span of the text, or copied once
//! into the caller's arena (unescaped if it had escapes). Encoding writes into any `fmt::Write`:
//! [`encode_into`] is what phase C uses to write straight into the outbox's text arena (reading
//! arena text while it writes), and [`encode`] is a convenience that returns a new `String`.
//!
//! One concern per file: [`decode`] (server text to [`types::In`]), [`encode`] (client messages to
//! JSON), [`json`] (the borrowing reader), [`base64`], [`history`] (history replies) and [`types`].

pub mod archive;
mod base64;
mod decode;
mod encode;
pub mod history;
pub mod hotkey;
mod json;
pub mod types;

pub use base64::{base64_decoded_len, decode_base64, encode_base64};
pub(crate) use decode::decode_task_changes;
pub use decode::{EVENT_MAX, decode_text, decode_update_header};
pub use encode::{encode, encode_into};
pub use types::{RejectReason, Rejected};

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects, clippy::float_cmp, clippy::too_many_lines)]
mod tests;
