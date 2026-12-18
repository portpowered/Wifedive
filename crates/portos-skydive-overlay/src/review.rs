//! Review is composited after ink so selections and erasers never affect the card.
use std::time::Duration;

use crate::coverage::{Canvas, blit, fill_convex, stroke};
use crate::raster::Paint;
use crate::{Color, Glyphs, Mask, Point, Rgba};

const WIDTH: f32 = 380.0;
const HEIGHT: f32 = 84.0;
const PAD: f32 = 14.0;
const GAP: f32 = 18.0;
const ACTION_SIZE: f32 = 18.0;
const HINT_SIZE: f32 = 15.0;
const HINT_Y: f32 = 42.0;
const BAR: f32 = 5.0;
const RADIUS: f32 = 9.0;
const MAX_CHARS: usize = 128;
const CARD: Color = Color::rgb(24, 30, 42);
const WHITE: Color = Color::rgb(255, 255, 255);
const MUTED: Color = Color::rgb(206, 218, 235);
const ACCENT: Color = Color::rgb(71, 224, 187);
const TRACK: Color = Color::rgb(65, 78, 94);

pub(crate) struct Review {
    at: Option<Point>,
    title: Mask,
    hint: Mask,
    start: Duration,
    pub until: Duration,
}

impl Review {
    pub fn new(glyphs: &mut impl Glyphs, action: &str, at: Option<Point>, start: Duration, until: Duration) -> Self {
        let mut title =
            format!("About to: {}", action.chars().take(MAX_CHARS).map(|c| if c.is_control() { ' ' } else { c }).collect::<String>());
        if action.chars().nth(MAX_CHARS).is_some() {
            title.push('…');
        }
        let title = fit(glyphs, title);
        let hint = glyphs.render("Press Tab to go ahead now", HINT_SIZE);
        Self { at, title, hint, start, until }
    }

    #[allow(clippy::cast_precision_loss, clippy::cast_possible_truncation)] // raster dimensions <= MAX_SIDE, remaining fraction in [0,1]
    pub fn draw(&self, pixels: &mut Rgba, now: Duration) {
        let (w, h) = (pixels.width() as f32, pixels.height() as f32);
        let at = self.at.unwrap_or(Point::new(w / 2.0, 0.0));
        let x = (at.x - WIDTH / 2.0).clamp(0.0, (w - WIDTH).max(0.0));
        let y = if at.y + GAP + HEIGHT <= h { at.y + GAP } else { (at.y - GAP - HEIGHT).max(0.0) };
        let mut c = Canvas::new(pixels, Point::default());
        let fraction = now.saturating_sub(self.start).as_secs_f64() / self.until.saturating_sub(self.start).as_secs_f64();
        rect(&mut c, x, y, WIDTH, HEIGHT, CARD);
        blit(&mut c, &self.title, Point::new(x + PAD, y + PAD), Paint::over(WHITE));
        blit(&mut c, &self.hint, Point::new(x + PAD, y + HINT_Y), Paint::over(MUTED));
        rect(&mut c, x, y + HEIGHT - BAR, WIDTH, BAR, TRACK);
        rect(&mut c, x, y + HEIGHT - BAR, WIDTH * (1.0 - fraction as f32).clamp(0.0, 1.0), BAR, ACCENT);
        if let Some(p) = self.at {
            stroke(&mut c, &[(p, p)], RADIUS * 2.0, Paint::over(CARD));
            stroke(&mut c, &[(p, p)], RADIUS, Paint::over(ACCENT));
        }
    }
}

#[allow(clippy::cast_precision_loss)] // bounded glyph mask dimensions
fn fit(glyphs: &mut impl Glyphs, mut title: String) -> Mask {
    let mut mask = glyphs.render(&title, ACTION_SIZE);
    if mask.width() as f32 <= WIDTH - PAD * 2.0 {
        return mask;
    }
    let (mut lo, mut hi) = (0, title.chars().count());
    while lo + 1 < hi {
        let mid = usize::midpoint(lo, hi);
        let mut prefix: String = title.chars().take(mid).collect();
        prefix.push('…');
        let candidate = glyphs.render(&prefix, ACTION_SIZE);
        if candidate.width() as f32 <= WIDTH - PAD * 2.0 {
            lo = mid;
            mask = candidate;
        } else {
            hi = mid;
            title = prefix;
        }
    }
    mask
}

pub(crate) fn rect(c: &mut Canvas<'_>, x: f32, y: f32, w: f32, h: f32, color: Color) {
    let p = Point::new;
    fill_convex(c, &[p(x, y), p(x + w, y), p(x + w, y + h), p(x, y + h)], Paint::over(color));
}
