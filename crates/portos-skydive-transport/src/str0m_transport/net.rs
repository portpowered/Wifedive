use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};

/// Offered in place of a link-local IPv4 address: one kept for documentation (RFC 5737), which no
/// real peer has.
const STAND_IN: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

/// The address ICE is told for `ip`. str0m refuses a link-local IPv4 address, which is all some
/// containers have, so such an address gets a stand-in, as in
/// `skydive_rtc`'s `UdpPath`. A peer elsewhere cannot send to either: it answers the address our
/// checks come from.
pub(super) fn ice_ip(ip: IpAddr) -> IpAddr {
    match ip {
        IpAddr::V4(v4) if v4.is_link_local() => STAND_IN.into(),
        _ => ip,
    }
}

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

#[cfg(test)]
mod tests {
    use std::net::Ipv6Addr;

    use super::*;

    #[test]
    fn only_a_link_local_ipv4_address_gets_a_stand_in() {
        assert_eq!(ice_ip(Ipv4Addr::new(169, 254, 8, 1).into()), IpAddr::from(STAND_IN));
        for ip in [Ipv4Addr::LOCALHOST, Ipv4Addr::new(192, 168, 1, 20), Ipv4Addr::new(169, 253, 8, 1)] {
            assert_eq!(ice_ip(ip.into()), IpAddr::from(ip));
        }
        assert_eq!(ice_ip(Ipv6Addr::LOCALHOST.into()), IpAddr::from(Ipv6Addr::LOCALHOST));
    }
}
