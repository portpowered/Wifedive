//! Just enough STUN (RFC 8489) to learn a socket's public address: a Binding request and the
//! XOR-MAPPED-ADDRESS (or MAPPED-ADDRESS) of its success response. No credentials, no
//! fingerprint: a public STUN server needs neither for a Binding request.

use std::hash::{BuildHasher, Hasher};
use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const MAGIC_COOKIE: u32 = 0x2112_A442;
const BINDING_REQUEST: u16 = 0x0001;
const BINDING_SUCCESS: u16 = 0x0101;
const ATTR_MAPPED_ADDRESS: u16 = 0x0001;
const ATTR_XOR_MAPPED_ADDRESS: u16 = 0x0020;
const HEADER: usize = 20;
/// How long a Binding request waits before it is sent again.
const RETRANSMIT: Duration = Duration::from_millis(250);

/// A STUN transaction ID: 96 bits, random per request.
pub type TransactionId = [u8; 12];

/// A fresh transaction ID from the OS's randomness; without it, the standard library's per-process
/// random hash keys and a counter, random enough to tell our own transactions apart.
#[must_use]
pub fn transaction_id() -> TransactionId {
    let mut out = [0u8; 12];
    if getrandom::fill(&mut out).is_err() {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        for (i, chunk) in out.chunks_mut(8).enumerate() {
            let mut h = std::hash::RandomState::new().build_hasher();
            h.write_u64(n);
            h.write_usize(i);
            let bytes = h.finish().to_be_bytes();
            chunk.copy_from_slice(&bytes[..chunk.len()]);
        }
    }
    out
}

/// A Binding request with transaction ID `id`.
#[must_use]
pub fn binding_request(id: &TransactionId) -> Vec<u8> {
    let mut out = Vec::with_capacity(HEADER);
    out.extend_from_slice(&BINDING_REQUEST.to_be_bytes());
    out.extend_from_slice(&0u16.to_be_bytes());
    out.extend_from_slice(&MAGIC_COOKIE.to_be_bytes());
    out.extend_from_slice(id);
    out
}

/// The mapped address in a Binding success response to transaction `id`, or `None` when `data`
/// is not one.
#[must_use]
pub fn mapped_address(data: &[u8], id: &TransactionId) -> Option<SocketAddr> {
    if data.len() < HEADER || u16::from_be_bytes([data[0], data[1]]) != BINDING_SUCCESS {
        return None;
    }
    if u32::from_be_bytes([data[4], data[5], data[6], data[7]]) != MAGIC_COOKIE || &data[8..20] != id {
        return None;
    }
    let len = usize::from(u16::from_be_bytes([data[2], data[3]]));
    let attrs = data.get(HEADER..HEADER + len)?;
    let mut plain = None;
    let mut at = 0;
    while at + 4 <= attrs.len() {
        let kind = u16::from_be_bytes([attrs[at], attrs[at + 1]]);
        let alen = usize::from(u16::from_be_bytes([attrs[at + 2], attrs[at + 3]]));
        let value = attrs.get(at + 4..at + 4 + alen)?;
        match kind {
            ATTR_XOR_MAPPED_ADDRESS => return address(value, Some(id)),
            ATTR_MAPPED_ADDRESS => plain = address(value, None),
            _ => {}
        }
        // Attributes are padded to four bytes.
        at += 4 + alen.div_ceil(4) * 4;
    }
    plain
}

/// A (XOR-)MAPPED-ADDRESS value; `xor` carries the transaction ID when the value is XOR-ed.
fn address(value: &[u8], xor: Option<&TransactionId>) -> Option<SocketAddr> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let family = *value.get(1)?;
    let mut port = u16::from_be_bytes([*value.get(2)?, *value.get(3)?]);
    if xor.is_some() {
        port ^= u16::from_be_bytes([cookie[0], cookie[1]]);
    }
    match family {
        0x01 => {
            let mut ip: [u8; 4] = value.get(4..8)?.try_into().ok()?;
            if xor.is_some() {
                for (b, c) in ip.iter_mut().zip(cookie) {
                    *b ^= c;
                }
            }
            Some(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(ip)), port))
        }
        0x02 => {
            let mut ip: [u8; 16] = value.get(4..20)?.try_into().ok()?;
            if let Some(id) = xor {
                let key: Vec<u8> = cookie.iter().chain(id.iter()).copied().collect();
                for (b, k) in ip.iter_mut().zip(key) {
                    *b ^= k;
                }
            }
            Some(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(ip)), port))
        }
        _ => None,
    }
}

/// Asks `server` for `socket`'s public address, sending the request again every 250 ms, for up
/// to `timeout`. `Ok(None)` when no answer came. Datagrams from anyone else are dropped (the
/// socket is not in use yet). Leaves the socket's read timeout changed.
pub fn query(socket: &UdpSocket, server: SocketAddr, timeout: Duration) -> io::Result<Option<SocketAddr>> {
    let id = transaction_id();
    let request = binding_request(&id);
    let deadline = Instant::now() + timeout;
    let mut buf = [0u8; 1500];
    while Instant::now() < deadline {
        socket.send_to(&request, server)?;
        let resend = (Instant::now() + RETRANSMIT).min(deadline);
        loop {
            let wait = resend.saturating_duration_since(Instant::now());
            if wait.is_zero() {
                break;
            }
            socket.set_read_timeout(Some(wait))?;
            match socket.recv_from(&mut buf) {
                Ok((n, from)) if from == server => {
                    if let Some(addr) = mapped_address(&buf[..n], &id) {
                        return Ok(Some(addr));
                    }
                }
                Ok(_) => {}
                Err(e)
                    if matches!(
                        e.kind(),
                        ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset | ErrorKind::Interrupted
                    ) => {}
                Err(e) => return Err(e),
            }
        }
    }
    Ok(None)
}

/// A Binding success response to `id` saying the client is at `mapped` (XOR-MAPPED-ADDRESS),
/// as a STUN server sends it. For tests and fakes.
#[must_use]
pub fn binding_success(id: &TransactionId, mapped: SocketAddr) -> Vec<u8> {
    let cookie = MAGIC_COOKIE.to_be_bytes();
    let port = mapped.port() ^ u16::from_be_bytes([cookie[0], cookie[1]]);
    let mut value = vec![0u8];
    match mapped.ip() {
        IpAddr::V4(ip) => {
            value.push(0x01);
            value.extend_from_slice(&port.to_be_bytes());
            value.extend(ip.octets().iter().zip(cookie).map(|(b, c)| b ^ c));
        }
        IpAddr::V6(ip) => {
            value.push(0x02);
            value.extend_from_slice(&port.to_be_bytes());
            let key: Vec<u8> = cookie.iter().chain(id.iter()).copied().collect();
            value.extend(ip.octets().iter().zip(key).map(|(b, k)| b ^ k));
        }
    }
    let mut out = Vec::with_capacity(HEADER + 4 + value.len());
    out.extend_from_slice(&BINDING_SUCCESS.to_be_bytes());
    out.extend_from_slice(&u16::try_from(4 + value.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&cookie);
    out.extend_from_slice(id);
    out.extend_from_slice(&ATTR_XOR_MAPPED_ADDRESS.to_be_bytes());
    out.extend_from_slice(&u16::try_from(value.len()).unwrap_or(0).to_be_bytes());
    out.extend_from_slice(&value);
    out
}

/// The transaction ID of a Binding request, as a STUN server reads it. For tests and fakes.
#[must_use]
pub fn request_id(data: &[u8]) -> Option<TransactionId> {
    if data.len() < HEADER || u16::from_be_bytes([data[0], data[1]]) != BINDING_REQUEST {
        return None;
    }
    if u32::from_be_bytes([data[4], data[5], data[6], data[7]]) != MAGIC_COOKIE {
        return None;
    }
    data[8..20].try_into().ok()
}

/// The address of the interface the default route leaves from (no datagram is sent: connecting a
/// UDP socket only picks the route). `None` without a route.
#[must_use]
pub fn default_route_addr() -> Option<IpAddr> {
    let socket = UdpSocket::bind((Ipv4Addr::UNSPECIFIED, 0)).ok()?;
    // A documentation-free public address; nothing is sent to it.
    socket.connect((Ipv4Addr::new(8, 8, 8, 8), 53)).ok()?;
    let ip = socket.local_addr().ok()?.ip();
    (!ip.is_unspecified()).then_some(ip)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_request_is_a_bare_binding_header() {
        let id = [7u8; 12];
        let r = binding_request(&id);
        assert_eq!(r.len(), 20);
        assert_eq!(&r[..2], &[0, 1]);
        assert_eq!(&r[4..8], &MAGIC_COOKIE.to_be_bytes());
        assert_eq!(request_id(&r), Some(id));
    }

    #[test]
    fn xor_mapped_addresses_round_trip() {
        let id = transaction_id();
        for mapped in ["203.0.113.7:40001", "[2001:db8::5]:3478"] {
            let mapped: SocketAddr = mapped.parse().unwrap_or_else(|_| unreachable!());
            assert_eq!(mapped_address(&binding_success(&id, mapped), &id), Some(mapped));
        }
    }

    /// RFC 5769 section 2.2's IPv4 response: XOR-MAPPED-ADDRESS 192.0.2.1:32853.
    #[test]
    fn the_rfc_5769_response_decodes() {
        let id: TransactionId = [0xb7, 0xe7, 0xa7, 0x01, 0xbc, 0x34, 0xd6, 0x86, 0xfa, 0x87, 0xdf, 0xae];
        let mut msg = vec![0x01, 0x01, 0x00, 0x0c, 0x21, 0x12, 0xa4, 0x42];
        msg.extend_from_slice(&id);
        msg.extend_from_slice(&[0x00, 0x20, 0x00, 0x08, 0x00, 0x01, 0xa1, 0x47, 0xe1, 0x12, 0xa6, 0x43]);
        assert_eq!(mapped_address(&msg, &id), "192.0.2.1:32853".parse().ok());
    }

    #[test]
    fn other_transactions_and_garbage_are_ignored() {
        let id = transaction_id();
        let other = [9u8; 12];
        let addr: SocketAddr = "198.51.100.2:5000".parse().unwrap_or_else(|_| unreachable!());
        assert_eq!(mapped_address(&binding_success(&other, addr), &id), None);
        assert_eq!(mapped_address(&[1, 2, 3], &id), None);
        let mut truncated = binding_success(&id, addr);
        truncated.truncate(26);
        assert_eq!(mapped_address(&truncated, &id), None);
    }

    #[test]
    fn transaction_ids_differ() {
        assert_ne!(transaction_id(), transaction_id());
    }
}
