// Generated from api/skydive/ by tests/generate.rs. Do not edit: change the JSON and run
// `PORTOS_UPDATE_PROTOCOL=1 cargo test -p skydive-protocol --test generate`.

use crate::RtpHeaderExtension;

/// The transport protocol of the media lines: RTP and RTCP over DTLS-SRTP.
pub const PEER_PROTOCOL: &str = "UDP/TLS/RTP/SAVPF";
/// The m-lines of the offer, in order. All three are bundled on one transport (`a=group:BUNDLE`), with RTP and RTCP on the same port (`a=rtcp-mux`).
pub const PEER_MEDIA_LINES: [&str; 3] = ["audio", "video", "application"];
/// There is no channel for late candidates: gather first, then send the offer with every candidate in it.
pub const PEER_TRICKLE_ICE: bool = false;
/// The server is ICE-lite, so the client is the controlling side and makes the checks. One host candidate is enough. No STUN or TURN server is given.
pub const ICE_SERVER_IS_LITE: bool = true;
/// The longest to gather candidates before sending the offer anyway. In ms.
pub const ICE_GATHER_TIMEOUT_MS: u64 = 8000;
/// `a=setup` in the offer.
pub const DTLS_OFFER_SETUP: &str = "actpass";
/// `a=setup` in the server's answer. The server starts the handshake, so the client is the DTLS server.
pub const DTLS_ANSWER_SETUP: &str = "active";
/// The version the macOS app insists on. This client also takes 1.2.
pub const DTLS_PREFERRED_VERSION: &str = "1.3";
/// `a=sctp-port`.
pub const SCTP_PORT: u16 = 5000;
/// `a=max-message-size` in the client's offer. In bytes.
pub const SCTP_MAX_MESSAGE_SIZE: u32 = 262144;
/// The offer carries the SCTP INIT as `a=sctp-init` (SNAP), which saves a round trip. It is optional: without it, SCTP starts the usual way.
pub const SCTP_INIT_IN_SDP: bool = true;
/// The SCTP stream id. The same number is `transport.dcid` in the HTTP request.
pub const DATA_CHANNEL_ID: u16 = 0;
/// The label is empty.
pub const DATA_CHANNEL_LABEL: &str = "";
/// The subprotocol is empty.
pub const DATA_CHANNEL_PROTOCOL: &str = "";
/// Both sides create the channel themselves with this id. No DCEP open message is sent.
pub const DATA_CHANNEL_NEGOTIATED: bool = true;
/// Messages arrive in order.
pub const DATA_CHANNEL_ORDERED: bool = true;
/// Nothing is dropped: no retransmit limit and no lifetime.
pub const DATA_CHANNEL_RELIABLE: bool = true;
/// The largest event, in either direction. A larger one from the server ends the session. In bytes.
pub const DATA_CHANNEL_EVENT_MAX_BYTES: usize = 65536;
/// The longest id in an event, in UTF-8 bytes. In bytes.
pub const DATA_CHANNEL_ID_MAX_BYTES: usize = 64;
/// The longest `input.text.append` text this client sends. In bytes.
pub const DATA_CHANNEL_TEXT_MAX_BYTES: usize = 8192;
/// The direction in the offer.
pub const AUDIO_DIRECTION: &str = "sendrecv";
/// The codec.
pub const AUDIO_CODEC: &str = "opus";
/// The RTP payload type.
pub const AUDIO_PAYLOAD_TYPE: u8 = 111;
/// The RTP clock. In Hz.
pub const AUDIO_CLOCK_RATE: u32 = 48000;
/// The channels in `a=rtpmap`, which Opus always gives as 2. The sound itself may be mono.
pub const AUDIO_CHANNELS: u8 = 2;
/// `minptime` in `a=fmtp`. In ms.
pub const AUDIO_MIN_PTIME_MS: u8 = 10;
/// `useinbandfec=1` in `a=fmtp`.
pub const AUDIO_INBAND_FEC: bool = true;
/// The length of a packet, so 50 packets a second and 960 clock ticks each. In ms.
pub const AUDIO_PACKET_MS: u32 = 20;
/// `a=rtcp-fb` for the codec.
pub const AUDIO_RTCP_FEEDBACK: [&str; 1] = ["transport-cc"];
/// The direction in the offer.
pub const VIDEO_DIRECTION: &str = "sendonly";
/// The codec.
pub const VIDEO_CODEC: &str = "H264";
/// The RTP payload type.
pub const VIDEO_PAYLOAD_TYPE: u8 = 98;
/// The payload type of retransmissions (`apt=98`).
pub const VIDEO_RTX_PAYLOAD_TYPE: u8 = 99;
/// The RTP clock. In Hz.
pub const VIDEO_CLOCK_RATE: u32 = 90000;
/// `profile-level-id` in `a=fmtp`: constrained baseline, level 3.1.
pub const VIDEO_PROFILE_LEVEL_ID: &str = "42e01f";
/// The profile bytes in the recorded app's own SPS: baseline, level 3.1. The level follows the picture size.
pub const VIDEO_SPS_PROFILE_LEVEL_ID: &str = "42001f";
/// `packetization-mode` in `a=fmtp`: single NAL units, STAP-A and FU-A.
pub const VIDEO_PACKETIZATION_MODE: u8 = 1;
/// `level-asymmetry-allowed=1` in `a=fmtp`.
pub const VIDEO_LEVEL_ASYMMETRY_ALLOWED: bool = true;
/// `a=rtcp-fb` for the codec. Answer PLI and FIR with a keyframe.
pub const VIDEO_RTCP_FEEDBACK: [&str; 5] = ["transport-cc", "goog-remb", "ccm fir", "nack", "nack pli"];
/// Pictures a second while the screen is watched. In fps.
pub const VIDEO_FRAME_RATE: u32 = 30;
/// 0: there are no periodic keyframes. Send one at the start, on PLI or FIR, when the display or the encoder changes, and for `computer.inspect`. No B-frames.
pub const VIDEO_KEYFRAME_INTERVAL: u32 = 0;
/// The model's picture budget is counted in square blocks of this side. In px.
pub const VIDEO_BLOCK_SIZE: u32 = 32;
/// The budget of an ordinary picture: scale the screen to about this many blocks and keep its shape. A 16:9 screen gives 1024×576.
pub const VIDEO_CONTEXT_BLOCKS: u32 = 768;
/// The budget of the larger picture a `computer.inspect` asks for. Not confirmed by the server.
pub const VIDEO_INSPECT_BLOCKS: u32 = 2048;
/// The SEI payload type, `user_data_unregistered`.
pub const STIME_SEI_PAYLOAD_TYPE: u8 = 5;
/// The length of the message: the UUID and three 64-bit numbers. In bytes.
pub const STIME_SEI_PAYLOAD_LEN: usize = 40;
/// The message's UUID, in hex. Its last six bytes are the letters `STIME` and version 3.
pub const STIME_SEI_UUID: [u8; 16] = [0x76, 0x8b, 0xb5, 0x8b, 0x6d, 0x65, 0x47, 0x3f, 0xa6, 0x8d, 0x53, 0x54, 0x49, 0x4d, 0x45, 0x03];
/// The header. In bytes.
pub const HISTORY_FRAME_HEADER_LEN: usize = 24;
/// The most gzip data in one frame, and the most raw bytes in one `memory.history.page`. In bytes.
pub const HISTORY_FRAME_CHUNK_MAX_BYTES: usize = 32768;
/// History items are split into pages of at most this much JSON. In bytes.
pub const HISTORY_FRAME_PAGE_SPLIT_BYTES: usize = 262144;
/// The name of the format in `memory.history.request`.
pub const HISTORY_FRAME_STREAM: &str = "gzip-binary-v1";
/// The most pieces of one update.
pub const MEMORY_CHUNK_MAX_COUNT: u32 = 255;
/// The most decoded bytes in one piece. In bytes.
pub const MEMORY_CHUNK_MAX_BYTES: u32 = 32768;
/// Drop an unfinished update when no piece has come for this long. In ms.
pub const MEMORY_CHUNK_STALL_TIMEOUT_MS: u64 = 10000;
/// The longest for the whole request. In ms.
pub const REQUEST_TIMEOUT_MS: u64 = 45000;
/// The largest SDP offer the macOS app sends. In bytes.
pub const REQUEST_MAX_OFFER_BYTES: usize = 10485760;
/// The largest `session` object the macOS app sends. In bytes.
pub const REQUEST_MAX_SESSION_BYTES: usize = 8388608;
/// From the answer to the data channel opening. In ms.
pub const TIMING_CHANNEL_OPEN_TIMEOUT_MS: u64 = 8000;
/// The same when the answer was reserved ahead of time (`instant_connect`). In ms.
pub const TIMING_RESERVED_CHANNEL_OPEN_TIMEOUT_MS: u64 = 5000;
/// From the data channel opening to `session.created`, which must be the first event. It only comes once video is arriving. In ms.
pub const TIMING_SESSION_CREATED_TIMEOUT_MS: u64 = 1553;
/// From a `computer.inspect` to its `computer.inspect.started`. In ms.
pub const TIMING_INSPECT_TIMEOUT_MS: u64 = 3000;
/// The tolerance of the freshness rule: a command's capture time must lie between the first and the last picture of the current view, give or take this much. In ms.
pub const TIMING_FRESHNESS_SLACK_MS: u64 = 50;
/// Add this to Unix milliseconds to get NTP milliseconds. In ms.
pub const TIMING_NTP_UNIX_OFFSET_MS: u64 = 2208988800000;
/// These are the standard extensions this client's WebRTC stack offers, with the ids it gives them. None is made for Skydive, and an answer may accept fewer. Another stack may offer other ids or leave them out. Which ones the live server accepts is not recorded.
pub const RTP_HEADER_EXTENSIONS: [RtpHeaderExtension; 7] = [
    // How loud the packet is (RFC 6464).
    RtpHeaderExtension { id: 1, uri: "urn:ietf:params:rtp-hdrext:ssrc-audio-level", audio: true, video: false },
    // When the packet left.
    RtpHeaderExtension { id: 2, uri: "http://www.webrtc.org/experiments/rtp-hdrext/abs-send-time", audio: true, video: true },
    // The packet's number for congestion control.
    RtpHeaderExtension { id: 3, uri: "http://www.ietf.org/id/draft-holmer-rmcat-transport-wide-cc-extensions-01", audio: true, video: true },
    // Which m-line the packet belongs to (RFC 9143).
    RtpHeaderExtension { id: 4, uri: "urn:ietf:params:rtp-hdrext:sdes:mid", audio: true, video: true },
    // The stream's id (RFC 8852). There is no simulcast, so it is not used.
    RtpHeaderExtension { id: 10, uri: "urn:ietf:params:rtp-hdrext:sdes:rtp-stream-id", audio: true, video: true },
    // The stream a retransmission repairs (RFC 8852).
    RtpHeaderExtension { id: 11, uri: "urn:ietf:params:rtp-hdrext:sdes:repaired-rtp-stream-id", audio: true, video: true },
    // How the picture is turned. Always upright.
    RtpHeaderExtension { id: 13, uri: "urn:3gpp:video-orientation", audio: false, video: true },
];
