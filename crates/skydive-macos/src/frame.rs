//! A captured picture and the plain arithmetic around it: built and tested on every OS, so the
//! ScreenCaptureKit part stays thin.

use std::time::Instant;

/// One captured picture: `height` rows of `width` BGRA pixels, `stride` bytes apart (ScreenCaptureKit
/// pads rows). `pixels` is borrowed from ScreenCaptureKit's buffer for the callback only: copy what
/// you keep. Its length is at least [`bgra_len`] of the other fields.
#[derive(Debug, Clone, Copy)]
pub struct BgraFrame<'a> {
    pub width: u32,
    pub height: u32,
    pub stride: usize,
    pub pixels: &'a [u8],
    /// When the picture was taken (when ScreenCaptureKit handed it over).
    pub captured: Instant,
}

/// The surface for a display of `width`×`height` pixels: the display's aspect, at most `max`
/// (width, height), even sides and at least 64 pixels a side (the encoder's smallest). Never larger
/// than the display. The same rule as `skydive_windows::place::surface_size`.
#[must_use]
pub fn surface_size(width: u32, height: u32, max: (u32, u32)) -> (u32, u32) {
    let (w, h) = (u64::from(width.max(1)), u64::from(height.max(1)));
    let (mw, mh) = (u64::from(max.0.max(64)), u64::from(max.1.max(64)));
    // The largest scale that fits both sides, never above 1.
    let (sw, sh) = if w * mh <= h * mw {
        let sh = h.min(mh);
        (w * sh / h, sh)
    } else {
        let sw = w.min(mw);
        (sw, h * sw / w)
    };
    let even = |v: u64| u32::try_from(v.max(64) & !1).unwrap_or(u32::MAX - 1);
    (even(sw), even(sh))
}

/// The bytes a `width`×`height` BGRA picture with rows `stride` bytes apart spans: every row but
/// the last in full, then the last row's pixels. `None` for an empty picture, a stride shorter
/// than a row, or a size that overflows.
#[must_use]
pub fn bgra_len(width: u32, height: u32, stride: usize) -> Option<usize> {
    let row = usize::try_from(width).ok()?.checked_mul(4)?;
    let rows = usize::try_from(height).ok()?;
    if row == 0 || rows == 0 || stride < row {
        return None;
    }
    stride.checked_mul(rows - 1)?.checked_add(row)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_retina_display_is_scaled_down_to_fit_and_a_small_one_kept() {
        // A 14-inch MacBook Pro at its default scale: 3024×1964 pixels.
        assert_eq!(surface_size(3024, 1964, (1920, 1080)), (1662, 1080));
        assert_eq!(surface_size(1920, 1080, (1920, 1080)), (1920, 1080));
        assert_eq!(surface_size(1280, 800, (1920, 1080)), (1280, 800), "never scaled up");
        // A portrait (rotated) display keeps its aspect.
        assert_eq!(surface_size(1080, 1920, (1920, 1080)), (606, 1080));
    }

    #[test]
    fn sides_are_even_and_at_least_the_encoders_smallest() {
        let (w, h) = surface_size(2561, 1441, (1001, 1001));
        assert_eq!((w % 2, h % 2), (0, 0));
        assert_eq!(surface_size(10, 10, (1920, 1080)), (64, 64));
        assert_eq!(surface_size(0, 0, (0, 0)), (64, 64));
    }

    #[test]
    fn a_padded_stride_spans_all_but_the_last_rows_padding() {
        // 100 pixels a row (400 bytes) padded to 448, as ScreenCaptureKit aligns rows.
        assert_eq!(bgra_len(100, 3, 448), Some(448 * 2 + 400));
        assert_eq!(bgra_len(100, 1, 400), Some(400));
        assert_eq!(bgra_len(100, 3, 399), None, "a stride shorter than a row");
        assert_eq!(bgra_len(0, 3, 448), None);
        assert_eq!(bgra_len(100, 0, 448), None);
        assert_eq!(bgra_len(u32::MAX, u32::MAX, usize::MAX), None, "overflow");
    }
}
