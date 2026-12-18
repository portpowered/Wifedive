//! Annex-B H.264 as the encoder gives it and as Skydive wants it: NAL
//! splitting, the SPS rewrite to baseline `4200xx` at the level the picture
//! needs, and assembling an access unit with the STIME SEI first.
//!
//! The recorded app stream (plan §2.1) has, per access unit: the STIME SEI,
//! then on IDRs the SPS (header `0x27`, `42 00 <level>`) and PPS (header
//! `0x28`), then the slices. No access-unit delimiter and no other SEI. The
//! level follows the picture size: `1e` (3.0) for 640×360, `1f` (3.1) for
//! 1024×660.

use crate::Size;
use crate::stime::{STIME_NAL_MAX, Stime, unescape};

pub const NAL_SLICE: u8 = 1;
pub const NAL_IDR: u8 = 5;
pub const NAL_SEI: u8 = 6;
pub const NAL_SPS: u8 = 7;
pub const NAL_PPS: u8 = 8;
pub const NAL_AUD: u8 = 9;

/// `profile_idc` 66 (baseline) with no constraint flags, as the recorded
/// app stream has it; the level byte follows.
pub const SPS_PROFILE: [u8; 2] = [0x42, 0x00];
/// `level_idc` of the context picture (1024×660 at 30 fps): 3.1.
pub const CONTEXT_LEVEL: u8 = 0x1f;
/// `level_idc` of the inspect picture (1376×890 at 30 fps): 3.2.
pub const INSPECT_LEVEL: u8 = 0x20;
/// The recorded app's SPS and PPS headers: `nal_ref_idc` 1.
pub const SPS_HEADER: u8 = 0x27;
pub const PPS_HEADER: u8 = 0x28;

/// Why an encoder's output cannot be sent as it is.
#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum NalError {
    #[error("the access unit has no slice")]
    NoSlice,
    #[error("the SPS is profile {0}, not baseline (66)")]
    NotBaseline(u8),
    #[error("the SPS is too short")]
    ShortSps,
}

/// The lowest H.264 level (`level_idc`) whose frame size and macroblock rate
/// limits (Table A-1) take `size` at `fps`; 5.2 if none does.
#[must_use]
pub fn level_for(size: Size, fps: u32) -> u8 {
    // (level_idc, MaxFS in macroblocks, MaxMBPS)
    const LEVELS: [(u8, u64, u64); 15] = [
        (10, 99, 1_485),
        (11, 396, 3_000),
        (12, 396, 6_000),
        (13, 396, 11_880),
        (20, 396, 11_880),
        (21, 792, 19_800),
        (22, 1_620, 20_250),
        (30, 1_620, 40_500),
        (31, 3_600, 108_000),
        (32, 5_120, 216_000),
        (40, 8_192, 245_760),
        (42, 8_704, 522_240),
        (50, 22_080, 589_824),
        (51, 36_864, 983_040),
        (52, 36_864, 2_073_600),
    ];
    let (w, h) = (u64::from(size.width.div_ceil(16)), u64::from(size.height.div_ceil(16)));
    let frame = w * h;
    let rate = frame * u64::from(fps.max(1));
    // Neither side may exceed sqrt(8 × MaxFS) macroblocks.
    LEVELS
        .iter()
        .find(|&&(_, fs, mbps)| frame <= fs && rate <= mbps && w * w <= 8 * fs && h * h <= 8 * fs)
        .map_or(52, |&(level, _, _)| level)
}

/// A NAL unit's type (the low five bits of its header).
#[must_use]
pub fn nal_type(nal: &[u8]) -> u8 {
    nal.first().map_or(0, |h| h & 0x1f)
}

/// The NAL units of an Annex-B buffer, without their start codes. Bytes
/// before the first start code are skipped.
#[must_use]
pub fn nal_units(annex_b: &[u8]) -> NalUnits<'_> {
    NalUnits { data: annex_b, at: find_start(annex_b, 0).map_or(annex_b.len(), |(_, after)| after) }
}

pub struct NalUnits<'a> {
    data: &'a [u8],
    at: usize,
}

impl<'a> Iterator for NalUnits<'a> {
    type Item = &'a [u8];

    fn next(&mut self) -> Option<&'a [u8]> {
        while self.at < self.data.len() {
            let start = self.at;
            let (end, next) = find_start(self.data, start).unwrap_or((self.data.len(), self.data.len()));
            self.at = next;
            let mut nal = &self.data[start..end];
            // trailing_zero_8bits and the leading zero of a 4-byte start code.
            while let [rest @ .., 0] = nal {
                nal = rest;
            }
            if !nal.is_empty() {
                return Some(nal);
            }
        }
        None
    }
}

/// The next `00 00 01` at or after `from`: its position and the position after it.
fn find_start(data: &[u8], from: usize) -> Option<(usize, usize)> {
    let mut i = from;
    while i + 3 <= data.len() {
        if data[i + 2] > 1 {
            i += 3;
        } else if data[i] == 0 && data[i + 1] == 0 && data[i + 2] == 1 {
            return Some((i, i + 3));
        } else {
            i += 1;
        }
    }
    None
}

/// Rewrites an SPS in place to `4200<level>` with header `0x27`. Only the
/// constraint flags and the level change, which leaves the rest of the SPS
/// parsing the same; a non-baseline SPS is refused, because its profile
/// changes how the rest is read. `level` should come from [`level_for`].
pub fn normalise_sps(nal: &mut [u8], level: u8) -> Result<(), NalError> {
    if nal.len() < 5 {
        return Err(NalError::ShortSps);
    }
    if nal[1] != SPS_PROFILE[0] {
        return Err(NalError::NotBaseline(nal[1]));
    }
    nal[0] = SPS_HEADER;
    nal[1..3].copy_from_slice(&SPS_PROFILE);
    nal[3] = level;
    Ok(())
}

/// What [`write_access_unit`] wrote.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuInfo {
    /// It holds an IDR slice.
    pub idr: bool,
    /// It carries an SPS (and so starts a new coded video sequence).
    pub sps: bool,
    pub slices: u32,
    pub len: usize,
}

/// Writes one access unit to `out` (cleared first) as Skydive sends it: the
/// STIME SEI, then the encoder's NAL units in order with the SPS normalised
/// (to `level`),
/// the PPS header normalised, and the encoder's own SEI and access-unit
/// delimiters left out. One copy from the encoder's buffer; allocates only if
/// `out` is too small.
pub fn write_access_unit(encoded: &[u8], stime: &Stime, level: u8, out: &mut Vec<u8>) -> Result<AuInfo, NalError> {
    out.clear();
    out.reserve(encoded.len() + STIME_NAL_MAX);
    stime.write_nal(out);
    let mut info = AuInfo::default();
    for nal in nal_units(encoded) {
        let kind = nal_type(nal);
        if kind == NAL_SEI || kind == NAL_AUD {
            continue;
        }
        out.extend_from_slice(&[0, 0, 0, 1]);
        let at = out.len();
        out.extend_from_slice(nal);
        match kind {
            NAL_SPS => {
                normalise_sps(&mut out[at..], level)?;
                info.sps = true;
            }
            NAL_PPS => out[at] = PPS_HEADER,
            NAL_IDR => {
                info.idr = true;
                info.slices += 1;
            }
            NAL_SLICE => info.slices += 1,
            _ => {}
        }
    }
    if info.slices == 0 {
        return Err(NalError::NoSlice);
    }
    info.len = out.len();
    Ok(info)
}

/// The fields of an SPS the client checks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SpsInfo {
    pub profile_idc: u8,
    pub constraint_flags: u8,
    pub level_idc: u8,
    /// The picture size after cropping.
    pub width: u32,
    pub height: u32,
}

impl SpsInfo {
    /// `profile_idc`, constraint flags and `level_idc` as SDP writes them.
    #[must_use]
    pub fn profile_level_id(&self) -> [u8; 3] {
        [self.profile_idc, self.constraint_flags, self.level_idc]
    }
}

/// Reads an SPS NAL (with its header, emulation prevention in). `None` if
/// it is not an SPS or uses features this reader skips (scaling matrices).
#[must_use]
pub fn parse_sps(nal: &[u8]) -> Option<SpsInfo> {
    if nal_type(nal) != NAL_SPS {
        return None;
    }
    let mut rbsp = [0u8; 256];
    let len = unescape(nal.get(1..)?, &mut rbsp)?;
    let mut r = Bits { data: &rbsp[..len], bit: 24 };
    let (profile_idc, constraint_flags, level_idc) = (*rbsp.first()?, *rbsp.get(1)?, *rbsp.get(2)?);
    r.ue()?; // seq_parameter_set_id
    let mut chroma_format_idc = 1;
    if matches!(profile_idc, 100 | 110 | 122 | 244 | 44 | 83 | 86 | 118 | 128 | 138 | 139 | 134 | 135) {
        chroma_format_idc = r.ue()?;
        if chroma_format_idc == 3 {
            r.bit()?; // separate_colour_plane_flag
        }
        r.ue()?; // bit_depth_luma_minus8
        r.ue()?; // bit_depth_chroma_minus8
        r.bit()?; // qpprime_y_zero_transform_bypass_flag
        if r.bit()? == 1 {
            return None; // seq_scaling_matrix_present_flag: not read here
        }
    }
    r.ue()?; // log2_max_frame_num_minus4
    match r.ue()? {
        0 => {
            r.ue()?; // log2_max_pic_order_cnt_lsb_minus4
        }
        1 => {
            r.bit()?;
            r.se()?;
            r.se()?;
            for _ in 0..r.ue()? {
                r.se()?;
            }
        }
        _ => {}
    }
    r.ue()?; // max_num_ref_frames
    r.bit()?; // gaps_in_frame_num_value_allowed_flag
    let width_mbs = r.ue()? + 1;
    let height_units = r.ue()? + 1;
    let frame_mbs_only = r.bit()?;
    if frame_mbs_only == 0 {
        r.bit()?; // mb_adaptive_frame_field_flag
    }
    r.bit()?; // direct_8x8_inference_flag
    let (mut crop_x, mut crop_y) = (0, 0);
    if r.bit()? == 1 {
        let (left, right, top, bottom) = (r.ue()?, r.ue()?, r.ue()?, r.ue()?);
        let (unit_x, unit_y) = match chroma_format_idc {
            0 => (1, 2 - frame_mbs_only),
            1 => (2, 2 * (2 - frame_mbs_only)),
            2 => (2, 2 - frame_mbs_only),
            _ => (1, 2 - frame_mbs_only),
        };
        crop_x = unit_x * (left + right);
        crop_y = unit_y * (top + bottom);
    }
    let width = (width_mbs * 16).checked_sub(crop_x)?;
    let height = (height_units * 16 * (2 - frame_mbs_only)).checked_sub(crop_y)?;
    Some(SpsInfo { profile_idc, constraint_flags, level_idc, width, height })
}

/// A big-endian bit reader over an RBSP.
struct Bits<'a> {
    data: &'a [u8],
    bit: usize,
}

impl Bits<'_> {
    fn bit(&mut self) -> Option<u32> {
        let byte = *self.data.get(self.bit / 8)?;
        let b = (byte >> (7 - self.bit % 8)) & 1;
        self.bit += 1;
        Some(u32::from(b))
    }

    fn ue(&mut self) -> Option<u32> {
        let mut zeros = 0;
        while self.bit()? == 0 {
            zeros += 1;
            if zeros > 31 {
                return None;
            }
        }
        let mut value = 0u32;
        for _ in 0..zeros {
            value = (value << 1) | self.bit()?;
        }
        Some((1u32 << zeros) - 1 + value)
    }

    fn se(&mut self) -> Option<i64> {
        let k = i64::from(self.ue()?);
        Some(if k % 2 == 1 { (k + 1) / 2 } else { -(k / 2) })
    }
}

/// The cropped picture in a self-contained inspect access unit. Both parameter sets must
/// precede the first slice. A context decoder may still have a different pair installed.
#[must_use]
pub fn inspect_picture(annex_b: &[u8]) -> Option<Size> {
    let mut picture = None;
    let mut pps = false;
    for nal in nal_units(annex_b) {
        match nal_type(nal) {
            NAL_SPS => {
                let sps = parse_sps(nal)?;
                picture = Some(Size::new(sps.width, sps.height));
                pps = false;
            }
            NAL_PPS => pps = nal.len() > 1,
            NAL_IDR if pps && nal.len() > 1 => return picture,
            NAL_SLICE | NAL_IDR => return None,
            _ => {}
        }
    }
    None
}

/// What a finished access unit holds, for checks and tests.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AuSummary {
    /// The first NAL unit is a STIME SEI.
    pub stime_first: bool,
    pub stime: Option<Stime>,
    pub sps: Option<SpsInfo>,
    pub idr: bool,
    pub slices: u32,
    /// SEI NAL units, the STIME one included.
    pub seis: u32,
}

#[must_use]
pub fn summarize(au: &[u8]) -> AuSummary {
    let mut s = AuSummary::default();
    for (i, nal) in nal_units(au).enumerate() {
        match nal_type(nal) {
            NAL_SEI => {
                s.seis += 1;
                let stime = Stime::parse_nal(nal);
                if i == 0 && stime.is_some() {
                    s.stime_first = true;
                }
                s.stime = s.stime.or(stime);
            }
            NAL_SPS => s.sps = parse_sps(nal),
            NAL_IDR => {
                s.idr = true;
                s.slices += 1;
            }
            NAL_SLICE => s.slices += 1,
            _ => {}
        }
    }
    s
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::stime::hex;

    /// SPS and PPS of the recorded real-app stream (1024×660, then 640×360).
    const RECORDED_SPS: &str = "2742001f898a380800abf3cdc0808081e10084f0";
    const RECORDED_SPS_SMALL: &str = "2742001eab405017fca8";
    const RECORDED_PPS: &str = "28ce3c80";

    #[test]
    fn an_inspect_requires_both_parameter_sets_before_its_idr() {
        let sps = format!("000001{RECORDED_SPS}");
        let pps = format!("000001{RECORDED_PPS}");
        let idr = "000001659a";
        for bad in [format!("{sps}{idr}"), format!("{pps}{idr}"), format!("{idr}{sps}{pps}"), format!("{sps}{pps}000001419a")] {
            assert_eq!(inspect_picture(&hex(&bad)), None);
        }
        assert_eq!(inspect_picture(&hex(&format!("{sps}{pps}{idr}"))), Some(Size::new(1024, 660)));
    }

    #[test]
    fn splits_three_and_four_byte_start_codes_and_trailing_zeros() {
        let data = hex("0000000167aa000001680000000165bbcc0000000001");
        let nals: Vec<&[u8]> = nal_units(&data).collect();
        assert_eq!(nals, vec![&hex("67aa")[..], &hex("68")[..], &hex("65bbcc")[..]]);
        assert_eq!(nal_units(&[]).count(), 0);
        assert_eq!(nal_units(&hex("6789")).count(), 0);
        // Emulation-prevented zeros inside a NAL do not split it.
        let data = hex("00000001650000030001");
        assert_eq!(nal_units(&data).collect::<Vec<_>>(), vec![&hex("650000030001")[..]]);
    }

    #[test]
    fn reads_the_recorded_sps_sizes() {
        let sps = parse_sps(&hex(RECORDED_SPS)).unwrap();
        assert_eq!(sps, SpsInfo { profile_idc: 66, constraint_flags: 0, level_idc: 31, width: 1024, height: 660 });
        assert_eq!(sps.profile_level_id(), [0x42, 0x00, CONTEXT_LEVEL]);
        let small = parse_sps(&hex(RECORDED_SPS_SMALL)).unwrap();
        // 40×23 macroblocks, cropped 8 rows at the bottom (worked by hand from the bits).
        assert_eq!((small.width, small.height, small.level_idc), (640, 360, 30));
        // The app's level follows the picture size; ours is the lowest that fits.
        assert_eq!(level_for(Size::new(small.width, small.height), 30), small.level_idc);
        assert_eq!(level_for(Size::new(sps.width, sps.height), 30), sps.level_idc);
        assert_eq!(parse_sps(&hex(RECORDED_PPS)), None);
    }

    #[test]
    fn normalises_a_baseline_sps_and_leaves_the_rest() {
        // The recorded SPS as a typical encoder writes it: header 0x67,
        // constrained baseline (0xc0) at level 3.2.
        let mut sps = hex(RECORDED_SPS);
        sps[0] = 0x67;
        sps[2] = 0xc0;
        sps[3] = 0x20;
        normalise_sps(&mut sps, CONTEXT_LEVEL).unwrap();
        assert_eq!(sps, hex(RECORDED_SPS));
        // Idempotent on the recorded SPS.
        normalise_sps(&mut sps, CONTEXT_LEVEL).unwrap();
        assert_eq!(sps, hex(RECORDED_SPS));
        // The small recorded SPS keeps its own level.
        let mut small = hex(RECORDED_SPS_SMALL);
        small[0] = 0x67;
        small[2] = 0xe0;
        normalise_sps(&mut small, 0x1e).unwrap();
        assert_eq!(small, hex(RECORDED_SPS_SMALL));
        let mut main = hex("674d401fabcd");
        assert_eq!(normalise_sps(&mut main, CONTEXT_LEVEL), Err(NalError::NotBaseline(0x4d)));
        assert_eq!(normalise_sps(&mut [0x67, 0x42], CONTEXT_LEVEL), Err(NalError::ShortSps));
    }

    #[test]
    fn the_level_is_the_lowest_that_fits_size_and_rate() {
        // 1024×660 = 64×42 = 2688 MBs, 80 640 MB/s at 30 fps: 3.1.
        assert_eq!(level_for(crate::CONTEXT_SIZE, 30), CONTEXT_LEVEL);
        // 1376×890 = 86×56 = 4816 MBs (> 3.1's 3600), 144 480 MB/s: 3.2.
        assert_eq!(level_for(crate::INSPECT_SIZE, 30), INSPECT_LEVEL);
        assert_eq!(level_for(Size::new(640, 360), 30), 0x1e);
        assert_eq!(level_for(Size::new(1920, 1080), 30), 40);
        assert_eq!(level_for(Size::new(1920, 1080), 60), 42);
        assert_eq!(level_for(Size::new(176, 144), 15), 10);
        // Too wide for 3.1's sqrt(8 × 3600) = 169 MBs a side, though few MBs.
        assert_eq!(level_for(Size::new(16 * 180, 16), 30), 32);
        assert_eq!(level_for(Size::new(16_384, 16_384), 60), 52);
    }

    #[test]
    fn assembles_an_idr_access_unit_like_the_app() {
        let stime = Stime { ntp64: 0xeecc_3b86_7c0d_716d, capture_us: 0x03d7_d689, source_us: 0x03d7_c6ed };
        // What an MF encoder emits: an AUD, its own SEI, SPS (0x67, 42c028), PPS (0x68), IDR.
        let mut sps = hex(RECORDED_SPS);
        sps[0] = 0x67;
        sps[2] = 0xc0;
        sps[3] = 0x28;
        let mut encoded = hex("0000000109f0000000010605011122");
        encoded.extend_from_slice(&[0, 0, 0, 1]);
        encoded.extend_from_slice(&sps);
        encoded.extend_from_slice(&hex("0000000168ce3c80000001658884"));
        let mut out = Vec::with_capacity(4096);
        let cap = out.capacity();
        let info = write_access_unit(&encoded, &stime, CONTEXT_LEVEL, &mut out).unwrap();
        assert_eq!(info, AuInfo { idr: true, sps: true, slices: 1, len: out.len() });
        assert_eq!(out.capacity(), cap, "no reallocation");
        let mut expected = vec![0, 0, 0, 1];
        expected.extend(hex("060528768bb58b6d65473fa68d5354494d4503eecc3b867c0d716d00000300000303d7d68900000300000303d7c6ed80"));
        expected.extend([0, 0, 0, 1]);
        expected.extend(hex(RECORDED_SPS));
        expected.extend([0, 0, 0, 1]);
        expected.extend(hex(RECORDED_PPS));
        expected.extend(hex("00000001658884"));
        assert_eq!(out, expected);
        let summary = summarize(&out);
        assert!(summary.stime_first && summary.idr);
        assert_eq!(summary.seis, 1);
        assert_eq!(summary.stime, Some(stime));
        assert_eq!(summary.sps.map(|s| (s.width, s.height)), Some((1024, 660)));
    }

    #[test]
    fn a_delta_frame_gets_the_sei_and_no_parameter_sets() {
        let stime = Stime { ntp64: 1, capture_us: 2, source_us: 3 };
        let mut out = Vec::new();
        let info = write_access_unit(&hex("000001419a0102"), &stime, CONTEXT_LEVEL, &mut out).unwrap();
        assert_eq!(info, AuInfo { idr: false, sps: false, slices: 1, len: out.len() });
        let s = summarize(&out);
        assert!(s.stime_first && !s.idr && s.sps.is_none());
        assert_eq!(write_access_unit(&hex("0000000167"), &stime, CONTEXT_LEVEL, &mut out), Err(NalError::ShortSps));
        assert_eq!(write_access_unit(&hex("00000001068001"), &stime, CONTEXT_LEVEL, &mut out), Err(NalError::NoSlice));
    }
}
