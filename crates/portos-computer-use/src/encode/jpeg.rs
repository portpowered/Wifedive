//! A baseline JPEG encoder: YCbCr with 4:2:0 chroma, the standard
//! quantisation tables scaled by quality as libjpeg does, and the standard
//! Huffman tables. Screen captures come out several times smaller than PNG,
//! which keeps a busy window well inside the inline media limit.

/// Natural-order index of each zig-zag position.
const ZIGZAG: [usize; 64] = [
    0, 1, 8, 16, 9, 2, 3, 10, 17, 24, 32, 25, 18, 11, 4, 5, 12, 19, 26, 33, 40, 48, 41, 34, 27, 20, 13, 6, 7, 14, 21, 28, 35, 42, 49, 56,
    57, 50, 43, 36, 29, 22, 15, 23, 30, 37, 44, 51, 58, 59, 52, 45, 38, 31, 39, 46, 53, 60, 61, 54, 47, 55, 62, 63,
];

/// ITU T.81 Annex K.1, natural order.
const LUMA_Q: [u16; 64] = [
    16, 11, 10, 16, 24, 40, 51, 61, 12, 12, 14, 19, 26, 58, 60, 55, 14, 13, 16, 24, 40, 57, 69, 56, 14, 17, 22, 29, 51, 87, 80, 62, 18, 22,
    37, 56, 68, 109, 103, 77, 24, 35, 55, 64, 81, 104, 113, 92, 49, 64, 78, 87, 103, 121, 120, 101, 72, 92, 95, 98, 112, 100, 103, 99,
];
const CHROMA_Q: [u16; 64] = [
    17, 18, 24, 47, 99, 99, 99, 99, 18, 21, 26, 66, 99, 99, 99, 99, 24, 26, 56, 99, 99, 99, 99, 99, 47, 66, 99, 99, 99, 99, 99, 99, 99, 99,
    99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99, 99,
];

/// ITU T.81 Annex K.3: code counts by length (1–16 bits), then symbols.
const DC_LUMA: ([u8; 16], &[u8]) = ([0, 1, 5, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0, 0, 0], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
const DC_CHROMA: ([u8; 16], &[u8]) = ([0, 3, 1, 1, 1, 1, 1, 1, 1, 1, 1, 0, 0, 0, 0, 0], &[0, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11]);
const AC_LUMA: ([u8; 16], &[u8]) = (
    [0, 2, 1, 3, 3, 2, 4, 3, 5, 5, 4, 4, 0, 0, 1, 0x7d],
    &[
        0x01, 0x02, 0x03, 0x00, 0x04, 0x11, 0x05, 0x12, 0x21, 0x31, 0x41, 0x06, 0x13, 0x51, 0x61, 0x07, 0x22, 0x71, 0x14, 0x32, 0x81, 0x91,
        0xa1, 0x08, 0x23, 0x42, 0xb1, 0xc1, 0x15, 0x52, 0xd1, 0xf0, 0x24, 0x33, 0x62, 0x72, 0x82, 0x09, 0x0a, 0x16, 0x17, 0x18, 0x19, 0x1a,
        0x25, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x34, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a, 0x53,
        0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78, 0x79,
        0x7a, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3, 0xa4, 0xa5,
        0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7, 0xc8, 0xc9,
        0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe1, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf1, 0xf2,
        0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ],
);
const AC_CHROMA: ([u8; 16], &[u8]) = (
    [0, 2, 1, 2, 4, 4, 3, 4, 7, 5, 4, 4, 0, 1, 2, 0x77],
    &[
        0x00, 0x01, 0x02, 0x03, 0x11, 0x04, 0x05, 0x21, 0x31, 0x06, 0x12, 0x41, 0x51, 0x07, 0x61, 0x71, 0x13, 0x22, 0x32, 0x81, 0x08, 0x14,
        0x42, 0x91, 0xa1, 0xb1, 0xc1, 0x09, 0x23, 0x33, 0x52, 0xf0, 0x15, 0x62, 0x72, 0xd1, 0x0a, 0x16, 0x24, 0x34, 0xe1, 0x25, 0xf1, 0x17,
        0x18, 0x19, 0x1a, 0x26, 0x27, 0x28, 0x29, 0x2a, 0x35, 0x36, 0x37, 0x38, 0x39, 0x3a, 0x43, 0x44, 0x45, 0x46, 0x47, 0x48, 0x49, 0x4a,
        0x53, 0x54, 0x55, 0x56, 0x57, 0x58, 0x59, 0x5a, 0x63, 0x64, 0x65, 0x66, 0x67, 0x68, 0x69, 0x6a, 0x73, 0x74, 0x75, 0x76, 0x77, 0x78,
        0x79, 0x7a, 0x82, 0x83, 0x84, 0x85, 0x86, 0x87, 0x88, 0x89, 0x8a, 0x92, 0x93, 0x94, 0x95, 0x96, 0x97, 0x98, 0x99, 0x9a, 0xa2, 0xa3,
        0xa4, 0xa5, 0xa6, 0xa7, 0xa8, 0xa9, 0xaa, 0xb2, 0xb3, 0xb4, 0xb5, 0xb6, 0xb7, 0xb8, 0xb9, 0xba, 0xc2, 0xc3, 0xc4, 0xc5, 0xc6, 0xc7,
        0xc8, 0xc9, 0xca, 0xd2, 0xd3, 0xd4, 0xd5, 0xd6, 0xd7, 0xd8, 0xd9, 0xda, 0xe2, 0xe3, 0xe4, 0xe5, 0xe6, 0xe7, 0xe8, 0xe9, 0xea, 0xf2,
        0xf3, 0xf4, 0xf5, 0xf6, 0xf7, 0xf8, 0xf9, 0xfa,
    ],
);

/// Canonical Huffman codes, `(code, length)` by symbol.
struct Codes([(u16, u8); 256]);

impl Codes {
    fn new((counts, symbols): ([u8; 16], &[u8])) -> Self {
        let mut out = [(0u16, 0u8); 256];
        let (mut code, mut k) = (0u16, 0usize);
        for (i, &n) in counts.iter().enumerate() {
            for _ in 0..n {
                out[usize::from(symbols[k])] = (code, u8::try_from(i + 1).unwrap_or(16));
                code += 1;
                k += 1;
            }
            code <<= 1;
        }
        Self(out)
    }
}

/// Entropy-coded bits, with a zero byte stuffed after every 0xFF.
struct Bits {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Bits {
    fn put(&mut self, value: u32, len: u32) {
        if len == 0 {
            return;
        }
        self.acc = (self.acc << len) | (value & ((1 << len) - 1));
        self.n += len;
        while self.n >= 8 {
            self.n -= 8;
            let byte = u8::try_from((self.acc >> self.n) & 0xFF).unwrap_or(0);
            self.out.push(byte);
            if byte == 0xFF {
                self.out.push(0);
            }
        }
        self.acc &= (1 << self.n) - 1;
    }

    fn code(&mut self, (code, len): (u16, u8)) {
        self.put(u32::from(code), u32::from(len));
    }

    /// Pads the last byte with one bits.
    fn finish(mut self) -> Vec<u8> {
        if self.n > 0 {
            let pad = 8 - self.n;
            self.put((1 << pad) - 1, pad);
        }
        self.out
    }
}

/// The bit count of `v`'s magnitude, and its JPEG bits (ones' complement
/// for negatives).
fn category(v: i32) -> (u32, u32) {
    let size = 32 - v.unsigned_abs().leading_zeros();
    let bits = if v < 0 { (v - 1).cast_unsigned() } else { v.cast_unsigned() };
    (size, bits & ((1 << size) - 1))
}

/// A quantisation table scaled for `quality` (1–100), as libjpeg scales it.
fn scaled(base: &[u16; 64], quality: u8) -> [u16; 64] {
    let q = u32::from(quality.clamp(1, 100));
    let scale = if q < 50 { 5000 / q } else { 200 - 2 * q };
    base.map(|b| u16::try_from(((u32::from(b) * scale + 50) / 100).clamp(1, 255)).unwrap_or(255))
}

/// The DCT basis: `COS[u][x]` weighs pixel `x` for frequency `u`.
static COS: std::sync::LazyLock<[[f32; 8]; 8]> = std::sync::LazyLock::new(|| {
    std::array::from_fn(|u| {
        let c = if u == 0 { std::f32::consts::FRAC_1_SQRT_2 } else { 1.0 };
        let u = f32::from(u8::try_from(u).unwrap_or(0));
        std::array::from_fn(|x| {
            let x = f32::from(u8::try_from(x).unwrap_or(0));
            0.5 * c * ((2.0 * x + 1.0) * u * std::f32::consts::PI / 16.0).cos()
        })
    })
});

/// Separable 8×8 forward DCT (orthonormal, so the DC term is 8× the mean).
fn fdct(block: &[f32; 64]) -> [f32; 64] {
    let cos = &*COS;
    let mut rows = [0f32; 64];
    for y in 0..8 {
        for u in 0..8 {
            rows[y * 8 + u] = (0..8).map(|x| cos[u][x] * block[y * 8 + x]).sum();
        }
    }
    let mut out = [0f32; 64];
    for v in 0..8 {
        for u in 0..8 {
            out[v * 8 + u] = (0..8).map(|y| cos[v][y] * rows[y * 8 + u]).sum();
        }
    }
    out
}

struct Table {
    quant: [u16; 64],
    dc: Codes,
    ac: Codes,
}

fn encode_block(bits: &mut Bits, block: &[f32; 64], table: &Table, prev_dc: &mut i32) {
    let coef = fdct(block);
    let q: [i32; 64] = std::array::from_fn(|i| {
        let n = ZIGZAG[i];
        // A coefficient is at most 8 × 255 in magnitude, well inside i32.
        #[allow(clippy::cast_possible_truncation)]
        let q = (coef[n] / f32::from(table.quant[n])).round() as i32;
        q
    });
    let (size, value) = category(q[0] - *prev_dc);
    *prev_dc = q[0];
    bits.code(table.dc.0[size as usize]);
    bits.put(value, size);
    let mut run = 0usize;
    for &c in &q[1..] {
        if c == 0 {
            run += 1;
            continue;
        }
        while run > 15 {
            bits.code(table.ac.0[0xF0]);
            run -= 16;
        }
        let (size, value) = category(c);
        bits.code(table.ac.0[(run << 4) | size as usize]);
        bits.put(value, size);
        run = 0;
    }
    if run > 0 {
        bits.code(table.ac.0[0x00]);
    }
}

fn segment(out: &mut Vec<u8>, marker: u8, body: &[u8]) {
    out.extend_from_slice(&[0xFF, marker]);
    out.extend_from_slice(&u16::try_from(body.len() + 2).unwrap_or(u16::MAX).to_be_bytes());
    out.extend_from_slice(body);
}

fn huffman_table(body: &mut Vec<u8>, class_id: u8, (counts, symbols): ([u8; 16], &[u8])) {
    body.push(class_id);
    body.extend_from_slice(&counts);
    body.extend_from_slice(symbols);
}

/// Encodes 8-bit RGB pixels (`width * height * 3` bytes) as a baseline
/// JPEG at `quality` (1–100; 80 keeps text sharp). Both sides must be
/// 1–65535; an empty image is encoded as one black pixel.
#[must_use]
pub fn jpeg_rgb(width: u32, height: u32, rgb: &[u8], quality: u8) -> Vec<u8> {
    let black = [0u8; 3];
    let (w, h, rgb) = if width == 0 || height == 0 || rgb.len() < width as usize * height as usize * 3 {
        (1usize, 1usize, &black[..])
    } else {
        (width.min(65_535) as usize, height.min(65_535) as usize, rgb)
    };
    let luma = Table { quant: scaled(&LUMA_Q, quality), dc: Codes::new(DC_LUMA), ac: Codes::new(AC_LUMA) };
    let chroma = Table { quant: scaled(&CHROMA_Q, quality), dc: Codes::new(DC_CHROMA), ac: Codes::new(AC_CHROMA) };

    let mut out = vec![0xFF, 0xD8];
    segment(&mut out, 0xE0, b"JFIF\0\x01\x01\0\0\x01\0\x01\0\0");
    for (id, table) in [(0u8, &luma.quant), (1, &chroma.quant)] {
        let mut body = vec![id];
        body.extend(ZIGZAG.iter().map(|&n| u8::try_from(table[n]).unwrap_or(255)));
        segment(&mut out, 0xDB, &body);
    }
    let (w16, h16) = (u16::try_from(w).unwrap_or(u16::MAX).to_be_bytes(), u16::try_from(h).unwrap_or(u16::MAX).to_be_bytes());
    segment(&mut out, 0xC0, &[8, h16[0], h16[1], w16[0], w16[1], 3, 1, 0x22, 0, 2, 0x11, 1, 3, 0x11, 1]);
    let mut dht = Vec::new();
    huffman_table(&mut dht, 0x00, DC_LUMA);
    huffman_table(&mut dht, 0x10, AC_LUMA);
    huffman_table(&mut dht, 0x01, DC_CHROMA);
    huffman_table(&mut dht, 0x11, AC_CHROMA);
    segment(&mut out, 0xC4, &dht);
    segment(&mut out, 0xDA, &[3, 1, 0x00, 2, 0x11, 3, 0x11, 0, 63, 0]);

    // Pixels past the edge repeat the last row and column.
    let ycc = |x: usize, y: usize| {
        let i = (y.min(h - 1) * w + x.min(w - 1)) * 3;
        let (r, g, b) = (f32::from(rgb[i]), f32::from(rgb[i + 1]), f32::from(rgb[i + 2]));
        [0.299 * r + 0.587 * g + 0.114 * b, -0.168_736 * r - 0.331_264 * g + 0.5 * b, 0.5 * r - 0.418_688 * g - 0.081_312 * b]
    };
    let mut bits = Bits { out: Vec::with_capacity(w * h / 4), acc: 0, n: 0 };
    let mut dc = [0i32; 3];
    let mut mcu = vec![[0f32; 3]; 256];
    for my in (0..h).step_by(16) {
        for mx in (0..w).step_by(16) {
            for (i, px) in mcu.iter_mut().enumerate() {
                *px = ycc(mx + i % 16, my + i / 16);
            }
            for (bx, by) in [(0, 0), (8, 0), (0, 8), (8, 8)] {
                let block = std::array::from_fn(|i| mcu[(by + i / 8) * 16 + bx + i % 8][0] - 128.0);
                encode_block(&mut bits, &block, &luma, &mut dc[0]);
            }
            for c in 1..3 {
                let block = std::array::from_fn(|i| {
                    let (x, y) = (i % 8 * 2, i / 8 * 2);
                    (mcu[y * 16 + x][c] + mcu[y * 16 + x + 1][c] + mcu[(y + 1) * 16 + x][c] + mcu[(y + 1) * 16 + x + 1][c]) / 4.0
                });
                encode_block(&mut bits, &block, &chroma, &mut dc[c]);
            }
        }
    }
    out.extend(bits.finish());
    out.extend_from_slice(&[0xFF, 0xD9]);
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Every symbol a baseline encoder can emit has a code, and no symbol
    /// is listed twice: a typo in the standard tables would break this.
    #[test]
    fn the_huffman_tables_cover_every_symbol_once() {
        for (counts, symbols) in [AC_LUMA, AC_CHROMA] {
            assert_eq!(counts.iter().map(|&n| usize::from(n)).sum::<usize>(), symbols.len());
            let mut want: Vec<u8> = vec![0x00, 0xF0];
            want.extend((0..16u8).flat_map(|run| (1..=10u8).map(move |size| (run << 4) | size)));
            let mut have = symbols.to_vec();
            have.sort_unstable();
            want.sort_unstable();
            assert_eq!(have, want);
        }
        for (counts, symbols) in [DC_LUMA, DC_CHROMA] {
            assert_eq!(counts.iter().map(|&n| usize::from(n)).sum::<usize>(), symbols.len());
        }
        let mut zz = ZIGZAG.to_vec();
        zz.sort_unstable();
        assert_eq!(zz, (0..64).collect::<Vec<_>>());
    }

    #[test]
    fn categories_follow_the_standard() {
        assert_eq!(category(0), (0, 0));
        assert_eq!(category(1), (1, 1));
        assert_eq!(category(-1), (1, 0));
        assert_eq!(category(5), (3, 5));
        assert_eq!(category(-5), (3, 2));
        assert_eq!(category(1023), (10, 1023));
    }

    #[test]
    fn a_flat_block_has_only_a_dc_term() {
        let c = fdct(&[10.0; 64]);
        assert!((c[0] - 80.0).abs() < 1e-3, "{}", c[0]);
        assert!(c[1..].iter().all(|v| v.abs() < 1e-3));
    }

    #[test]
    fn the_stream_is_well_formed() {
        let px: Vec<u8> = (0..37 * 23 * 3).map(|i| u8::try_from(i * 7 % 256).unwrap()).collect();
        let j = jpeg_rgb(37, 23, &px, 80);
        assert_eq!(&j[..4], &[0xFF, 0xD8, 0xFF, 0xE0]);
        assert_eq!(&j[j.len() - 2..], &[0xFF, 0xD9]);
        // Inside the scan, every 0xFF is stuffed.
        let sos = j.windows(2).position(|w| w == [0xFF, 0xDA]).unwrap();
        let scan = &j[sos + 14..j.len() - 2];
        assert!(scan.windows(2).all(|w| w[0] != 0xFF || w[1] == 0));
        // Higher quality, more bytes.
        assert!(jpeg_rgb(37, 23, &px, 95).len() > jpeg_rgb(37, 23, &px, 30).len());
        assert_eq!(&jpeg_rgb(0, 0, &[], 80)[..2], &[0xFF, 0xD8]);
    }
}
