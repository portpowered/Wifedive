//! A TURN client (RFC 8656 subset over UDP): enough to put a WebRTC session through a TURN relay.
//!
//! - [`TurnClient`] is the sans-IO core: long-term credentials (401 then MESSAGE-INTEGRITY, 438
//!   stale nonce), Allocate and Refresh, `CreatePermission`, `ChannelBind`, Send and Data indications and
//!   `ChannelData`, with RFC 5389 retransmissions.
//! - [`TurnSocket`] wraps it around a blocking `std::net::UdpSocket`, refreshing in a background
//!   thread.
//! - `fake` (feature `test-util`) is an in-process fake TURN server for tests.
//!
//! The password, and the key derived from it, never appear in `Debug` output, errors or logs.
#![forbid(unsafe_code)]

mod client;
mod error;
#[cfg(any(test, feature = "test-util"))]
pub mod fake;
mod md5;
mod socket;
mod stun;

pub use client::{TurnClient, TurnEvent};
pub use error::TurnError;
pub use socket::TurnSocket;
