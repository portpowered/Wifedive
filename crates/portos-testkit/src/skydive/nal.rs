//! Just enough H.264 Annex B to read what the fake server receives: the NAL
//! unit types of an access unit and the STIME SEI the Skydive app puts first.

/// The STIME SEI's `user_data_unregistered` UUID (the transport crate's
/// `synthetic::STIME_UUID`; a copy so the testkit does not depend on it).
const STIME_UUID: [u8; 16] = [0x76, 0x8b, 0xb5, 0x8b, 0x6d, 0x65, 0x47, 0x3f, 0xa6, 0x8d, 0x53, 0x54, 0x49, 0x4d, 0x45, 0x03];
const NAL_SEI: u8 = 6;

/// The NAL units (without start codes) of an Annex B stream.
fn split(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new(); // (start of the unit, start of its start code)
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i..i + 3] == [0, 0, 1] {
            starts.push((i + 3, i));
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::new();
    for (n, &(begin, _)) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(stream.len(), |&(_, code)| code);
        // A four-byte start code leaves one zero on the previous unit.
        if n + 1 < starts.len() && end > begin && stream[end - 1] == 0 {
            end -= 1;
        }
        if end > begin {
            units.push(&stream[begin..end]);
        }
    }
    units
}

/// NAL unit types in an Annex B access unit.
#[must_use]
pub fn nal_types(au: &[u8]) -> Vec<u8> {
    split(au).iter().filter_map(|u| u.first().map(|b| b & 0x1f)).collect()
}

fn unescape(nal: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(nal.len());
    let mut zeros = 0;
    for &b in nal {
        if zeros >= 2 && b == 3 {
            zeros = 0;
            continue;
        }
        zeros = if b == 0 { zeros + 1 } else { 0 };
        out.push(b);
    }
    out
}

/// The capture time in NTP milliseconds the STIME SEI of `au` carries.
#[must_use]
pub fn stime_ntp_ms(au: &[u8]) -> Option<u64> {
    split(au).into_iter().filter(|u| u.first().is_some_and(|b| b & 0x1f == NAL_SEI)).find_map(|sei| {
        let rbsp = unescape(&sei[1..]);
        // payload type 5, size, UUID, then the 64-bit NTP stamp.
        if rbsp.len() < 26 || rbsp[0] != 5 || rbsp[2..18] != STIME_UUID {
            return None;
        }
        let ntp = u64::from_be_bytes(rbsp[18..26].try_into().ok()?);
        let (seconds, fraction) = (ntp >> 32, ntp & 0xffff_ffff);
        Some(seconds * 1000 + ((fraction * 1000 + (1 << 31)) >> 32))
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn splits_three_and_four_byte_start_codes() {
        let au = [0, 0, 0, 1, 0x06, 9, 9, 0, 0, 1, 0x67, 1, 0, 0, 0, 1, 0x65, 2];
        assert_eq!(nal_types(&au), [6, 7, 5]);
        assert_eq!(split(&au)[1], [0x67, 1]);
    }

    #[test]
    fn reads_a_stime_sei_and_ignores_others() {
        let mut sei = vec![0, 0, 0, 1, 0x06, 5, 40];
        sei.extend_from_slice(&STIME_UUID);
        let ntp = (3_975_000_000u64 << 32) | ((250u64 << 32) / 1000);
        sei.extend_from_slice(&ntp.to_be_bytes());
        sei.extend_from_slice(&[0; 16]);
        sei.push(0x80);
        assert_eq!(stime_ntp_ms(&sei), Some(3_975_000_000_250));
        assert_eq!(stime_ntp_ms(&[0, 0, 0, 1, 0x41, 1, 2]), None);
    }
}
