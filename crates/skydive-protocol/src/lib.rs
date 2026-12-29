//! The Skydive wire protocol: what the client and the server say to each other, as Rust types.
//!
//! The source is `api/skydive/`, which clients in other languages can generate from too:
//!
//! - `openapi.json`: the HTTP call that creates or re-establishes a session;
//! - `asyncapi.json`: every message on the data channel, in both directions;
//! - `webrtc.json`: the peer connection, the media, limits and deadlines.
//!
//! `src/generated/` is written from those files and never by hand. After changing a file, run
//! `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`; the same test fails
//! when the generated code or `docs/reference/skydive-protocol.md` is out of date.
//!
//! The structs borrow ([`Cow`](std::borrow::Cow)), so a message can be written without
//! allocating, and their fields are in the order the service's own client sends them. Their `Debug`
//! shows only the type's name: messages carry the user's words, session ids and the ICE password. For
//! the same reason, do not log a deserialization error, which can quote the message.
//!
//! Reading an event as [`ServerEvent`] is strict: one malformed command fails the whole batch. A
//! client must fail only that command, so the client in this repository keeps a reader of its own
//! (`portos-skydive-core`'s `wire::decode`), which takes its names, values and limits from here.

mod generated;
mod seconds;

pub use generated::types::*;
pub use generated::webrtc;
pub use seconds::Seconds;

/// A `Debug` that names the type and shows nothing in it.
macro_rules! opaque_debug {
    ($($name:ident $(<$life:lifetime>)?),* $(,)?) => {
        $(impl core::fmt::Debug for $name $(<$life>)? {
            fn fmt(&self, f: &mut core::fmt::Formatter<'_>) -> core::fmt::Result {
                f.debug_struct(stringify!($name)).finish_non_exhaustive()
            }
        })*
    };
}
pub(crate) use opaque_debug;

/// A standard RTP header extension the client offers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtpHeaderExtension {
    /// The id this client's offer gives it.
    pub id: u8,
    pub uri: &'static str,
    /// Offered on the audio line.
    pub audio: bool,
    /// Offered on the video line.
    pub video: bool,
}
