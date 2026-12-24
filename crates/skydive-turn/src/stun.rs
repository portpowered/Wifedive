//! STUN message codec (RFC 5389 / RFC 8489 framing) with the TURN attributes (RFC 8656) this crate
//! uses, plus `ChannelData` framing. Pure functions over bytes.

use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr};

use hmac::{Hmac, KeyInit, Mac};
use sha1::Sha1;

use crate::TurnError;
use crate::md5::md5;

pub(crate) const MAGIC: u32 = 0x2112_A442;
const MAGIC_BYTES: [u8; 4] = MAGIC.to_be_bytes();
const HEADER: usize = 20;
const FINGERPRINT_XOR: u32 = 0x5354_554e;

/// Methods.
#[cfg(test)]
pub(crate) const BINDING: u16 = 0x001;
pub(crate) const ALLOCATE: u16 = 0x003;
pub(crate) const REFRESH: u16 = 0x004;
pub(crate) const SEND: u16 = 0x006;
pub(crate) const DATA_IND: u16 = 0x007;
pub(crate) const CREATE_PERMISSION: u16 = 0x008;
pub(crate) const CHANNEL_BIND: u16 = 0x009;

/// Attribute types.
pub(crate) const USERNAME: u16 = 0x0006;
pub(crate) const MESSAGE_INTEGRITY: u16 = 0x0008;
pub(crate) const ERROR_CODE: u16 = 0x0009;
pub(crate) const CHANNEL_NUMBER: u16 = 0x000C;
pub(crate) const LIFETIME: u16 = 0x000D;
pub(crate) const XOR_PEER_ADDRESS: u16 = 0x0012;
pub(crate) const DATA: u16 = 0x0013;
pub(crate) const REALM: u16 = 0x0014;
pub(crate) const NONCE: u16 = 0x0015;
pub(crate) const XOR_RELAYED_ADDRESS: u16 = 0x0016;
pub(crate) const REQUESTED_TRANSPORT: u16 = 0x0019;
pub(crate) const XOR_MAPPED_ADDRESS: u16 = 0x0020;
#[cfg(test)]
pub(crate) const SOFTWARE: u16 = 0x8022;
pub(crate) const FINGERPRINT: u16 = 0x8028;

/// IANA protocol number for UDP, the only REQUESTED-TRANSPORT this client asks for.
pub(crate) const TRANSPORT_UDP: u8 = 17;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Class {
    Request,
    Indication,
    Success,
    Error,
}

impl Class {
    fn bits(self) -> u16 {
        match self {
            Class::Request => 0b00,
            Class::Indication => 0b01,
            Class::Success => 0b10,
            Class::Error => 0b11,
        }
    }

    fn from_bits(bits: u16) -> Class {
        match bits & 0b11 {
            0b00 => Class::Request,
            0b01 => Class::Indication,
            0b10 => Class::Success,
            _ => Class::Error,
        }
    }
}

fn message_type(class: Class, method: u16) -> u16 {
    let c = class.bits();
    (method & 0x000F) | ((method & 0x0070) << 1) | ((method & 0x0F80) << 2) | ((c & 1) << 4) | ((c & 2) << 7)
}

fn split_type(t: u16) -> (Class, u16) {
    let method = (t & 0x000F) | ((t >> 1) & 0x0070) | ((t >> 2) & 0x0F80);
    let class = ((t >> 4) & 1) | ((t >> 7) & 2);
    (Class::from_bits(class), method)
}

fn be16(b: &[u8], at: usize) -> Option<u16> {
    Some(u16::from_be_bytes([*b.get(at)?, *b.get(at + 1)?]))
}

/// HMAC-SHA1 of the concatenation of `parts`.
pub(crate) fn hmac_sha1(key: &[u8], parts: &[&[u8]]) -> [u8; 20] {
    let mut out = [0u8; 20];
    // HMAC takes keys of any length; the error branch cannot happen, and an all-zero tag simply fails
    // every integrity check rather than panicking.
    if let Ok(mut mac) = <Hmac<Sha1> as KeyInit>::new_from_slice(key) {
        for part in parts {
            mac.update(part);
        }
        out.copy_from_slice(&mac.finalize().into_bytes());
    }
    out
}

/// The long-term credential key: MD5(username ":" realm ":" password). The password is used as given
/// (no `SASLprep`), which is right for ASCII passwords.
pub(crate) fn long_term_key(username: &str, realm: &str, password: &str) -> [u8; 16] {
    let mut input = Vec::with_capacity(username.len() + realm.len() + password.len() + 2);
    input.extend_from_slice(username.as_bytes());
    input.push(b':');
    input.extend_from_slice(realm.as_bytes());
    input.push(b':');
    input.extend_from_slice(password.as_bytes());
    let key = md5(&input);
    input.fill(0);
    key
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn xor_addr_bytes(addr: SocketAddr, txid: &[u8; 12]) -> Vec<u8> {
    let port = addr.port() ^ ((MAGIC >> 16) as u16);
    let mut v = Vec::with_capacity(20);
    v.push(0);
    match addr.ip() {
        IpAddr::V4(ip) => {
            v.push(0x01);
            v.extend_from_slice(&port.to_be_bytes());
            v.extend_from_slice(&(u32::from(ip) ^ MAGIC).to_be_bytes());
        }
        IpAddr::V6(ip) => {
            v.push(0x02);
            v.extend_from_slice(&port.to_be_bytes());
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_BYTES);
            mask[4..].copy_from_slice(txid);
            v.extend(ip.octets().iter().zip(mask).map(|(a, m)| a ^ m));
        }
    }
    v
}

fn decode_xor_addr(value: &[u8], txid: &[u8; 12]) -> Result<SocketAddr, TurnError> {
    let family = *value.get(1).ok_or_else(|| TurnError::Malformed("short address attribute".into()))?;
    let port = be16(value, 2).ok_or_else(|| TurnError::Malformed("short address attribute".into()))? ^ ((MAGIC >> 16) as u16);
    match (family, value.len()) {
        (0x01, 8) => {
            let x = u32::from_be_bytes([value[4], value[5], value[6], value[7]]);
            Ok(SocketAddr::new(IpAddr::V4(Ipv4Addr::from(x ^ MAGIC)), port))
        }
        (0x02, 20) => {
            let mut mask = [0u8; 16];
            mask[..4].copy_from_slice(&MAGIC_BYTES);
            mask[4..].copy_from_slice(txid);
            let mut octets = [0u8; 16];
            for ((o, v), m) in octets.iter_mut().zip(&value[4..20]).zip(mask) {
                *o = v ^ m;
            }
            Ok(SocketAddr::new(IpAddr::V6(Ipv6Addr::from(octets)), port))
        }
        _ => Err(TurnError::Malformed(format!("bad address family {family} or length {}", value.len()))),
    }
}

/// Builds one STUN message. Attribute values are padded with zeros to a multiple of four.
pub(crate) struct Builder {
    buf: Vec<u8>,
    txid: [u8; 12],
}

impl Builder {
    pub(crate) fn new(class: Class, method: u16, txid: [u8; 12]) -> Builder {
        let mut buf = Vec::with_capacity(128);
        buf.extend_from_slice(&message_type(class, method).to_be_bytes());
        buf.extend_from_slice(&[0, 0]);
        buf.extend_from_slice(&MAGIC_BYTES);
        buf.extend_from_slice(&txid);
        Builder { buf, txid }
    }

    fn set_len(&mut self, len: usize) {
        let len = u16::try_from(len).unwrap_or(u16::MAX).to_be_bytes();
        self.buf[2] = len[0];
        self.buf[3] = len[1];
    }

    pub(crate) fn attr(&mut self, typ: u16, value: &[u8]) -> &mut Builder {
        self.buf.extend_from_slice(&typ.to_be_bytes());
        self.buf.extend_from_slice(&u16::try_from(value.len()).unwrap_or(u16::MAX).to_be_bytes());
        self.buf.extend_from_slice(value);
        while !self.buf.len().is_multiple_of(4) {
            self.buf.push(0);
        }
        let len = self.buf.len() - HEADER;
        self.set_len(len);
        self
    }

    pub(crate) fn u32_attr(&mut self, typ: u16, value: u32) -> &mut Builder {
        self.attr(typ, &value.to_be_bytes())
    }

    pub(crate) fn xor_addr(&mut self, typ: u16, addr: SocketAddr) -> &mut Builder {
        let value = xor_addr_bytes(addr, &self.txid);
        self.attr(typ, &value)
    }

    #[cfg(any(test, feature = "test-util"))]
    pub(crate) fn error_code(&mut self, code: u16, reason: &str) -> &mut Builder {
        let mut value = vec![0, 0, u8::try_from(code / 100).unwrap_or(0) & 0x07, u8::try_from(code % 100).unwrap_or(0)];
        value.extend_from_slice(reason.as_bytes());
        self.attr(ERROR_CODE, &value)
    }

    /// Appends MESSAGE-INTEGRITY over everything so far (length field counting the attribute itself).
    pub(crate) fn integrity(&mut self, key: &[u8]) -> &mut Builder {
        let len = self.buf.len() - HEADER + 24;
        self.set_len(len);
        let tag = hmac_sha1(key, &[&self.buf]);
        self.attr(MESSAGE_INTEGRITY, &tag)
    }

    /// Appends FINGERPRINT (CRC-32 of everything so far, XOR 0x5354554e).
    pub(crate) fn fingerprint(&mut self) -> &mut Builder {
        let len = self.buf.len() - HEADER + 8;
        self.set_len(len);
        let crc = crc32fast::hash(&self.buf) ^ FINGERPRINT_XOR;
        self.attr(FINGERPRINT, &crc.to_be_bytes())
    }

    pub(crate) fn finish(&mut self) -> Vec<u8> {
        std::mem::take(&mut self.buf)
    }
}

/// Whether `data` looks like a STUN message (first two bits zero and the magic cookie).
pub(crate) fn is_stun(data: &[u8]) -> bool {
    data.len() >= HEADER && data[0] & 0xC0 == 0 && data[4..8] == MAGIC_BYTES
}

/// A decoded STUN message borrowing its datagram.
#[derive(Debug)]
pub(crate) struct Message<'a> {
    pub(crate) class: Class,
    pub(crate) method: u16,
    pub(crate) txid: [u8; 12],
    raw: &'a [u8],
    attrs: Vec<(u16, &'a [u8])>,
    /// Offset of the MESSAGE-INTEGRITY attribute header, if any.
    integrity_at: Option<usize>,
}

impl<'a> Message<'a> {
    /// Parses one datagram. Attributes after MESSAGE-INTEGRITY other than FINGERPRINT are ignored
    /// (RFC 5389 section 15.4). A FINGERPRINT that does not match is an error.
    pub(crate) fn decode(raw: &'a [u8]) -> Result<Message<'a>, TurnError> {
        if !is_stun(raw) {
            return Err(TurnError::Malformed("not a STUN message".into()));
        }
        let t = be16(raw, 0).unwrap_or(0);
        let len = usize::from(be16(raw, 2).unwrap_or(0));
        if len % 4 != 0 || HEADER + len != raw.len() {
            return Err(TurnError::Malformed(format!("length {len} does not match a {}-byte datagram", raw.len())));
        }
        let (class, method) = split_type(t);
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&raw[8..20]);
        let mut attrs = Vec::new();
        let mut integrity_at = None;
        let mut at = HEADER;
        while at < raw.len() {
            let (Some(typ), Some(vlen)) = (be16(raw, at), be16(raw, at + 2)) else {
                return Err(TurnError::Malformed("truncated attribute header".into()));
            };
            let vlen = usize::from(vlen);
            let start = at + 4;
            let Some(value) = raw.get(start..start + vlen) else {
                return Err(TurnError::Malformed(format!("attribute 0x{typ:04x} overruns the message")));
            };
            let next = start + vlen.div_ceil(4) * 4;
            if typ == FINGERPRINT {
                if next != raw.len() || vlen != 4 {
                    return Err(TurnError::Malformed("FINGERPRINT is not the last attribute".into()));
                }
                let want = u32::from_be_bytes([value[0], value[1], value[2], value[3]]);
                if crc32fast::hash(&raw[..at]) ^ FINGERPRINT_XOR != want {
                    return Err(TurnError::Malformed("bad FINGERPRINT".into()));
                }
            } else if integrity_at.is_none() {
                if typ == MESSAGE_INTEGRITY {
                    if vlen != 20 {
                        return Err(TurnError::Malformed("bad MESSAGE-INTEGRITY length".into()));
                    }
                    integrity_at = Some(at);
                }
                attrs.push((typ, value));
            }
            at = next;
        }
        Ok(Message { class, method, txid, raw, attrs, integrity_at })
    }

    pub(crate) fn get(&self, typ: u16) -> Option<&'a [u8]> {
        self.attrs.iter().find(|(t, _)| *t == typ).map(|(_, v)| *v)
    }

    pub(crate) fn string(&self, typ: u16) -> Option<String> {
        self.get(typ).map(|v| String::from_utf8_lossy(v).into_owned())
    }

    pub(crate) fn u32_attr(&self, typ: u16) -> Option<u32> {
        let v = self.get(typ)?;
        (v.len() == 4).then(|| u32::from_be_bytes([v[0], v[1], v[2], v[3]]))
    }

    pub(crate) fn xor_addr(&self, typ: u16) -> Option<Result<SocketAddr, TurnError>> {
        self.get(typ).map(|v| decode_xor_addr(v, &self.txid))
    }

    /// ERROR-CODE as (code, reason phrase).
    pub(crate) fn error_code(&self) -> Option<(u16, String)> {
        let v = self.get(ERROR_CODE)?;
        if v.len() < 4 {
            return None;
        }
        let code = u16::from(v[2] & 0x07) * 100 + u16::from(v[3]);
        Some((code, String::from_utf8_lossy(&v[4..]).into_owned()))
    }

    pub(crate) fn has_integrity(&self) -> bool {
        self.integrity_at.is_some()
    }

    /// Checks MESSAGE-INTEGRITY with `key`. False when the attribute is missing.
    pub(crate) fn verify_integrity(&self, key: &[u8]) -> bool {
        let Some(at) = self.integrity_at else { return false };
        let mut header = [0u8; HEADER];
        header.copy_from_slice(&self.raw[..HEADER]);
        let len = u16::try_from(at - HEADER + 24).unwrap_or(u16::MAX).to_be_bytes();
        header[2] = len[0];
        header[3] = len[1];
        let tag = hmac_sha1(key, &[&header, &self.raw[HEADER..at]]);
        ct_eq(&tag, &self.raw[at + 4..at + 24])
    }
}

/// Whether `data` is a `ChannelData` message (channel numbers 0x4000-0x7FFF start with bits 01).
pub(crate) fn is_channel_data(data: &[u8]) -> bool {
    data.len() >= 4 && data[0] & 0xC0 == 0x40
}

/// Whether `data` is a STUN indication (relayed data without a channel).
pub(crate) fn is_indication(data: &[u8]) -> bool {
    be16(data, 0).is_some_and(|t| t >> 14 == 0 && split_type(t).0 == Class::Indication)
}

/// Frames `data` as `ChannelData`, padded to a multiple of four (required over UDP by RFC 8656 12.5).
pub(crate) fn channel_data(channel: u16, data: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(4 + data.len() + 3);
    out.extend_from_slice(&channel.to_be_bytes());
    out.extend_from_slice(&u16::try_from(data.len()).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(data);
    while out.len() % 4 != 0 {
        out.push(0);
    }
    out
}

/// Parses `ChannelData` into (channel, application data).
pub(crate) fn parse_channel_data(data: &[u8]) -> Result<(u16, &[u8]), TurnError> {
    let (Some(channel), Some(len)) = (be16(data, 0), be16(data, 2)) else {
        return Err(TurnError::Malformed("short ChannelData".into()));
    };
    data.get(4..4 + usize::from(len)).map(|d| (channel, d)).ok_or_else(|| TurnError::Malformed("ChannelData overruns the datagram".into()))
}

/// The length of the first message of a TCP stream, padding included (RFC 8656 12.5: over TCP
/// `ChannelData` is padded to a multiple of four, which its length does not count). `Ok(None)` when
/// the header has not all arrived.
pub(crate) fn frame_len(stream: &[u8]) -> Result<Option<usize>, TurnError> {
    let (Some(&first), Some(len)) = (stream.first(), be16(stream, 2)) else {
        return Ok(None);
    };
    match first >> 6 {
        0 if stream.get(4..8).is_some_and(|c| c != MAGIC.to_be_bytes()) => {
            Err(TurnError::Malformed("no STUN magic cookie on the TCP stream".into()))
        }
        0 => Ok(Some(20 + usize::from(len))),
        1 => Ok(Some((4 + usize::from(len)).next_multiple_of(4))),
        _ => Err(TurnError::Malformed("neither STUN nor ChannelData on the TCP stream".into())),
    }
}

/// A fresh random transaction id.
pub(crate) fn new_txid() -> [u8; 12] {
    let mut id = [0u8; 12];
    if getrandom::fill(&mut id).is_err() {
        // No OS randomness: hash a counter with std's randomly keyed hasher, so ids still differ.
        use std::hash::{BuildHasher, Hasher};
        static COUNTER: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let n = COUNTER.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let state = std::collections::hash_map::RandomState::new();
        let mut a = state.build_hasher();
        a.write_u64(n);
        let mut b = state.build_hasher();
        b.write_u64(!n);
        id[..8].copy_from_slice(&a.finish().to_be_bytes());
        id[8..].copy_from_slice(&b.finish().to_be_bytes()[..4]);
    }
    id
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(s: &str) -> Vec<u8> {
        let s: String = s.chars().filter(char::is_ascii_hexdigit).collect();
        (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
    }

    fn hex(b: &[u8]) -> String {
        b.iter().fold(String::new(), |mut s, b| {
            use std::fmt::Write;
            let _ = write!(s, "{b:02x}");
            s
        })
    }

    const SHORT_TERM_PASSWORD: &[u8] = b"VOkJxbRl1RmTxUk/WvJxBt";

    /// RFC 5769 section 2.1: sample request (short-term credential), padding bytes are spaces.
    fn rfc5769_request() -> Vec<u8> {
        h("00 01 00 58 21 12 a4 42 b7 e7 a7 01 bc 34 d6 86 fa 87 df ae
           80 22 00 10 53 54 55 4e 20 74 65 73 74 20 63 6c 69 65 6e 74
           00 24 00 04 6e 00 01 ff 80 29 00 08 93 2f f9 b1 51 26 3b 36
           00 06 00 09 65 76 74 6a 3a 68 36 76 59 20 20 20
           00 08 00 14 9a ea a7 0c bf d8 cb 56 78 1e f2 b5 b2 d3 f2 49 c1 b5 71 a2
           80 28 00 04 e5 7a 3b cf")
    }

    /// RFC 5769 section 2.2: sample IPv4 response.
    fn rfc5769_response_v4() -> Vec<u8> {
        h("01 01 00 3c 21 12 a4 42 b7 e7 a7 01 bc 34 d6 86 fa 87 df ae
           80 22 00 0b 74 65 73 74 20 76 65 63 74 6f 72 20
           00 20 00 08 00 01 a1 47 e1 12 a6 43
           00 08 00 14 2b 91 f5 99 fd 9e 90 c3 8c 74 89 f9 2a f9 ba 53 f0 6b e7 d7
           80 28 00 04 c0 7d 4c 96")
    }

    /// RFC 5769 section 2.3: sample IPv6 response.
    fn rfc5769_response_v6() -> Vec<u8> {
        h("01 01 00 48 21 12 a4 42 b7 e7 a7 01 bc 34 d6 86 fa 87 df ae
           80 22 00 0b 74 65 73 74 20 76 65 63 74 6f 72 20
           00 20 00 14 00 02 a1 47 01 13 a9 fa a5 d3 f1 79 bc 25 f4 b5 be d2 b9 d9
           00 08 00 14 a3 82 95 4e 4b e6 7b f1 17 84 c9 7c 82 92 c2 75 bf e3 ed 41
           80 28 00 04 c8 fb 0b 4c")
    }

    /// RFC 5769 section 2.4: sample request with long-term authentication (no FINGERPRINT).
    fn rfc5769_long_term() -> Vec<u8> {
        h("00 01 00 60 21 12 a4 42 78 ad 34 33 c6 ad 72 c0 29 da 41 2e
           00 06 00 12 e3 83 9e e3 83 88 e3 83 aa e3 83 83 e3 82 af e3 82 b9 00 00
           00 15 00 1c 66 2f 2f 34 39 39 6b 39 35 34 64 36 4f 4c 33 34 6f 4c 39 46 53 54 76 79 36 34 73 41
           00 14 00 0b 65 78 61 6d 70 6c 65 2e 6f 72 67 00
           00 08 00 14 f6 70 24 65 6d d6 4a 3e 02 b8 e0 71 2e 85 c9 a2 8c a8 96 66")
    }

    #[test]
    fn hmac_sha1_rfc_2202_test_cases() {
        let long_data = b"Test Using Larger Than Block-Size Key and Larger Than One Block-Size Data";
        let k4: Vec<u8> = (1..=25).collect();
        let cases: [(Vec<u8>, Vec<u8>, &str); 7] = [
            (vec![0x0b; 20], b"Hi There".to_vec(), "b617318655057264e28bc0b6fb378c8ef146be00"),
            (b"Jefe".to_vec(), b"what do ya want for nothing?".to_vec(), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79"),
            (vec![0xaa; 20], vec![0xdd; 50], "125d7342b9ac11cd91a39af48aa17b4f63f175d3"),
            (k4, vec![0xcd; 50], "4c9007f4026250c6bc8414f9bf50c86c2d7235da"),
            (vec![0x0c; 20], b"Test With Truncation".to_vec(), "4c1a03424b55e07fe7f27be1d58bb9324a9a5a04"),
            (
                vec![0xaa; 80],
                b"Test Using Larger Than Block-Size Key - Hash Key First".to_vec(),
                "aa4ae5e15272d00e95705637ce8a3b55ed402112",
            ),
            (vec![0xaa; 80], long_data.to_vec(), "e8e99d0f45237d786d6bbaa7965c7808bbff1a91"),
        ];
        for (key, data, want) in cases {
            assert_eq!(hex(&hmac_sha1(&key, &[&data])), want);
        }
        // Split input gives the same tag.
        assert_eq!(hex(&hmac_sha1(b"Jefe", &[b"what do ya ", b"want for nothing?"])), "effcdf6ae5eb2fa2d27416d5f184df9c259a7c79");
    }

    #[test]
    fn message_type_bits_round_trip() {
        assert_eq!(message_type(Class::Request, BINDING), 0x0001);
        assert_eq!(message_type(Class::Success, BINDING), 0x0101);
        assert_eq!(message_type(Class::Error, ALLOCATE), 0x0113);
        assert_eq!(message_type(Class::Indication, SEND), 0x0016);
        assert_eq!(message_type(Class::Indication, DATA_IND), 0x0017);
        for class in [Class::Request, Class::Indication, Class::Success, Class::Error] {
            for method in [BINDING, ALLOCATE, REFRESH, SEND, DATA_IND, CREATE_PERMISSION, CHANNEL_BIND, 0x0FFF] {
                assert_eq!(split_type(message_type(class, method)), (class, method));
            }
        }
    }

    #[test]
    fn rfc_5769_short_term_request_integrity_and_fingerprint() {
        let raw = rfc5769_request();
        let msg = Message::decode(&raw).unwrap();
        assert_eq!((msg.class, msg.method), (Class::Request, BINDING));
        assert_eq!(msg.txid.to_vec(), h("b7 e7 a7 01 bc 34 d6 86 fa 87 df ae"));
        assert_eq!(msg.string(USERNAME).as_deref(), Some("evtj:h6vY"));
        assert_eq!(msg.string(SOFTWARE).as_deref(), Some("STUN test client"));
        assert!(msg.verify_integrity(SHORT_TERM_PASSWORD));
        assert!(!msg.verify_integrity(b"wrong"));

        // A flipped bit anywhere before FINGERPRINT fails the fingerprint check.
        let mut bad = raw.clone();
        bad[30] ^= 1;
        assert!(matches!(Message::decode(&bad), Err(TurnError::Malformed(_))));
    }

    #[test]
    fn rfc_5769_responses_decode_xor_mapped_address_v4_and_v6() {
        let raw = rfc5769_response_v4();
        let msg = Message::decode(&raw).unwrap();
        assert_eq!((msg.class, msg.method), (Class::Success, BINDING));
        assert!(msg.verify_integrity(SHORT_TERM_PASSWORD));
        assert_eq!(msg.xor_addr(XOR_MAPPED_ADDRESS).unwrap().unwrap(), "192.0.2.1:32853".parse().unwrap());

        let raw = rfc5769_response_v6();
        let msg = Message::decode(&raw).unwrap();
        assert!(msg.verify_integrity(SHORT_TERM_PASSWORD));
        assert_eq!(msg.xor_addr(XOR_MAPPED_ADDRESS).unwrap().unwrap(), "[2001:db8:1234:5678:11:2233:4455:6677]:32853".parse().unwrap());
    }

    #[test]
    fn rfc_5769_long_term_request_verifies_and_is_reproduced_by_the_encoder() {
        let raw = rfc5769_long_term();
        let msg = Message::decode(&raw).unwrap();
        let username = "\u{30DE}\u{30C8}\u{30EA}\u{30C3}\u{30AF}\u{30B9}";
        assert_eq!(msg.string(USERNAME).as_deref(), Some(username));
        assert_eq!(msg.string(REALM).as_deref(), Some("example.org"));
        let key = long_term_key(username, "example.org", "TheMatrIX");
        assert!(msg.verify_integrity(&key));

        let mut txid = [0u8; 12];
        txid.copy_from_slice(&h("78 ad 34 33 c6 ad 72 c0 29 da 41 2e"));
        let built = Builder::new(Class::Request, BINDING, txid)
            .attr(USERNAME, username.as_bytes())
            .attr(NONCE, b"f//499k954d6OL34oL9FSTvy64sA")
            .attr(REALM, b"example.org")
            .integrity(&key)
            .finish();
        assert_eq!(hex(&built), hex(&raw));
    }

    #[test]
    fn rfc_5769_short_term_request_is_reproduced_with_zero_padding() {
        // The sample pads USERNAME with spaces; the encoder pads with zeros. Patch the padding, and the
        // integrity and fingerprint the encoder computes must verify on the result.
        let mut txid = [0u8; 12];
        txid.copy_from_slice(&h("b7 e7 a7 01 bc 34 d6 86 fa 87 df ae"));
        let built = Builder::new(Class::Request, BINDING, txid)
            .attr(SOFTWARE, b"STUN test client")
            .attr(0x0024, &h("6e 00 01 ff"))
            .attr(0x8029, &h("93 2f f9 b1 51 26 3b 36"))
            .attr(USERNAME, b"evtj:h6vY")
            .integrity(SHORT_TERM_PASSWORD)
            .fingerprint()
            .finish();
        let sample = rfc5769_request();
        assert_eq!(built.len(), sample.len());
        assert_eq!(built[..73], sample[..73]); // up to the USERNAME padding
        let msg = Message::decode(&built).unwrap();
        assert!(msg.verify_integrity(SHORT_TERM_PASSWORD));
    }

    #[test]
    fn xor_addresses_round_trip_v4_and_v6() {
        let txid = new_txid();
        let addrs: [SocketAddr; 4] = [
            "192.0.2.1:32853".parse().unwrap(),
            "10.0.0.255:1".parse().unwrap(),
            "[2001:db8::1]:3478".parse().unwrap(),
            "[fe80::1234:5678:9abc:def0]:65535".parse().unwrap(),
        ];
        let mut b = Builder::new(Class::Success, ALLOCATE, txid);
        b.xor_addr(XOR_RELAYED_ADDRESS, addrs[0]).xor_addr(XOR_MAPPED_ADDRESS, addrs[2]).xor_addr(XOR_PEER_ADDRESS, addrs[3]);
        let raw = b.finish();
        let msg = Message::decode(&raw).unwrap();
        assert_eq!(msg.xor_addr(XOR_RELAYED_ADDRESS).unwrap().unwrap(), addrs[0]);
        assert_eq!(msg.xor_addr(XOR_MAPPED_ADDRESS).unwrap().unwrap(), addrs[2]);
        assert_eq!(msg.xor_addr(XOR_PEER_ADDRESS).unwrap().unwrap(), addrs[3]);
        for addr in addrs {
            assert_eq!(decode_xor_addr(&xor_addr_bytes(addr, &txid), &txid).unwrap(), addr);
        }
        // The v4 encoding is the RFC 5769 one.
        assert_eq!(hex(&xor_addr_bytes(addrs[0], &txid)), "0001a147e112a643");
    }

    #[test]
    fn encode_decode_error_code_lifetime_and_data() {
        let txid = new_txid();
        let raw = Builder::new(Class::Error, ALLOCATE, txid)
            .error_code(438, "Stale Nonce")
            .u32_attr(LIFETIME, 600)
            .attr(DATA, b"hello")
            .fingerprint()
            .finish();
        assert_eq!(raw.len() % 4, 0);
        let msg = Message::decode(&raw).unwrap();
        assert_eq!((msg.class, msg.method, msg.txid), (Class::Error, ALLOCATE, txid));
        assert_eq!(msg.error_code(), Some((438, "Stale Nonce".to_string())));
        assert_eq!(msg.u32_attr(LIFETIME), Some(600));
        assert_eq!(msg.get(DATA), Some(&b"hello"[..]));
        assert!(!msg.has_integrity());
    }

    #[test]
    fn attributes_after_integrity_are_ignored() {
        let txid = new_txid();
        let raw = Builder::new(Class::Success, REFRESH, txid).u32_attr(LIFETIME, 600).integrity(b"k").u32_attr(0x8030, 1).finish();
        let msg = Message::decode(&raw).unwrap();
        assert!(msg.verify_integrity(b"k"));
        assert_eq!(msg.get(0x8030), None);
    }

    #[test]
    fn malformed_messages_are_errors_not_panics() {
        let good = rfc5769_request();
        for cut in 0..good.len() {
            assert!(Message::decode(&good[..cut]).is_err());
        }
        let mut overrun = good.clone();
        overrun[22] = 0xff; // SOFTWARE length beyond the message
        assert!(Message::decode(&overrun).is_err());
        assert!(Message::decode(&[0u8; 20]).is_err()); // no magic cookie
    }

    #[test]
    fn channel_data_framing_pads_to_four() {
        let framed = channel_data(0x4001, b"abcde");
        assert_eq!(framed, vec![0x40, 0x01, 0x00, 0x05, b'a', b'b', b'c', b'd', b'e', 0, 0, 0]);
        assert!(is_channel_data(&framed));
        assert!(!is_stun(&framed));
        assert_eq!(parse_channel_data(&framed).unwrap(), (0x4001, &b"abcde"[..]));
        assert!(parse_channel_data(&framed[..6]).is_err());
        assert_eq!(channel_data(0x4000, b""), vec![0x40, 0, 0, 0]);
    }

    #[test]
    fn a_stream_is_cut_into_its_messages() {
        let data = channel_data(0x4001, b"abcde");
        assert_eq!(frame_len(&data).unwrap(), Some(12), "the padding belongs to the message");
        assert_eq!(frame_len(&data[..3]).unwrap(), None, "half a header");
        let mut b = Builder::new(Class::Request, ALLOCATE, new_txid());
        b.u32_attr(LIFETIME, 600);
        let request = b.finish();
        assert_eq!(frame_len(&request).unwrap(), Some(request.len()));
        assert!(frame_len(&[0x15, 3, 3, 0, 2, 2, 70, 0]).is_err(), "a TLS alert");
        assert!(frame_len(&[0xFF; 4]).is_err());
    }

    #[test]
    fn transaction_ids_differ() {
        assert_ne!(new_txid(), new_txid());
    }
}
