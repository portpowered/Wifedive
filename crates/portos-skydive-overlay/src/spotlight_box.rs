//! The search field is a transient layer, independent of ink and of the review card.
use crate::coverage::{Canvas, blit, stroke};
use crate::raster::Paint;
use crate::review::rect;
use crate::{Color, Glyphs, Mask, Point, Rgba};

// At a quarter of the screen, with a magnifying glass in the left inset.
const SCREEN_DIVISOR: f32 = 4.0;
const LENS_CENTER: f32 = 25.0;
const LENS_DIAMETER: f32 = 20.0;
const ICON_WEIGHT: f32 = 3.0;
const INNER_DIAMETER: f32 = LENS_DIAMETER - 2.0 * ICON_WEIGHT;
const HANDLE_START: f32 = LENS_CENTER + INNER_DIAMETER / 2.0;
const HANDLE_END: f32 = LENS_CENTER + INNER_DIAMETER;
const WIDTH: f32 = 440.0;
const HEIGHT: f32 = 56.0;
const PAD: f32 = 16.0;
const INSET: f32 = 52.0;
const FONT: f32 = 21.0;
const MAX_CHARS: usize = 80;
const PANEL: Color = Color::rgb(24, 30, 42);
const WHITE: Color = Color::rgb(255, 255, 255);
const ACCENT: Color = Color::rgb(71, 224, 187);

pub(crate) struct SpotlightBox(Mask);

impl SpotlightBox {
    #[allow(clippy::cast_precision_loss)] // bounded glyph mask dimensions
    pub fn new(glyphs: &mut impl Glyphs, query: &str) -> Self {
        // Show the edited end, keeping glyph work bounded even on a long paste.
        let text: Vec<_> = query.chars().rev().take(MAX_CHARS).map(|c| if c.is_control() { ' ' } else { c }).collect();
        let render = |font: &mut dyn Glyphs, n: usize| {
            let tail: String = text.iter().take(n).rev().collect();
            font.render(&tail, FONT)
        };
        let (mut lo, mut hi) = (0, text.len() + 1);
        while lo + 1 < hi {
            let mid = usize::midpoint(lo, hi);
            if render(glyphs, mid).width() as f32 <= WIDTH - INSET - PAD {
                lo = mid;
            } else {
                hi = mid;
            }
        }
        Self(render(glyphs, lo))
    }

    #[allow(clippy::cast_precision_loss)] // raster dimensions bounded by MAX_SIDE
    pub fn draw(&self, pixels: &mut Rgba) {
        let x = ((pixels.width() as f32 - WIDTH) / 2.0).max(0.0);
        let y = ((pixels.height() as f32 - HEIGHT) / SCREEN_DIVISOR).max(0.0);
        let mut canvas = Canvas::new(pixels, Point::default());
        rect(&mut canvas, x, y, WIDTH, HEIGHT, PANEL);
        let center = Point::new(x + LENS_CENTER, y + LENS_CENTER);
        stroke(&mut canvas, &[(center, center)], LENS_DIAMETER, Paint::over(ACCENT));
        stroke(&mut canvas, &[(center, center)], INNER_DIAMETER, Paint::over(PANEL));
        stroke(
            &mut canvas,
            &[(Point::new(x + HANDLE_START, y + HANDLE_START), Point::new(x + HANDLE_END, y + HANDLE_END))],
            ICON_WEIGHT,
            Paint::over(ACCENT),
        );
        blit(&mut canvas, &self.0, Point::new(x + INSET, y + PAD), Paint::over(WHITE));
        rect(&mut canvas, x + INSET + self.0.width() as f32 + 2.0, y + PAD, 2.0, HEIGHT - PAD * 2.0, ACCENT);
    }
}
