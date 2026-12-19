//! Skydive on Windows, wave 2: the transport prototype (plan
//! `docs/skydive-windows-plan.md` §5.2 W1–W4, milestone M1).
//!
//! - [`profile`] (W1): the recorded macOS identity as data: the session
//!   body template, the headers, the media shape.
//! - [`credentials`] (W3): the access token and account id the Codex sign-in
//!   left on disk, as redacting [`Secret`]s; re-read on a 401.
//! - [`signalling`] (W2): `POST /realtime/sd` with the SDP offer, and the
//!   checks on the 201 answer. A failure once the offer may have been
//!   accepted is [`SkydiveError::OutcomeUnknown`] and is never retried.
//! - [`transport`] (W4): the [`Transport`] trait and the [`Link`] its
//!   running session is driven through (bounded channels in and out);
//!   [`str0m_transport`] implements it with str0m over one UDP socket.
//! - [`events`]: the few data-channel events M1 needs (`session.created`
//!   checks, the startup `telemetry.report`, `session.close`).
//! - [`connect`]: milestone M1 end to end, with timings.
//! - [`log`]: the worker's log filter, which holds str0m and its ICE, DTLS
//!   and SCTP crates at `info` whatever `RUST_LOG` says (I13).
//! - [`synthetic`]: a still H.264 picture with the app's STIME SEI, enough
//!   video for the server to start the session (it waits for RTP).
//!
//! Pure logic everywhere but `os`, which raises the rtc thread's priority on Windows.

pub mod connect;
pub mod credentials;
pub mod error;
pub mod events;
mod link_io;
pub mod log;
mod os;
pub mod profile;
pub mod signalling;
pub mod str0m_transport;
pub mod synthetic;
pub mod timing;
pub mod transport;

pub use credentials::{AuthFile, CredentialSource, Credentials, FakeCredentials, Secret};
pub use error::SkydiveError;
pub use profile::{Profile, SessionInit};
pub use signalling::{Answer, SignallingClient};
pub use transport::{Inbound, Link, Outbound, Transport};
