//! Synthetic media for M1: enough video and audio for the server to start
//! a session, written by hand so no encoder is needed (the real encoder,
//! Media Foundation, is W6).
//!
//! The server sends `session.created` only once video RTP flows, and the
//! app's stream has a shape the server's decoder is known to accept: SPS `42001f` (NAL
//! header `0x27`), PPS `0x28`, and an STIME SEI first in every access unit.
//! [`StillPicture`] makes that stream for one mid-grey picture: an IDR
//! whose every macroblock is `I_16x16` DC-predicted with no residual (so
//! every sample is 128), then P pictures that skip every macroblock.
//!
//! Each access unit is Annex B. The first NAL unit is a STAP-A (RFC 6184
//! §5.7.1) holding the SEI, and for a keyframe the SPS and PPS, as the app
//! sends them; str0m passes a ready STAP-A through as one RTP packet.

/// The STIME SEI's `user_data_unregistered` UUID.
pub const STIME_UUID: [u8; 16] = [0x76, 0x8b, 0xb5, 0x8b, 0x6d, 0x65, 0x47, 0x3f, 0xa6, 0x8d, 0x53, 0x54, 0x49, 0x4d, 0x45, 0x03];
/// The gap the app leaves between the SEI's two microsecond clocks
/// (median of the recorded streams).
pub const STIME_CLOCK_GAP_US: u64 = 5391;
/// One 20 ms Opus frame of silence (CELT, full band), as WebRTC sends.
pub const OPUS_SILENCE: [u8; 3] = [0xf8, 0xff, 0xfe];
/// Frames per second the app sends at most.
pub const FRAME_RATE: u32 = 30;
/// The STIME SEI payload: the UUID and three 64-bit times.
const STIME_PAYLOAD_LEN: usize = 40;

const START_CODE: [u8; 4] = [0, 0, 0, 1];
const NAL_SEI: u8 = 0x06;
const NAL_SPS: u8 = 0x27; // nal_ref_idc 1, type 7, as the app
const NAL_PPS: u8 = 0x28; // nal_ref_idc 1, type 8
const NAL_IDR: u8 = 0x65; // nal_ref_idc 3, type 5
const NAL_P: u8 = 0x41; // nal_ref_idc 2, type 1
const STAP_A: u8 = 24;
const LOG2_MAX_FRAME_NUM: u32 = 8;
/// A keyframe every this many seconds.
const KEYFRAME_SECONDS: u32 = 4;
/// NTP milliseconds in a second.
const MS_PER_S: u64 = 1_000;

/// An RBSP being written bit by bit (H.264 §7.2).
#[derive(Default)]
struct Bits {
    bytes: Vec<u8>,
    current: u8,
    used: u8,
}

impl Bits {
    fn bit(&mut self, b: bool) {
        self.current = (self.current << 1) | u8::from(b);
        self.used += 1;
        if self.used == 8 {
            self.bytes.push(self.current);
            self.current = 0;
            self.used = 0;
        }
    }

    /// `u(n)`: `value`'s low `n` bits, most significant first.
    fn u(&mut self, n: u32, value: u64) {
        for i in (0..n).rev() {
            self.bit((value >> i) & 1 == 1);
        }
    }

    /// `ue(v)`: unsigned Exp-Golomb.
    fn ue(&mut self, v: u32) {
        let x = u64::from(v) + 1;
        let len = 64 - x.leading_zeros();
        self.u(len - 1, 0);
        self.u(len, x);
    }

    /// `se(v)`: signed Exp-Golomb.
    fn se(&mut self, v: i32) {
        let mapped = if v > 0 { v.unsigned_abs() * 2 - 1 } else { v.unsigned_abs() * 2 };
        self.ue(mapped);
    }

    /// `rbsp_trailing_bits()`: a one, then zeros to the byte boundary.
    fn finish(mut self) -> Vec<u8> {
        self.bit(true);
        while self.used != 0 {
            self.bit(false);
        }
        self.bytes
    }
}

/// RBSP to EBSP: an emulation-prevention byte after any two zeros that a
/// byte of 0–3 follows (H.264 §7.4.1).
#[must_use]
pub fn ebsp(rbsp: &[u8]) -> Vec<u8> {
    let mut out = Vec::with_capacity(rbsp.len() + rbsp.len() / 64);
    let mut zeros = 0;
    for &b in rbsp {
        if zeros >= 2 && b <= 3 {
            out.push(3);
            zeros = 0;
        }
        out.push(b);
        zeros = if b == 0 { zeros + 1 } else { 0 };
    }
    out
}

fn nal(header: u8, rbsp: &[u8]) -> Vec<u8> {
    let mut out = vec![header];
    out.extend(ebsp(rbsp));
    out
}

/// The STIME SEI NAL unit (no start code) for a picture captured at
/// `capture_ntp_ms`, with the capture clock at `clock_us` microseconds.
#[must_use]
pub fn stime_sei(capture_ntp_ms: u64, clock_us: u64) -> Vec<u8> {
    let seconds = capture_ntp_ms / MS_PER_S;
    let fraction = ((capture_ntp_ms % MS_PER_S) << 32) / MS_PER_S;
    let mut payload = Vec::with_capacity(STIME_PAYLOAD_LEN);
    payload.extend_from_slice(&STIME_UUID);
    payload.extend_from_slice(&(((seconds & 0xffff_ffff) << 32) | (fraction & 0xffff_ffff)).to_be_bytes());
    payload.extend_from_slice(&clock_us.to_be_bytes());
    payload.extend_from_slice(&clock_us.saturating_sub(STIME_CLOCK_GAP_US).to_be_bytes());
    let mut rbsp = vec![5, 40]; // user_data_unregistered, 40 bytes
    rbsp.extend(payload);
    rbsp.push(0x80);
    nal(NAL_SEI, &rbsp)
}

/// RFC 6184 STAP-A of `units`: F 0, NRI the largest of theirs.
fn stap_a(units: &[&[u8]]) -> Vec<u8> {
    let nri = units.iter().map(|u| u.first().copied().unwrap_or(0) & 0x60).max().unwrap_or(0);
    let mut out = vec![nri | STAP_A];
    for unit in units {
        let len = u16::try_from(unit.len()).unwrap_or(u16::MAX);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(unit);
    }
    out
}

/// One grey picture, over and over: an IDR when asked or every
/// `keyframe_interval` pictures, P pictures of skipped macroblocks between.
pub struct StillPicture {
    width_mbs: u32,
    height_mbs: u32,
    sps: Vec<u8>,
    pps: Vec<u8>,
    keyframe_interval: u32,
    since_keyframe: u32,
    frame_num: u32,
    idr_pic_id: u32,
    want_keyframe: bool,
}

impl StillPicture {
    /// A `width`×`height` picture (cropped from whole macroblocks).
    #[must_use]
    pub fn new(width: u32, height: u32) -> StillPicture {
        let width_mbs = width.div_ceil(16).max(1);
        let height_mbs = height.div_ceil(16).max(1);
        // Crop units are 2 samples in 4:2:0.
        let crop_right = (width_mbs * 16 - width) / 2;
        let crop_bottom = (height_mbs * 16 - height) / 2;
        StillPicture {
            width_mbs,
            height_mbs,
            sps: nal(NAL_SPS, &sps_rbsp(width_mbs, height_mbs, crop_right, crop_bottom)),
            pps: nal(NAL_PPS, &pps_rbsp()),
            keyframe_interval: FRAME_RATE * KEYFRAME_SECONDS,
            since_keyframe: 0,
            frame_num: 0,
            idr_pic_id: 0,
            want_keyframe: true,
        }
    }

    /// The SPS NAL unit (no start code).
    #[must_use]
    pub fn sps(&self) -> &[u8] {
        &self.sps
    }

    /// The next picture is an IDR (a PLI or FIR came).
    pub fn request_keyframe(&mut self) {
        self.want_keyframe = true;
    }

    /// The next picture's NAL units (no start codes) in the app's order:
    /// SEI, then SPS, PPS and the IDR slice, or the P slice. And whether it
    /// is a keyframe.
    pub fn next_units(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<Vec<u8>>, bool) {
        let sei = stime_sei(capture_ntp_ms, clock_us);
        let keyframe = self.want_keyframe || self.since_keyframe >= self.keyframe_interval;
        if keyframe {
            self.want_keyframe = false;
            self.since_keyframe = 1;
            self.frame_num = 1;
            let idr = nal(NAL_IDR, &idr_rbsp(self.width_mbs * self.height_mbs, self.idr_pic_id));
            self.idr_pic_id = (self.idr_pic_id + 1) % 2;
            (vec![sei, self.sps.clone(), self.pps.clone(), idr], true)
        } else {
            self.since_keyframe += 1;
            let p = nal(NAL_P, &p_skip_rbsp(self.width_mbs * self.height_mbs, self.frame_num));
            self.frame_num = (self.frame_num + 1) % (1 << LOG2_MAX_FRAME_NUM);
            (vec![sei, p], false)
        }
    }

    /// The next access unit as the app puts it on RTP, Annex B framed: one
    /// STAP-A of the SEI and the SPS and PPS (keyframe) or the P slice,
    /// then the IDR slice on its own (it is fragmented). And whether it is
    /// a keyframe.
    pub fn next_access_unit(&mut self, capture_ntp_ms: u64, clock_us: u64) -> (Vec<u8>, bool) {
        let (units, keyframe) = self.next_units(capture_ntp_ms, clock_us);
        let mut out = Vec::new();
        let (aggregated, alone) = if keyframe { units.split_at(3) } else { units.split_at(2) };
        let refs: Vec<&[u8]> = aggregated.iter().map(Vec::as_slice).collect();
        out.extend_from_slice(&START_CODE);
        out.extend(stap_a(&refs));
        for unit in alone {
            out.extend_from_slice(&START_CODE);
            out.extend_from_slice(unit);
        }
        (out, keyframe)
    }
}

/// `units` as a plain Annex B stream (what a file or a decoder takes).
#[must_use]
pub fn annex_b(units: &[Vec<u8>]) -> Vec<u8> {
    let mut out = Vec::new();
    for unit in units {
        out.extend_from_slice(&START_CODE);
        out.extend_from_slice(unit);
    }
    out
}

/// Baseline profile (66), no constraint flags, level 3.1: `42001f`.
fn sps_rbsp(width_mbs: u32, height_mbs: u32, crop_right: u32, crop_bottom: u32) -> Vec<u8> {
    let mut b = Bits::default();
    b.u(8, 66); // profile_idc
    b.u(8, 0); // constraint_set0..5 flags, reserved
    b.u(8, 31); // level_idc
    b.ue(0); // seq_parameter_set_id
    b.ue(LOG2_MAX_FRAME_NUM - 4); // log2_max_frame_num_minus4
    b.ue(2); // pic_order_cnt_type: from frame_num, no POC in slices
    b.ue(1); // max_num_ref_frames
    b.bit(false); // gaps_in_frame_num_value_allowed_flag
    b.ue(width_mbs - 1);
    b.ue(height_mbs - 1); // pic_height_in_map_units_minus1
    b.bit(true); // frame_mbs_only_flag
    b.bit(true); // direct_8x8_inference_flag
    let crop = crop_right > 0 || crop_bottom > 0;
    b.bit(crop); // frame_cropping_flag
    if crop {
        b.ue(0);
        b.ue(crop_right);
        b.ue(0);
        b.ue(crop_bottom);
    }
    b.bit(false); // vui_parameters_present_flag
    b.finish()
}

fn pps_rbsp() -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0); // pic_parameter_set_id
    b.ue(0); // seq_parameter_set_id
    b.bit(false); // entropy_coding_mode_flag: CAVLC
    b.bit(false); // bottom_field_pic_order_in_frame_present_flag
    b.ue(0); // num_slice_groups_minus1
    b.ue(0); // num_ref_idx_l0_default_active_minus1
    b.ue(0); // num_ref_idx_l1_default_active_minus1
    b.bit(false); // weighted_pred_flag
    b.u(2, 0); // weighted_bipred_idc
    b.se(0); // pic_init_qp_minus26
    b.se(0); // pic_init_qs_minus26
    b.se(0); // chroma_qp_index_offset
    b.bit(true); // deblocking_filter_control_present_flag
    b.bit(false); // constrained_intra_pred_flag
    b.bit(false); // redundant_pic_cnt_present_flag
    b.finish()
}

/// An IDR slice: every macroblock `I_16x16_2_0_0` (DC prediction, no
/// coded block pattern), so the picture is flat grey.
fn idr_rbsp(macroblocks: u32, idr_pic_id: u32) -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0); // first_mb_in_slice
    b.ue(7); // slice_type: I, all slices
    b.ue(0); // pic_parameter_set_id
    b.u(LOG2_MAX_FRAME_NUM, 0); // frame_num
    b.ue(idr_pic_id);
    b.bit(false); // no_output_of_prior_pics_flag
    b.bit(false); // long_term_reference_flag
    b.se(0); // slice_qp_delta
    b.ue(1); // disable_deblocking_filter_idc: off
    for _ in 0..macroblocks {
        b.ue(3); // mb_type I_16x16_2_0_0
        b.ue(0); // intra_chroma_pred_mode: DC
        b.se(0); // mb_qp_delta
        b.bit(true); // Intra16x16DCLevel coeff_token, nC 0: TotalCoeff 0
    }
    b.finish()
}

/// A P slice that skips every macroblock: the picture repeats.
fn p_skip_rbsp(macroblocks: u32, frame_num: u32) -> Vec<u8> {
    let mut b = Bits::default();
    b.ue(0); // first_mb_in_slice
    b.ue(5); // slice_type: P, all slices
    b.ue(0); // pic_parameter_set_id
    b.u(LOG2_MAX_FRAME_NUM, u64::from(frame_num));
    b.bit(false); // num_ref_idx_active_override_flag
    b.bit(false); // ref_pic_list_modification_flag_l0
    b.bit(false); // adaptive_ref_pic_marking_mode_flag
    b.se(0); // slice_qp_delta
    b.ue(1); // disable_deblocking_filter_idc
    b.ue(macroblocks); // mb_skip_run
    b.finish()
}

/// The NAL units of an Annex B stream (start codes removed).
#[must_use]
pub fn split_annex_b(stream: &[u8]) -> Vec<&[u8]> {
    let mut starts = Vec::new();
    let mut i = 0;
    while i + 3 <= stream.len() {
        if stream[i] == 0 && stream[i + 1] == 0 && stream[i + 2] == 1 {
            starts.push(i + 3);
            i += 3;
        } else {
            i += 1;
        }
    }
    let mut units = Vec::new();
    for (n, &start) in starts.iter().enumerate() {
        let mut end = starts.get(n + 1).map_or(stream.len(), |next| next - 3);
        while end > start && stream[end - 1] == 0 {
            end -= 1;
        }
        units.push(&stream[start..end]);
    }
    units
}

/// The units inside a STAP-A.
#[must_use]
pub fn split_stap_a(unit: &[u8]) -> Vec<&[u8]> {
    let mut out = Vec::new();
    if unit.first().is_none_or(|header| header & 0x1f != STAP_A) {
        return out;
    }
    let mut at = 1;
    while at + 2 <= unit.len() {
        let len = usize::from(u16::from_be_bytes([unit[at], unit[at + 1]]));
        at += 2;
        if at + len > unit.len() {
            break;
        }
        out.push(&unit[at..at + len]);
        at += len;
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bits(f: impl FnOnce(&mut Bits)) -> String {
        let mut b = Bits::default();
        f(&mut b);
        let mut s = String::new();
        for x in &b.bytes {
            for i in (0..8).rev() {
                s.push(if (x >> i) & 1 == 1 { '1' } else { '0' });
            }
        }
        for i in (0..b.used).rev() {
            s.push(if (b.current >> i) & 1 == 1 { '1' } else { '0' });
        }
        s
    }

    /// EBSP to RBSP.
    fn unescape(ebsp: &[u8]) -> Vec<u8> {
        let mut out = Vec::new();
        let mut zeros = 0;
        for &b in ebsp {
            if zeros >= 2 && b == 3 {
                zeros = 0;
                continue;
            }
            out.push(b);
            zeros = if b == 0 { zeros + 1 } else { 0 };
        }
        out
    }

    #[test]
    fn exp_golomb() {
        assert_eq!(bits(|b| b.ue(0)), "1");
        assert_eq!(bits(|b| b.ue(1)), "010");
        assert_eq!(bits(|b| b.ue(3)), "00100");
        assert_eq!(bits(|b| b.ue(7)), "0001000");
        assert_eq!(bits(|b| b.se(0)), "1");
        assert_eq!(bits(|b| b.se(1)), "010");
        assert_eq!(bits(|b| b.se(-1)), "011");
    }

    #[test]
    fn emulation_prevention() {
        assert_eq!(ebsp(&[0, 0, 1, 0, 0, 0, 0, 0, 4]), [0, 0, 3, 1, 0, 0, 3, 0, 0, 3, 0, 4]);
    }

    #[test]
    fn the_sps_is_the_apps() {
        let pic = StillPicture::new(1024, 660);
        assert_eq!(&pic.sps()[..4], &[0x27, 0x42, 0x00, 0x1f]);
    }

    #[test]
    fn stime_sei_layout() {
        let sei = stime_sei(3_975_000_000_250, 10_000_000);
        assert_eq!(&sei[..3], &[0x06, 0x05, 0x28]);
        assert_eq!(&sei[3..19], &STIME_UUID);
        assert_eq!(sei.last(), Some(&0x80));
        let rbsp = unescape(&sei);
        let ntp = u64::from_be_bytes(rbsp[19..27].try_into().unwrap());
        assert_eq!(ntp >> 32, 3_975_000_000);
        assert_eq!(((ntp & 0xffff_ffff) * 1000) >> 32, 250);
        let f1 = u64::from_be_bytes(rbsp[27..35].try_into().unwrap());
        let f2 = u64::from_be_bytes(rbsp[35..43].try_into().unwrap());
        assert_eq!(rbsp.len(), 44);
        assert_eq!((f1, f1 - f2), (10_000_000, STIME_CLOCK_GAP_US));
    }

    #[test]
    fn access_units_have_the_app_layout() {
        let mut pic = StillPicture::new(1024, 660);
        let (key, is_key) = pic.next_access_unit(3_975_000_000_000, 1_000_000);
        assert!(is_key);
        let units = split_annex_b(&key);
        assert_eq!(units.len(), 2);
        assert_eq!(units[0][0] & 0x1f, STAP_A);
        let inner: Vec<u8> = split_stap_a(units[0]).iter().map(|u| u[0]).collect();
        assert_eq!(inner, [NAL_SEI, NAL_SPS, NAL_PPS]);
        assert_eq!(units[1][0], NAL_IDR);
        // 2688 macroblocks of 8 bits, plus the slice header.
        assert!(units[1].len() > 2688 && units[1].len() < 2700, "{}", units[1].len());

        let (p, is_key) = pic.next_access_unit(3_975_000_000_033, 1_033_000);
        assert!(!is_key);
        let units = split_annex_b(&p);
        assert_eq!(units.len(), 1);
        let inner: Vec<u8> = split_stap_a(units[0]).iter().map(|u| u[0]).collect();
        assert_eq!(inner, [NAL_SEI, NAL_P]);

        pic.request_keyframe();
        assert!(pic.next_access_unit(3_975_000_000_066, 1_066_000).1);
    }

    #[test]
    fn no_start_code_hides_in_a_unit() {
        let mut pic = StillPicture::new(1024, 660);
        for n in 0..300u64 {
            let (au, _) = pic.next_access_unit(3_975_000_000_000 + n * 33, n * 33_333);
            for unit in split_annex_b(&au) {
                assert!(!unit.windows(3).any(|w| w[0] == 0 && w[1] == 0 && w[2] <= 2), "frame {n}");
            }
        }
    }
}
