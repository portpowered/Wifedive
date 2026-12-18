//! [`Manrope`]: `text1` in the brand face, the same on every computer.
//!
//! The face is Manrope semibold (OFL, `assets/OFL.txt`), a static instance of the brand's
//! variable font at weight 600, built into the binary so text looks the same in tests, on the
//! owner's screen and on any Windows install. `ab_glyph` rasterises it to coverage; the renderer
//! tints that coverage with the command's colour (black by default), with no outline. A filled
//! background is drawn only when the model turns `bg` on.

use ab_glyph::{Font, FontRef, Glyph, PxScale, ScaleFont, point};

use crate::text::{BitmapFont, Glyphs, Line, MAX_MASK_BYTES, MAX_MASK_SIDE, Mask};

/// Manrope semibold, instanced from `assets/brand/manrope.woff2` at `wght` 600.
static MANROPE_SEMIBOLD: &[u8] = include_bytes!("../assets/manrope-semibold.ttf");

/// `text1` in Manrope. Falls back to [`BitmapFont`] only if the built-in face fails to load.
#[derive(Debug, Clone)]
pub struct Manrope {
    font: Option<FontRef<'static>>,
}

impl Default for Manrope {
    fn default() -> Self {
        Self { font: FontRef::try_from_slice(MANROPE_SEMIBOLD).ok() }
    }
}

impl Manrope {
    /// Whether the built-in face loaded (it always should; the fallback is for safety only).
    #[must_use]
    pub const fn loaded(&self) -> bool {
        self.font.is_some()
    }
}

impl Glyphs for Manrope {
    fn render(&mut self, text: &str, size: f32) -> Mask {
        if !(size.is_finite() && size > 0.0) {
            return Mask::default();
        }
        match &self.font {
            Some(font) => layout(font, text, size),
            None => BitmapFont.render(text, size),
        }
    }
}

/// Lays `text` out line by line, `size` pixels from ascent to descent, and rasterises it.
#[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation, clippy::cast_sign_loss)] // sizes clamped to the mask's limits first
fn layout(font: &FontRef<'static>, text: &str, size: f32) -> Mask {
    let scaled = font.as_scaled(PxScale::from(size));
    let line_h = (scaled.height() + scaled.line_gap()).max(1.0);
    let max_w = MAX_MASK_SIDE as f32;
    let mut glyphs: Vec<Glyph> = Vec::new();
    let mut widths: Vec<f32> = Vec::new();
    let mut width = 0.0f32;
    let mut lines = 0usize;
    for (row, line) in text.split('\n').enumerate() {
        // Keep within the byte budget and the side limit by dropping whole lines.
        let height = (row as f32 + 1.0) * line_h;
        if height > max_w || (width.max(1.0) * height) as usize > MAX_MASK_BYTES {
            break;
        }
        lines = row + 1;
        let baseline = row as f32 * line_h + scaled.ascent();
        let mut x = 0.0f32;
        let mut prev = None;
        for ch in line.chars() {
            let id = scaled.glyph_id(ch);
            if let Some(prev) = prev {
                x += scaled.kern(prev, id);
            }
            let advance = scaled.h_advance(id);
            if x + advance > max_w {
                break;
            }
            glyphs.push(id.with_scale_and_position(scaled.scale(), point(x, baseline)));
            x += advance;
            prev = Some(id);
        }
        width = width.max(x);
        widths.push(x);
    }
    let (w, h) = (width.ceil() as u32, (lines as f32 * line_h).ceil() as u32);
    if w == 0 || h == 0 {
        return Mask::default();
    }
    let Some(mut mask) = Mask::new(w, h) else { return Mask::default() };
    let last = widths.len().saturating_sub(1);
    mask.set_lines(widths.iter().enumerate().map(|(row, x)| Line {
        top: (row as f32 * line_h).floor() as u32,
        bottom: if row == last { h } else { ((row as f32 + 1.0) * line_h).floor() as u32 },
        width: x.ceil() as u32,
    }));
    for glyph in glyphs {
        let Some(outlined) = font.outline_glyph(glyph) else { continue };
        let bounds = outlined.px_bounds();
        let (left, top) = (bounds.min.x.floor() as i64, bounds.min.y.floor() as i64);
        outlined.draw(|gx, gy, cov| {
            let (x, y) = (left + i64::from(gx), top + i64::from(gy));
            let (Ok(x), Ok(y)) = (usize::try_from(x), u32::try_from(y)) else { return };
            if let Some(c) = mask.row_mut(y).get_mut(x) {
                *c = c.saturating_add((cov.clamp(0.0, 1.0) * f32::from(u8::MAX)).round() as u8);
            }
        });
    }
    mask
}

#[cfg(test)]
mod tests {
    use super::*;

    fn inked(mask: &Mask) -> usize {
        (0..mask.height()).map(|y| mask.row(y).iter().filter(|&&c| c > 0).count()).sum()
    }

    #[test]
    fn the_built_in_face_loads() {
        assert!(Manrope::default().loaded());
    }

    #[test]
    fn text_is_one_line_tall_and_has_soft_edges() {
        let mask = Manrope::default().render("Who is it to?", 16.0);
        assert!((16..=24).contains(&mask.height()), "height {}", mask.height());
        assert!(mask.width() > 60, "width {}", mask.width());
        let partial = (0..mask.height()).flat_map(|y| mask.row(y).to_vec()).filter(|&c| c > 0 && c < u8::MAX).count();
        assert!(partial > 0, "anti-aliased, not a bitmap face");
    }

    #[test]
    fn each_line_adds_a_line_height() {
        let mut font = Manrope::default();
        let one = font.render("Ryan", 16.0);
        let two = font.render("Ryan\nLuke", 16.0);
        assert!(two.height() >= one.height() * 2 - 1 && two.height() <= one.height() * 2 + 1, "{} vs {}", two.height(), one.height());
    }

    #[test]
    fn rendering_is_deterministic() {
        let mut font = Manrope::default();
        assert_eq!(font.render("Client Sim OK", 16.0), font.render("Client Sim OK", 16.0));
        assert!(inked(&font.render("Client Sim OK", 16.0)) > 100);
    }

    #[test]
    fn empty_bad_and_huge_inputs_stay_within_limits() {
        let mut font = Manrope::default();
        assert!(font.render("", 16.0).is_empty());
        assert!(font.render("x", f32::NAN).is_empty());
        assert!(font.render("x", -1.0).is_empty());
        let wide = font.render(&"W".repeat(20_000), 64.0);
        assert!(wide.width() <= MAX_MASK_SIDE && wide.len() <= MAX_MASK_BYTES);
        let tall = font.render(&"W\n".repeat(20_000), 64.0);
        assert!(tall.height() <= MAX_MASK_SIDE && tall.len() <= MAX_MASK_BYTES);
    }
}
