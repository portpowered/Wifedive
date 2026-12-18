//! Base64 (standard alphabet, padded, as Python's `b64decode(validate=True)` accepts).

const fn b64_value(c: u8) -> Option<u8> {
    match c {
        b'A'..=b'Z' => Some(c.wrapping_sub(b'A')),
        b'a'..=b'z' => Some(c.wrapping_sub(b'a').wrapping_add(26)),
        b'0'..=b'9' => Some(c.wrapping_sub(b'0').wrapping_add(52)),
        b'+' => Some(62),
        b'/' => Some(63),
        _ => None,
    }
}

/// Decoded length of padded standard base64; `None` when `s` is not valid.
#[must_use]
pub fn base64_decoded_len(s: &[u8]) -> Option<usize> {
    if s.len().checked_rem(4)? != 0 {
        return None;
    }
    let pad = s.iter().rev().take_while(|c| **c == b'=').count();
    if pad > 2 {
        return None;
    }
    let body = s.get(..s.len().checked_sub(pad)?)?;
    if !body.iter().all(|c| b64_value(*c).is_some()) {
        return None;
    }
    s.len().checked_div(4)?.checked_mul(3)?.checked_sub(pad)
}

/// Decodes padded standard base64 into the front of `out`; returns the number of bytes written.
/// `None` when `s` is not valid base64 or `out` is too short.
#[must_use]
pub fn decode_base64(s: &str, out: &mut [u8]) -> Option<usize> {
    let s = s.as_bytes();
    let len = base64_decoded_len(s)?;
    let dst = out.get_mut(..len)?;
    let mut n = 0usize;
    for quad in s.chunks(4) {
        let mut acc = 0u32;
        let mut have = 0u32;
        for &c in quad {
            if c == b'=' {
                break;
            }
            acc = (acc << 6) | u32::from(b64_value(c)?);
            have = have.checked_add(1)?;
        }
        let bytes = have.saturating_sub(1);
        acc <<= 6u32.checked_mul(4u32.checked_sub(have)?)?;
        for k in 0..bytes {
            let shift = 16u32.checked_sub(k.checked_mul(8)?)?;
            *dst.get_mut(n)? = acc.checked_shr(shift)?.to_le_bytes()[0];
            n = n.checked_add(1)?;
        }
    }
    (n == len).then_some(n)
}

/// Encodes bytes with the standard alphabet and padding (RFC 4648, section 4).
#[must_use]
pub fn encode_base64(bytes: &[u8]) -> String {
    const ABC: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let digit = |n: u8| char::from(ABC.get(usize::from(n & 63)).copied().unwrap_or_default());
    let mut out = String::with_capacity(bytes.len().div_ceil(3).saturating_mul(4));
    for part in bytes.chunks(3) {
        let [a, b, c] = core::array::from_fn(|i| part.get(i).copied().unwrap_or_default());
        out.push(digit(a >> 2));
        out.push(digit((a << 4) | (b >> 4)));
        out.push(if part.len() > 1 { digit((b << 2) | (c >> 6)) } else { '=' });
        out.push(if part.len() > 2 { digit(c) } else { '=' });
    }
    out
}
