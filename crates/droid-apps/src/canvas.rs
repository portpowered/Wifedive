//! An RGBA8 picture to draw a page on. Whatever falls outside is clipped.

use crate::font;

pub type Color = [u8; 4];
pub type Point = (u32, u32);
/// x, y, width, height.
pub type Rect = (u32, u32, u32, u32);
/// What can be clicked: where, and the command it stands for. The last one drawn is on top.
pub type Hits<C> = Vec<(Rect, C)>;

pub const BG: Color = [16, 23, 32, 255];
pub const CARD: Color = [34, 46, 60, 255];
pub const WHITE: Color = [235, 242, 245, 255];
pub const MUTED: Color = [151, 176, 194, 255];
pub const MINT: Color = [114, 235, 191, 255];
pub const RED: Color = [255, 122, 114, 255];

#[must_use]
pub fn contains((x, y, w, h): Rect, (a, b): Point) -> bool {
    a >= x && a < x.saturating_add(w) && b >= y && b < y.saturating_add(h)
}

/// What `draw` puts under `p`, without a picture to draw on.
pub fn under<C>(p: Point, draw: impl FnOnce(&mut Canvas<'_>) -> Hits<C>) -> Option<C> {
    draw(&mut Canvas::new(&mut [], 0)).into_iter().rev().find(|(r, _)| contains(*r, p)).map(|(_, c)| c)
}

pub struct Canvas<'a> {
    pixels: &'a mut [u8],
    width: u32,
    height: u32,
}

impl<'a> Canvas<'a> {
    /// Draws on `pixels`: rows of `width` RGBA8 pixels.
    pub fn new(pixels: &'a mut [u8], width: u32) -> Self {
        let height = u32::try_from(pixels.len() / 4).unwrap_or(u32::MAX) / width.max(1);
        Self { pixels, width, height }
    }

    pub fn fill(&mut self, (x, y, w, h): Rect, color: Color) {
        let right = self.width.min(x.saturating_add(w));
        if x >= right {
            return;
        }
        for row in y..self.height.min(y.saturating_add(h)) {
            let (from, to) = (self.offset(x, row), self.offset(right, row));
            for p in self.pixels[from..to].as_chunks_mut::<4>().0 {
                *p = color;
            }
        }
    }

    pub fn text(&mut self, (x, y): Point, scale: u32, color: Color, text: &str) {
        font::draw_text(self.pixels, self.width, x, y, scale, color, text);
    }

    pub fn put(&mut self, x: u32, y: u32, color: Color) {
        self.fill((x, y, 1, 1), color);
    }

    /// `text`, cut to the letters that fit in `room` pixels.
    pub fn text_within(&mut self, at: Point, room: u32, scale: u32, color: Color, text: &str) {
        let fits = (room / scale.max(1) + 1) / font::ADVANCE;
        let fit: String = text.chars().take(fits as usize).collect();
        self.text(at, scale, color, &fit);
    }

    /// `text` in the middle of `r`.
    pub fn label(&mut self, r: Rect, scale: u32, color: Color, text: &str) {
        let (x, y, w, h) = r;
        let (tw, th) = (font::text_width(text, scale), font::GLYPH_H * scale);
        self.text((x + w.saturating_sub(tw) / 2, y + h.saturating_sub(th) / 2), scale, color, text);
    }

    /// A flat button; a lit one is filled with `accent`.
    pub fn button(&mut self, r: Rect, label: &str, lit: Option<Color>) {
        self.fill(r, lit.unwrap_or(CARD));
        self.label(r, 2, if lit.is_some() { BG } else { WHITE }, label);
    }

    /// A picture of `size` RGBA8 pixels, stretched over `r`.
    pub fn picture(&mut self, (x, y, w, h): Rect, rgba: &[u8], (sw, sh): Point) {
        for j in 0..h.min(self.height.saturating_sub(y)) {
            for i in 0..w.min(self.width.saturating_sub(x)) {
                let from = (((j * sh / h) as usize) * sw as usize + (i * sw / w) as usize) * 4;
                let to = self.offset(x + i, y + j);
                self.pixels[to..to + 4].copy_from_slice(&rgba[from..from + 4]);
            }
        }
    }

    /// A line two pixels wide.
    pub fn line(&mut self, a: Point, b: Point, color: Color) {
        let clip = |(x, y): Point| (x.min(self.width), y.min(self.height));
        let (a, b) = (clip(a), clip(b));
        let steps = a.0.abs_diff(b.0).max(a.1.abs_diff(b.1)).max(1);
        for t in 0..=steps {
            let x = (b.0 * t + a.0 * (steps - t)) / steps;
            let y = (b.1 * t + a.1 * (steps - t)) / steps;
            self.fill((x, y, 2, 1), color);
        }
    }

    fn offset(&self, x: u32, y: u32) -> usize {
        (y as usize * self.width as usize + x as usize) * 4
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn drawing_past_the_edge_is_clipped() {
        let mut px = vec![0; 10 * 6 * 4];
        let mut c = Canvas::new(&mut px, 10);
        c.fill((8, 4, 50, 50), WHITE);
        c.fill((50, 50, 5, 5), WHITE);
        c.line((0, 0), (40, 40), MINT);
        c.picture((7, 0, 6, 9), &[9; 2 * 2 * 4], (2, 2));
        c.label((0, 0, 10, 6), 3, RED, "wide");
        let lit = px.as_chunks::<4>().0.iter().filter(|p| **p == WHITE).count();
        assert!(lit <= 4, "{lit}");
        assert_eq!(px[7 * 4..8 * 4], [9; 4]);
    }

    #[test]
    fn a_rectangle_does_not_contain_its_far_edge() {
        let r = (10, 20, 5, 5);
        assert!(contains(r, (10, 20)) && contains(r, (14, 24)));
        assert!(!contains(r, (15, 20)) && !contains(r, (10, 25)) && !contains(r, (9, 20)));
    }
}
