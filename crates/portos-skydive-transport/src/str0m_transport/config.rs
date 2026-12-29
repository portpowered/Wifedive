use std::net::IpAddr;
#[cfg(feature = "test-util")]
use std::sync::Arc;
#[cfg(feature = "test-util")]
use std::sync::atomic::AtomicBool;
use std::time::Duration;

use str0m::config::DtlsVersion;

use crate::profile::{AudioShape, Profile, VideoShape};

/// The SCTP `a=max-message-size` this client offers: 256 KiB.
const MAX_MESSAGE_SIZE: u32 = skydive_protocol::webrtc::SCTP_MAX_MESSAGE_SIZE;

/// How a [`Str0mTransport`] is set up.
#[derive(Debug, Clone)]
pub struct Str0mConfig {
    /// The address offered as the ICE host candidate; `None`: the address
    /// of the interface with the default route. 192.0.2.1 is offered for a
    /// link-local IPv4 address, which ICE does not take.
    pub host: Option<IpAddr>,
    /// How long ICE and DTLS may take once the answer is applied.
    pub connect_timeout: Duration,
    /// `Auto` as DTLS server takes 1.3 when the client offers it (the app
    /// forces 1.3) and falls back to 1.2.
    pub dtls: DtlsVersion,
    /// SCTP over DTLS with the INIT in the SDP (`a=sctp-init`), as the app.
    pub snap: bool,
    pub channel_id: u16,
    pub channel_label: String,
    /// The data channel's largest message, announced in the offer.
    pub max_message_size: u32,
    pub video: VideoShape,
    pub audio: AudioShape,
    /// How soon a peer that stopped answering is noticed. `None` keeps
    /// str0m's (3 s and 9: about 24 s of silence). Tests shorten it to see a
    /// killed server end the session.
    pub ice_liveness: Option<IceLiveness>,
    /// Test observer for access units accepted by the RTC writer, keyed by RTP time.
    #[cfg(feature = "test-util")]
    pub video_written: Option<fn(u64)>,
    /// Tests can make str0m reject a write after track and codec lookup.
    #[cfg(feature = "test-util")]
    pub reject_media_writes: Option<Arc<std::sync::atomic::AtomicUsize>>,
    /// Drop the socket without a DTLS/SCTP goodbye on the next pump iteration.
    #[cfg(feature = "test-util")]
    pub cut_link: Option<Arc<AtomicBool>>,
    /// While set, nothing is written to the data channel, as if SCTP never drained.
    #[cfg(feature = "test-util")]
    pub hold_channel: Option<Arc<AtomicBool>>,
}

/// How soon a silent peer is noticed: the cap on the STUN retransmission
/// timeout and the retransmits before ICE gives up. The first retransmit
/// waits at most 250 ms; each one after doubles up to `max_rto`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct IceLiveness {
    pub max_rto: Duration,
    pub retransmits: usize,
}

impl IceLiveness {
    /// The product's (owner's ruling, 2026-12-16): about 1 s × 8, so a
    /// silent server is noticed in about 7 to 9 s rather than str0m's 24 s.
    /// There is no reconnect before M5, so a Wi-Fi blip longer than that
    /// ends the call. To confirm in the live test.
    pub const PRODUCT: IceLiveness = IceLiveness { max_rto: Duration::from_secs(1), retransmits: 8 };
}

/// str0m's ICE and DTLS budget in the product: longer than the core's 8 s
/// data-channel deadline (`CONNECT_TIMEOUT_NS`), so the core's fires first
/// and a connect that runs out of time always closes as the core's
/// `HandshakeTimeout`, never as this transport's `ConnectTimeout`.
pub const CONNECT_TIMEOUT: Duration = Duration::from_millis(8_500);

impl Str0mConfig {
    /// The shape `profile` recorded, with the product's connect budget
    /// ([`CONNECT_TIMEOUT`]) and liveness ([`IceLiveness::PRODUCT`]).
    #[must_use]
    pub fn from_profile(profile: &Profile) -> Str0mConfig {
        Str0mConfig {
            host: None,
            connect_timeout: CONNECT_TIMEOUT,
            dtls: DtlsVersion::Auto,
            snap: true,
            channel_id: profile.data_channel_id,
            channel_label: profile.data_channel_label.clone(),
            max_message_size: MAX_MESSAGE_SIZE,
            video: profile.video.clone(),
            audio: profile.audio.clone(),
            ice_liveness: Some(IceLiveness::PRODUCT),
            #[cfg(feature = "test-util")]
            video_written: None,
            #[cfg(feature = "test-util")]
            reject_media_writes: None,
            #[cfg(feature = "test-util")]
            cut_link: None,
            #[cfg(feature = "test-util")]
            hold_channel: None,
        }
    }
}
