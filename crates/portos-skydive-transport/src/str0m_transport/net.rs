use std::net::{IpAddr, SocketAddr, UdpSocket};

/// The send buffer asked of the system, so a burst of datagrams (a keyframe) is queued by the
/// system rather than block `send_to` on the link thread.
const SEND_SOCKET_BUFFER: usize = 1 << 20;
/// The receive buffer asked of the system: a keyframe burst both ways.
const RECEIVE_BUFFER: usize = 4 << 20;

/// The address of the interface with the default route. `connect` on a UDP
/// socket only picks a route: nothing is sent.
pub(super) fn default_route_address() -> Option<IpAddr> {
    let probe = UdpSocket::bind("0.0.0.0:0").ok()?;
    probe.connect("192.0.2.1:9").ok()?;
    probe.local_addr().ok().map(|a| a.ip()).filter(|ip| !ip.is_unspecified())
}

/// A UDP socket with a larger receive buffer, which std cannot set.
pub(super) fn bind_udp(address: SocketAddr) -> std::io::Result<UdpSocket> {
    let socket = socket2::Socket::new(socket2::Domain::for_address(address), socket2::Type::DGRAM, Some(socket2::Protocol::UDP))?;
    // Best effort: the system may cap them, and the defaults still work.
    let _ = socket.set_recv_buffer_size(RECEIVE_BUFFER);
    let _ = socket.set_send_buffer_size(SEND_SOCKET_BUFFER);
    socket.bind(&address.into())?;
    Ok(socket.into())
}

/// The first byte of an RTP packet, as a range that leaves out STUN and DTLS (RFC 7983 7).
const RTP_FIRST_BYTE: std::ops::RangeInclusive<u8> = 128..=191;
/// The payload types RTCP's packet types fall in once the marker bit is dropped (RFC 5761 4).
const RTCP_PAYLOAD_TYPES: std::ops::RangeInclusive<u8> = 64..=95;
/// The payload type is the low seven bits of the second byte (RFC 3550 5.1).
const PAYLOAD_TYPE_MASK: u8 = 0x7f;

/// An RTP packet (any SSRC, declared or not), not RTCP, STUN or DTLS: the first byte is 128 to 191
/// (RFC 7983) and the payload type is not RTCP's 64 to 95 (RFC 5761). The header is not encrypted.
pub(super) fn is_rtp(datagram: &[u8]) -> bool {
    match datagram {
        [first, second, ..] => RTP_FIRST_BYTE.contains(first) && !RTCP_PAYLOAD_TYPES.contains(&(second & PAYLOAD_TYPE_MASK)),
        _ => false,
    }
}
