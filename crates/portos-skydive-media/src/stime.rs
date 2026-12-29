//! C17: the STIME SEI that starts every access unit the client sends.
//!
//! One SEI NAL (type 6) holding one `user_data_unregistered` message
//! (payload type 5, size 40): a 16-byte UUID (a 10-byte prefix, `"STIME"`
//! and version `0x03`) and three big-endian `u64`s:
//!
//! 1. the capture time as a 64-bit NTP timestamp (seconds since 1900 in the
//!    high 32 bits, the fraction in the low 32). The server reads it back as
//!    the frame's `input_video_capture_ntp_ms`;
//! 2. the capture time in microseconds on the capture clock;
//! 3. a second capture estimate in microseconds on the same clock.
//!
//! The NAL is written with emulation-prevention bytes and the RBSP stop bit
//! `0x80`, after a 4-byte start code (checked against the recorded app stream
//! in the tests below).

use skydive_protocol::webrtc;

use crate::clock::NtpMs;

/// NTP milliseconds in a second.
const MS_PER_S: u64 = 1_000;

/// The STIME message's UUID: prefix, `"STIME"`, version 3.
pub const STIME_UUID: [u8; 16] = webrtc::STIME_SEI_UUID;
/// SEI payload type `user_data_unregistered`.
pub const SEI_USER_DATA_UNREGISTERED: u8 = webrtc::STIME_SEI_PAYLOAD_TYPE;
/// The STIME message body: the UUID and three `u64`s.
pub const STIME_PAYLOAD_LEN: usize = webrtc::STIME_SEI_PAYLOAD_LEN;
/// The SEI NAL header byte (`nal_ref_idc` 0, type 6).
pub const SEI_NAL_HEADER: u8 = 0x06;
/// The longest a STIME NAL can be with its 4-byte start code: header, type,
/// size, the payload with an emulation-prevention byte after every two of
/// its bytes in the worst case, and the stop bit.
pub const STIME_NAL_MAX: usize = 4 + 1 + 2 + STIME_PAYLOAD_LEN * 3 / 2 + 1;

/// The three values a STIME SEI carries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Stime {
    /// Capture time, 64-bit NTP fixed point.
    pub ntp64: u64,
    /// Capture time in microseconds on the capture clock.
    pub capture_us: u64,
    /// The source picture's time in microseconds on the same clock.
    pub source_us: u64,
}

impl Stime {
    /// The capture time in NTP milliseconds, floored.
    #[must_use]
    pub fn ntp_ms(&self) -> NtpMs {
        ms_from_ntp64(self.ntp64)
    }

    /// The 40-byte message body.
    #[must_use]
    pub fn payload(&self) -> [u8; STIME_PAYLOAD_LEN] {
        let mut out = [0u8; STIME_PAYLOAD_LEN];
        out[..16].copy_from_slice(&STIME_UUID);
        out[16..24].copy_from_slice(&self.ntp64.to_be_bytes());
        out[24..32].copy_from_slice(&self.capture_us.to_be_bytes());
        out[32..40].copy_from_slice(&self.source_us.to_be_bytes());
        out
    }

    /// Appends the SEI NAL, with its 4-byte start code, to `out`. Allocates
    /// only if `out` has less than [`STIME_NAL_MAX`] bytes of spare capacity.
    pub fn write_nal(&self, out: &mut Vec<u8>) {
        out.extend_from_slice(&[0, 0, 0, 1, SEI_NAL_HEADER, SEI_USER_DATA_UNREGISTERED]);
        #[allow(clippy::cast_possible_truncation)] // 40 fits
        out.push(STIME_PAYLOAD_LEN as u8);
        // The two bytes before the payload (5, 40) are not zero, so the
        // emulation-prevention state starts clean.
        write_escaped(&self.payload(), out);
        out.push(0x80);
    }

    /// Reads a STIME message from one SEI NAL (no start code; emulation
    /// prevention still in). `None` if the NAL is not an SEI or holds no
    /// STIME message.
    #[must_use]
    pub fn parse_nal(nal: &[u8]) -> Option<Self> {
        if nal.first().map(|h| h & 0x1f) != Some(6) {
            return None;
        }
        let mut rbsp = [0u8; 512];
        let len = unescape(&nal[1..], &mut rbsp)?;
        let rbsp = &rbsp[..len];
        let mut at = 0;
        // sei_message()* until the stop bit.
        while at < rbsp.len() && rbsp[at] != 0x80 {
            let (kind, next) = read_sei_number(rbsp, at)?;
            let (size, next) = read_sei_number(rbsp, next)?;
            let body = rbsp.get(next..next.checked_add(size)?)?;
            if kind == usize::from(SEI_USER_DATA_UNREGISTERED) && size == STIME_PAYLOAD_LEN && body[..16] == STIME_UUID {
                let word = |i: usize| u64::from_be_bytes(body[i..i + 8].try_into().unwrap_or([0; 8]));
                return Some(Self { ntp64: word(16), capture_us: word(24), source_us: word(32) });
            }
            at = next + size;
        }
        None
    }
}

/// An SEI payload type or size: `0xff` bytes, each adding 255, then the last byte.
fn read_sei_number(rbsp: &[u8], mut at: usize) -> Option<(usize, usize)> {
    let mut value = 0usize;
    loop {
        let b = *rbsp.get(at)?;
        at += 1;
        value += usize::from(b);
        if b != 0xff {
            return Some((value, at));
        }
    }
}

/// Appends `rbsp` with emulation prevention: after two zero bytes, a byte
/// of 0..=3 gets a `0x03` before it.
pub fn write_escaped(rbsp: &[u8], out: &mut Vec<u8>) {
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
}

/// Removes emulation-prevention bytes from `ebsp` into `out`; returns the
/// length, or `None` if `out` is too small.
pub fn unescape(ebsp: &[u8], out: &mut [u8]) -> Option<usize> {
    let mut n = 0;
    let mut zeros = 0;
    for &b in ebsp {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        *out.get_mut(n)? = b;
        n += 1;
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    Some(n)
}

/// An NTP millisecond time as a 64-bit NTP timestamp. The fraction is
/// rounded up, so both flooring and rounding it back give the same
/// millisecond: the server's reading and the client's mark agree exactly.
#[must_use]
pub fn ntp64_from_ms(ms: NtpMs) -> u64 {
    let secs = ms.0 / MS_PER_S;
    let rem = ms.0 % MS_PER_S;
    let frac = (rem << 32).div_ceil(MS_PER_S);
    (secs << 32) | frac
}

/// A 64-bit NTP timestamp in NTP milliseconds, floored.
#[must_use]
pub fn ms_from_ntp64(ntp64: u64) -> NtpMs {
    let secs = ntp64 >> 32;
    let frac = ntp64 & 0xffff_ffff;
    NtpMs(secs * MS_PER_S + ((frac * MS_PER_S) >> 32))
}

#[cfg(test)]
pub(crate) fn hex(s: &str) -> Vec<u8> {
    (0..s.len()).step_by(2).map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap()).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The first STIME NAL of the recorded real-app stream
    /// (`wifedive/captures/local-fake-server/app-video-rtp.jsonl`, packet 1,
    /// inside its STAP-A after the 2-byte size `0x0030`).
    const RECORDED_SEI_1: &str = "060528768bb58b6d65473fa68d5354494d4503eecc3b867c0d716d00000300000303d7d68900000300000303d7c6ed80";
    /// Packets of the next two frames.
    const RECORDED_SEI_2: &str = "060528768bb58b6d65473fa68d5354494d4503eecc3b8683d396a600000300000303d84d1700000300000303d8492280";
    const RECORDED_SEI_3: &str = "060528768bb58b6d65473fa68d5354494d4503eecc3b868c6b26bf00000300000303d8d0fd00000300000303d8cb5780";

    #[test]
    fn builds_the_recorded_app_nal_byte_for_byte() {
        let stime = Stime { ntp64: 0xeecc_3b86_7c0d_716d, capture_us: 0x03d7_d689, source_us: 0x03d7_c6ed };
        let mut out = Vec::new();
        stime.write_nal(&mut out);
        assert_eq!(&out[..4], &[0, 0, 0, 1]);
        assert_eq!(out[4..], hex(RECORDED_SEI_1)[..]);
        // 48 bytes without the start code, as the STAP-A size says.
        assert_eq!(out.len() - 4, 0x30);
        assert!(out.len() <= STIME_NAL_MAX);
    }

    #[test]
    fn parses_the_recorded_app_nals() {
        let first = Stime::parse_nal(&hex(RECORDED_SEI_1)).unwrap();
        assert_eq!(first, Stime { ntp64: 0xeecc_3b86_7c0d_716d, capture_us: 64_476_809, source_us: 64_472_813 });
        // NTP 4006361990.48458 s.
        assert_eq!(first.ntp_ms(), NtpMs(4_006_361_990_484));
        let second = Stime::parse_nal(&hex(RECORDED_SEI_2)).unwrap();
        let third = Stime::parse_nal(&hex(RECORDED_SEI_3)).unwrap();
        // Frames ~33 ms apart; NTP and the capture clock move together.
        for (a, b) in [(first, second), (second, third)] {
            let d_ntp = b.ntp_ms().0 - a.ntp_ms().0;
            let d_us = b.capture_us - a.capture_us;
            assert!((25..=60).contains(&d_ntp), "{d_ntp}");
            assert!(d_us.abs_diff(d_ntp * 1000) < 1000, "{d_us} vs {d_ntp}");
        }
    }

    #[test]
    fn round_trips_values_that_need_escaping() {
        for stime in [
            Stime { ntp64: 0, capture_us: 0, source_us: 0 },
            Stime { ntp64: 0x0000_0003_0000_0001, capture_us: 0x0300_0000_0000_0002, source_us: u64::MAX },
            Stime { ntp64: u64::MAX, capture_us: 1, source_us: 3 },
        ] {
            let mut out = Vec::new();
            stime.write_nal(&mut out);
            assert!(out.len() <= STIME_NAL_MAX);
            // No start-code emulation inside the NAL.
            assert!(!out[4..].windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] <= 2), "{out:02x?}");
            assert_eq!(Stime::parse_nal(&out[4..]), Some(stime));
        }
    }

    #[test]
    fn ignores_other_sei_messages_and_finds_stime_after_them() {
        assert_eq!(Stime::parse_nal(&hex("0605021234")), None);
        assert_eq!(Stime::parse_nal(&hex("0105021234")), None);
        assert_eq!(Stime::parse_nal(&[]), None);
        // A truncated STIME message.
        assert_eq!(Stime::parse_nal(&hex("060528768bb58b")), None);
        // A recovery-point SEI message (type 6, size 1) before the STIME message.
        let mut nal = hex("06060184");
        nal.extend_from_slice(&hex(RECORDED_SEI_1)[1..]);
        let got = Stime::parse_nal(&nal).unwrap();
        assert_eq!(got.capture_us, 64_476_809);
    }

    #[test]
    fn ntp_milliseconds_survive_the_64_bit_form() {
        for ms in [0, 1, 999, 1000, 4_006_361_990_484, 4_006_361_990_999, (u64::from(u32::MAX) * 1000) + 999] {
            let ntp64 = ntp64_from_ms(NtpMs(ms));
            assert_eq!(ms_from_ntp64(ntp64), NtpMs(ms));
            // Rounding to nearest gives the same millisecond.
            let frac = ntp64 & 0xffff_ffff;
            let rounded = (ntp64 >> 32) * 1000 + ((frac * 1000 + (1 << 31)) >> 32);
            assert_eq!(rounded, ms);
        }
        assert_eq!(ntp64_from_ms(NtpMs(4_006_361_990_000)) >> 32, 0xeecc_3b86);
    }
}
