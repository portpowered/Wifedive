//! Blocking-thread WebRTC camera peers on str0m.
//!
//! Two peers, one per side of a robot's camera session, and one that calls a model:
//!
//! - [`Viewer`] (the controller, the offerer): offers H.264 video to receive and Opus audio both
//!   ways, decodes the robot's video with `OpenH264` and its audio with Opus, and sends audio back.
//! - [`Streamer`] (the simulated robot, the answerer): answers that offer, encodes the pictures it
//!   is given with `OpenH264` (constrained baseline, low latency) and sends them with its audio,
//!   and decodes the audio it receives.
//! - [`Caller`] (the offerer of a call to a model that watches and talks): sends H.264 video, Opus
//!   audio both ways and text on a data channel.
//!
//! Each peer, once connected, is a network thread that owns the str0m state machine and the
//! [`PacketPath`] its datagrams go through, plus a codec thread (the viewer's decoder, the
//! streamer's and the caller's encoder). Closing a session, or dropping it, stops and joins all of them.
//!
//! [`UdpPath::bind_with_stun`] adds a server-reflexive candidate learnt from a STUN server, for a
//! signalling channel without trickle ICE.
//!
//! Nothing here logs SDP, ICE credentials or TURN credentials.

#[cfg(any(test, feature = "test-util"))]
mod answerer;
mod caller;
mod codec;
mod driver;
mod film;
mod path;
mod streamer;
pub mod stun;
mod viewer;

#[cfg(test)]
mod tests;

use std::fmt;
use std::io;
use std::time::Instant;

#[cfg(any(test, feature = "test-util"))]
pub use answerer::{Answerer, AnswererSession};
pub use caller::{Caller, CallerSession, EVENTS_CHANNEL};
pub use film::{Coded, Shrinker, code_film};
pub use path::{PacketPath, UdpPath};
// In the signature of `PacketPath`.
pub use str0m::Candidate;
pub use streamer::{Streamer, StreamerSession};
pub use viewer::{Viewer, ViewerOptions, ViewerSession};

/// A STUN or TURN server, as a signalling answer hands it over.
#[derive(Clone, PartialEq, Eq, Default)]
pub struct IceServer {
    pub urls: Vec<String>,
    pub username: Option<String>,
    pub credential: Option<String>,
}

impl fmt::Debug for IceServer {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("IceServer")
            .field("urls", &self.urls)
            .field("username", &self.username)
            .field("credential", &self.credential.as_ref().map(|_| "<hidden>"))
            .finish()
    }
}

/// Why a camera peer could not be set up.
#[derive(Debug, thiserror::Error)]
pub enum RtcError {
    /// The offer or answer is not valid SDP, or cannot be negotiated. The message never quotes
    /// the SDP itself.
    #[error("SDP: {0}")]
    Sdp(String),
    /// The packet path or a thread could not be set up.
    #[error("I/O: {0}")]
    Io(#[from] io::Error),
    /// An encoder or decoder could not be made.
    #[error("codec: {0}")]
    Codec(String),
    /// The session has ended.
    #[error("the session is closed")]
    Closed,
}

/// One decoded picture.
#[derive(Clone)]
pub struct VideoFrame {
    /// `width * height` RGBA pixels, row by row, no padding.
    pub rgba: Vec<u8>,
    pub width: u32,
    pub height: u32,
    /// When the network thread had the whole access unit.
    pub received: Instant,
    /// The access unit's RTP timestamp (90 kHz).
    pub rtp_time: u32,
}

impl fmt::Debug for VideoFrame {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("VideoFrame")
            .field("width", &self.width)
            .field("height", &self.height)
            .field("received", &self.received)
            .field("rtp_time", &self.rtp_time)
            .finish_non_exhaustive()
    }
}

/// Decoded audio: 48 kHz mono, normally one 20 ms Opus frame (960 samples).
#[derive(Debug, Clone)]
pub struct AudioChunk {
    pub pcm: Vec<i16>,
    pub received: Instant,
}

/// Which stream a [`MediaPacket`] came on.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum MediaKind {
    Video,
    Audio,
}

/// Media as it was received, before decoding (for recording): an H.264 access unit in Annex B
/// (start codes included), or one Opus packet.
#[derive(Debug, Clone)]
pub struct MediaPacket {
    pub kind: MediaKind,
    pub at: Instant,
    /// The RTP timestamp: 90 kHz for video, 48 kHz for audio.
    pub rtp_time: u32,
    pub data: Vec<u8>,
}

/// Counters of a [`ViewerSession`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RtcStats {
    /// The round trip on the selected ICE pair (STUN), or from RTCP when str0m has no ICE figure;
    /// `None` until str0m reports one (its stats come about once a second).
    pub rtt_ms: Option<f64>,
    /// H.264 access units received.
    pub video_frames: u64,
    /// Opus packets received.
    pub audio_packets: u64,
    /// Bytes received through the packet path (all of ICE, DTLS, RTP and RTCP).
    pub bytes_in: u64,
    /// Bytes sent through the packet path.
    pub bytes_out: u64,
}
