//! Dependency-free encoders: PNG, JPEG, base64 and RFC 3339 time.

use std::time::{SystemTime, UNIX_EPOCH};

mod jpeg;
pub use jpeg::jpeg_rgb;

/// JPEG quality for captures: text stays readable, a busy 1280×800 window
/// is about 100 KB.
const CAPTURE_QUALITY: u8 = 80;

/// The MIME type of PNG or JPEG bytes.
#[must_use]
pub fn image_mime(bytes: &[u8]) -> &'static str {
    if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) { "image/jpeg" } else { "image/png" }
}

/// Encodes a capture as JPEG small enough to send inline: at the capture
/// quality, else lower quality, else at half the size and again. Returns
/// the size it was encoded at, which input coordinates refer to.
#[must_use]
pub fn fit_image(width: u32, height: u32, rgb: Vec<u8>) -> (u32, u32, Vec<u8>) {
    let fits = |bytes: &[u8]| bytes.len().div_ceil(3) * 4 <= crate::MAX_INLINE_MEDIA;
    let (mut w, mut h, mut rgb) = (width, height, rgb);
    loop {
        for quality in [CAPTURE_QUALITY, 60, 40] {
            let jpeg = jpeg_rgb(w, h, &rgb, quality);
            if fits(&jpeg) || (w <= 64 && h <= 64) {
                return (w, h, jpeg);
            }
        }
        let (tw, th) = ((w / 2).max(1), (h / 2).max(1));
        rgb = shrink(w, h, &rgb, tw, th);
        (w, h) = (tw, th);
    }
}

/// Scales RGB pixels from `sw`×`sh` down to `tw`×`th` by averaging the
/// block of source pixels behind each target pixel.
#[must_use]
pub fn shrink(sw: u32, sh: u32, rgb: &[u8], tw: u32, th: u32) -> Vec<u8> {
    if (tw, th) == (sw, sh) {
        return rgb.to_vec();
    }
    let (sw, sh) = (sw as usize, sh as usize);
    let (tw, th) = (tw as usize, th as usize);
    let mut out = Vec::with_capacity(tw * th * 3);
    for ty in 0..th {
        let (y0, y1) = (ty * sh / th, ((ty + 1) * sh / th).max(ty * sh / th + 1).min(sh));
        for tx in 0..tw {
            let (x0, x1) = (tx * sw / tw, ((tx + 1) * sw / tw).max(tx * sw / tw + 1).min(sw));
            let mut sum = [0u64; 3];
            for y in y0..y1 {
                let row = &rgb[(y * sw + x0) * 3..(y * sw + x1) * 3];
                for px in row.as_chunks::<3>().0 {
                    for c in 0..3 {
                        sum[c] += u64::from(px[c]);
                    }
                }
            }
            let n = ((y1 - y0) * (x1 - x0)).max(1) as u64;
            out.extend(sum.map(|s| u8::try_from(s / n).unwrap_or(u8::MAX)));
        }
    }
    out
}

fn crc32(chunks: &[&[u8]]) -> u32 {
    let mut crc = 0xFFFF_FFFF_u32;
    for data in chunks {
        for &b in *data {
            crc ^= u32::from(b);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
    }
    !crc
}

fn chunk(out: &mut Vec<u8>, kind: [u8; 4], data: &[u8]) {
    let len = u32::try_from(data.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_be_bytes());
    out.extend_from_slice(&kind);
    out.extend_from_slice(data);
    out.extend_from_slice(&crc32(&[&kind, data]).to_be_bytes());
}

/// Encodes 8-bit RGB pixels (`width * height * 3` bytes) as a PNG. Each row
/// gets the PNG filter that leaves the smallest residuals, and the result is
/// compressed with LZ77 and deflate's fixed Huffman codes: far from the best
/// ratio, but screen captures (flat colours, repeated rows) shrink many
/// times over without a compression dependency.
#[must_use]
pub fn png_rgb(width: u32, height: u32, rgb: &[u8]) -> Vec<u8> {
    let raw = filter_rows(width as usize * 3, height as usize, rgb);
    // zlib stream: header (deflate, 32 KiB window, check bits), data, adler32.
    let mut z = vec![0x78, 0x01];
    deflate_fixed(&raw, &mut z);
    let (mut a, mut b) = (1u32, 0u32);
    for &x in &raw {
        a = (a + u32::from(x)) % 65_521;
        b = (b + a) % 65_521;
    }
    z.extend_from_slice(&((b << 16) | a).to_be_bytes());

    let mut out = vec![0x89, b'P', b'N', b'G', b'\r', b'\n', 0x1A, b'\n'];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, 2, 0, 0, 0]); // 8-bit, RGB
    chunk(&mut out, *b"IHDR", &ihdr);
    chunk(&mut out, *b"IDAT", &z);
    chunk(&mut out, *b"IEND", &[]);
    out
}

/// The PNG filter bytes, each row prefixed with the filter (None, Sub, Up or
/// Paeth) whose residuals have the smallest sum of magnitudes.
fn filter_rows(row: usize, height: usize, rgb: &[u8]) -> Vec<u8> {
    const TYPES: [u8; 4] = [0, 1, 2, 4];
    let mut out = Vec::with_capacity((row + 1) * height);
    let zero = vec![0u8; row];
    let mut candidates = [vec![0u8; row], vec![0u8; row], vec![0u8; row], vec![0u8; row]];
    for y in 0..height {
        let cur = &rgb[y * row..(y + 1) * row];
        let up = if y == 0 { &zero[..] } else { &rgb[(y - 1) * row..y * row] };
        for i in 0..row {
            let (a, c) = if i >= 3 { (cur[i - 3], up[i - 3]) } else { (0, 0) };
            let b = up[i];
            candidates[0][i] = cur[i];
            candidates[1][i] = cur[i].wrapping_sub(a);
            candidates[2][i] = cur[i].wrapping_sub(b);
            candidates[3][i] = cur[i].wrapping_sub(paeth(a, b, c));
        }
        let cost = |v: &[u8]| v.iter().map(|x| u64::from(x.cast_signed().unsigned_abs())).sum::<u64>();
        let best = candidates.iter().enumerate().map(|(i, v)| (cost(v), i)).min().map_or(0, |(_, i)| i);
        out.push(TYPES[best]);
        out.extend_from_slice(&candidates[best]);
    }
    out
}

fn paeth(a: u8, b: u8, c: u8) -> u8 {
    let p = i16::from(a) + i16::from(b) - i16::from(c);
    let (pa, pb, pc) = ((p - i16::from(a)).abs(), (p - i16::from(b)).abs(), (p - i16::from(c)).abs());
    if pa <= pb && pa <= pc {
        a
    } else if pb <= pc {
        b
    } else {
        c
    }
}

/// Deflate's bit order: values least-significant bit first, Huffman codes
/// most-significant bit first.
struct BitWriter<'a> {
    out: &'a mut Vec<u8>,
    acc: u64,
    n: u32,
}

impl BitWriter<'_> {
    fn put(&mut self, value: u32, len: u32) {
        self.acc |= u64::from(value) << self.n;
        self.n += len;
        while self.n >= 8 {
            self.out.push(self.acc.to_le_bytes()[0]);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    /// A literal/length symbol in the fixed Huffman code (RFC 1951 §3.2.6).
    fn symbol(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xC0 + s - 280, 8),
        }
    }

    fn finish(self) {
        if self.n > 0 {
            self.out.push(self.acc.to_le_bytes()[0]);
        }
    }
}

const LEN_BASE: [u32; 29] =
    [3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115, 131, 163, 195, 227, 258];
const LEN_EXTRA: [u32; 29] = [0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0];
const DIST_BASE: [u32; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537, 2049, 3073, 4097, 6145, 8193, 12289, 16385,
    24577,
];
const DIST_EXTRA: [u32; 30] = [0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12, 13, 13];

/// One final fixed-Huffman deflate block over `data`, with LZ77 matches
/// found through a hash chain.
fn deflate_fixed(data: &[u8], out: &mut Vec<u8>) {
    const WINDOW: usize = 32_768;
    const HASH_BITS: u32 = 15;
    const MAX_CHAIN: usize = 16;
    /// A match this long is taken without looking further.
    const NICE: usize = 128;
    const NONE: usize = usize::MAX;

    fn hash(data: &[u8], i: usize) -> usize {
        (u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]).wrapping_mul(0x9E37_79B1) >> (32 - HASH_BITS)) as usize
    }
    fn insert(data: &[u8], i: usize, head: &mut [usize], prev: &mut [usize]) {
        if i + 2 < data.len() {
            let h = hash(data, i);
            prev[i % WINDOW] = head[h];
            head[h] = i;
        }
    }

    let mut w = BitWriter { out, acc: 0, n: 0 };
    w.put(1, 1); // final block
    w.put(1, 2); // fixed Huffman codes
    let n = data.len();
    let mut head = vec![NONE; 1 << HASH_BITS];
    let mut prev = vec![NONE; WINDOW];
    let mut i = 0;
    while i < n {
        let (mut best_len, mut best_dist) = (0usize, 0usize);
        if i + 2 < n {
            let max_len = (n - i).min(258);
            let mut cand = head[hash(data, i)];
            let mut chain = 0;
            while cand != NONE && i - cand <= WINDOW && chain < MAX_CHAIN {
                if data[cand + best_len.min(max_len - 1)] == data[i + best_len.min(max_len - 1)] {
                    let len = data[cand..cand + max_len].iter().zip(&data[i..i + max_len]).take_while(|(a, b)| a == b).count();
                    if len > best_len {
                        (best_len, best_dist) = (len, i - cand);
                        if len >= NICE.min(max_len) {
                            break;
                        }
                    }
                }
                let next = prev[cand % WINDOW];
                if next == NONE || next >= cand {
                    break;
                }
                cand = next;
                chain += 1;
            }
        }
        if best_len >= 3 {
            let (len, dist) = (u32::try_from(best_len).unwrap_or(258), u32::try_from(best_dist).unwrap_or(1));
            let li = LEN_BASE.partition_point(|&b| b <= len) - 1;
            w.symbol(257 + u32::try_from(li).unwrap_or(0));
            w.put(len - LEN_BASE[li], LEN_EXTRA[li]);
            let di = DIST_BASE.partition_point(|&b| b <= dist) - 1;
            w.code(u32::try_from(di).unwrap_or(0), 5);
            w.put(dist - DIST_BASE[di], DIST_EXTRA[di]);
            for k in i..i + best_len {
                insert(data, k, &mut head, &mut prev);
            }
            i += best_len;
        } else {
            w.symbol(u32::from(data[i]));
            insert(data, i, &mut head, &mut prev);
            i += 1;
        }
    }
    w.symbol(256);
    w.finish();
}

#[must_use]
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut out = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (u32::from(c[0]) << 16) | (u32::from(*c.get(1).unwrap_or(&0)) << 8) | u32::from(*c.get(2).unwrap_or(&0));
        for i in 0..4 {
            if i <= c.len() {
                out.push(char::from(T[(n >> (18 - 6 * i)) as usize & 63]));
            } else {
                out.push('=');
            }
        }
    }
    out
}

/// `YYYY-MM-DDTHH:MM:SS.mmmZ` for a system time (UTC).
#[must_use]
pub fn rfc3339(t: SystemTime) -> String {
    let d = t.duration_since(UNIX_EPOCH).unwrap_or_default();
    let secs = d.as_secs();
    let days = i64::try_from(secs / 86_400).unwrap_or(0);
    let rem = secs % 86_400;
    // Civil date from days since 1970-01-01 (Howard Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!("{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}.{:03}Z", rem / 3600, rem % 3600 / 60, rem % 60, d.subsec_millis())
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;

    /// Noise is the worst case for JPEG: even this much comes back inside the
    /// inline limit, smaller, and with the size it was encoded at.
    #[test]
    fn a_capture_always_fits_the_inline_limit() {
        let mut seed = 1u32;
        let noise: Vec<u8> = (0..2560 * 1600 * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                u8::try_from(seed >> 24).unwrap_or(0)
            })
            .collect();
        let (w, h, jpeg) = fit_image(2560, 1600, noise);
        assert!(base64(&jpeg).len() <= crate::MAX_INLINE_MEDIA, "{} bytes", jpeg.len());
        assert!(w < 2560 && w * 1600 == h * 2560, "{w}x{h}");
        assert_eq!(image_mime(&jpeg), "image/jpeg");

        // An ordinary window keeps its size.
        let (w, h, _) = fit_image(640, 400, vec![200u8; 640 * 400 * 3]);
        assert_eq!((w, h), (640, 400));
        assert_eq!(image_mime(&png_rgb(1, 1, &[0, 0, 0])), "image/png");
    }

    #[test]
    fn shrinking_averages_each_block() {
        assert_eq!(shrink(2, 1, &[0, 0, 0, 100, 50, 10], 1, 1), vec![50, 25, 5]);
        assert_eq!(shrink(1, 1, &[1, 2, 3], 1, 1), vec![1, 2, 3]);
    }

    #[test]
    fn base64_matches_rfc4648_vectors() {
        for (i, o) in
            [("", ""), ("f", "Zg=="), ("fo", "Zm8="), ("foo", "Zm9v"), ("foob", "Zm9vYg=="), ("fooba", "Zm9vYmE="), ("foobar", "Zm9vYmFy")]
        {
            assert_eq!(base64(i.as_bytes()), o);
        }
    }

    #[test]
    fn crc_matches_known_value() {
        assert_eq!(crc32(&[b"IEND"]), 0xAE42_6082);
    }

    #[test]
    fn png_has_signature_and_chunks() {
        let p = png_rgb(2, 1, &[255, 0, 0, 0, 255, 0]);
        assert_eq!(&p[..8], b"\x89PNG\r\n\x1a\n");
        assert_eq!(&p[12..16], b"IHDR");
        assert!(p.ends_with(&[0xAE, 0x42, 0x60, 0x82]));
    }

    /// Decodes the fixed-Huffman deflate this module writes (RFC 1951).
    fn inflate_fixed(z: &[u8]) -> Vec<u8> {
        let mut pos = 0usize;
        let mut bit = || {
            let b = (z[pos / 8] >> (pos % 8)) & 1;
            pos += 1;
            u32::from(b)
        };
        let bits = |n: u32, bit: &mut dyn FnMut() -> u32| (0..n).fold(0, |v, i| v | (bit() << i));
        let mut out: Vec<u8> = Vec::new();
        assert_eq!(bit(), 1, "one final block");
        assert_eq!(bits(2, &mut bit), 1, "fixed Huffman codes");
        loop {
            let mut code = 0u32;
            let mut sym = None;
            for len in 1..=9 {
                code = (code << 1) | bit();
                sym = match (len, code) {
                    (7, 0..=23) => Some(256 + code),
                    (8, 0x30..=0xBF) => Some(code - 0x30),
                    (8, 0xC0..=0xC7) => Some(280 + code - 0xC0),
                    (9, 0x190..=0x1FF) => Some(144 + code - 0x190),
                    _ => continue,
                };
                break;
            }
            let sym = sym.unwrap_or(u32::MAX);
            match sym {
                0..=255 => out.push(u8::try_from(sym).unwrap_or(0)),
                256 => return out,
                257..=285 => {
                    let i = (sym - 257) as usize;
                    let len = LEN_BASE[i] + bits(LEN_EXTRA[i], &mut bit);
                    let d = (0..5).fold(0, |v, _| (v << 1) | bit()) as usize;
                    let dist = (DIST_BASE[d] + bits(DIST_EXTRA[d], &mut bit)) as usize;
                    for _ in 0..len {
                        out.push(out[out.len() - dist]);
                    }
                }
                _ => return Vec::new(),
            }
        }
    }

    /// The pixels of a PNG this module wrote, decoded and unfiltered.
    fn decode(png: &[u8], width: usize, height: usize) -> Vec<u8> {
        // Signature (8) and IHDR (25), then IDAT: length, type, zlib data.
        let len = u32::from_be_bytes([png[33], png[34], png[35], png[36]]) as usize;
        assert_eq!(&png[37..41], b"IDAT");
        let zlib = &png[41..41 + len];
        let raw = inflate_fixed(&zlib[2..zlib.len() - 4]);
        let row = width * 3;
        assert_eq!(raw.len(), (row + 1) * height);
        let mut px = vec![0u8; row * height];
        for y in 0..height {
            let f = raw[y * (row + 1)];
            for i in 0..row {
                let x = raw[y * (row + 1) + 1 + i];
                let a = if i >= 3 { px[y * row + i - 3] } else { 0 };
                let b = if y > 0 { px[(y - 1) * row + i] } else { 0 };
                let c = if i >= 3 && y > 0 { px[(y - 1) * row + i - 3] } else { 0 };
                px[y * row + i] = x.wrapping_add(match f {
                    0 => 0,
                    1 => a,
                    2 => b,
                    4 => paeth(a, b, c),
                    _ => return Vec::new(),
                });
            }
        }
        px
    }

    #[test]
    fn png_round_trips_and_compresses_flat_images() {
        // A screen-like image: flat panels, a gradient, and noise.
        let (w, h) = (97usize, 61usize);
        let mut seed = 12_345u32;
        let mut px = Vec::with_capacity(w * h * 3);
        for y in 0..h {
            for x in 0..w {
                let p = if y < 20 {
                    [240, 240, 240]
                } else if y < 40 {
                    let v = u8::try_from(x * 2).unwrap_or(255);
                    [v, v / 2, 255 - v]
                } else {
                    seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12_345);
                    seed.to_be_bytes()[..3].try_into().unwrap_or([0; 3])
                };
                px.extend_from_slice(&p);
            }
        }
        let png = png_rgb(97, 61, &px);
        assert_eq!(decode(&png, w, h), px);

        let flat = vec![200u8; 640 * 400 * 3];
        let png = png_rgb(640, 400, &flat);
        assert_eq!(decode(&png, 640, 400), flat);
        assert!(png.len() < flat.len() / 100, "{} bytes", png.len());

        // Empty and one-pixel images are valid too.
        assert_eq!(decode(&png_rgb(1, 1, &[1, 2, 3]), 1, 1), vec![1, 2, 3]);
        assert_eq!(decode(&png_rgb(0, 0, &[]), 0, 0), Vec::<u8>::new());
    }

    #[test]
    fn rfc3339_formats_utc() {
        assert_eq!(rfc3339(UNIX_EPOCH), "1970-01-01T00:00:00.000Z");
        let t = UNIX_EPOCH + Duration::from_millis(1_796_212_800_123);
        assert_eq!(rfc3339(t), "2026-12-02T12:00:00.123Z");
    }
}
