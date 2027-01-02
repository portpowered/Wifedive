//! What a script draws: the parts of its page, in its own pixels, and how they come onto the panel.

use droid_apps::canvas::{Canvas, Color, Hits, Point, Rect};
use droid_apps::font::{ADVANCE, GLYPH_H, has_glyph, text_width};
use droid_apps::look::{LABEL, MACRO_FILL, PRESSED_FILL, PRESSED_LABEL, Scale};

/// The size of a page on a panel of 1024 x 576. On another one it is stretched.
pub const WIDTH: u32 = 672;
pub const HEIGHT: u32 = 520;
const PANEL: Scale = Scale { width: 1024, height: 576 };
/// The smallest button that is easy to click.
const SMALLEST: f64 = 24.0;
/// What a color that is none looks like.
const NO_COLOR: Color = [255, 0, 255, 255];

#[derive(Clone, Debug, PartialEq)]
pub(crate) enum Part {
    Rect(Rect, Color),
    Line(Point, Point, Color),
    Text(Point, u32, Color, String),
    Button { name: String, at: Rect, lit: bool, label: String },
}

/// A page, and what is wrong with it that does not keep it from being shown.
#[derive(Clone, Debug, Default, PartialEq)]
pub(crate) struct Page {
    pub parts: Vec<Part>,
    pub warnings: Vec<String>,
}

fn color(text: &str) -> Option<Color> {
    let hex = text.strip_prefix('#').filter(|hex| hex.len() == 6 && hex.bytes().all(|b| b.is_ascii_hexdigit()))?;
    let [_, r, g, b] = u32::from_str_radix(hex, 16).ok()?.to_be_bytes();
    Some([r, g, b, 255])
}

/// `v` as a whole pixel from 0 to `most`.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped; what is no number becomes 0
fn pixel(v: f64, most: u32) -> u32 {
    v.round().clamp(0.0, f64::from(most)) as u32
}

/// The part of a rectangle that is on the page.
fn cut(x: f64, y: f64, w: f64, h: f64) -> Rect {
    let (left, top) = (pixel(x, WIDTH), pixel(y, HEIGHT));
    (left, top, pixel(x + w, WIDTH).saturating_sub(left), pixel(y + h, HEIGHT).saturating_sub(top))
}

fn on_page(x: f64, y: f64, w: f64, h: f64) -> bool {
    [x, y, w, h].iter().all(|v| *v >= 0.0) && x + w <= f64::from(WIDTH) + 0.5 && y + h <= f64::from(HEIGHT) + 0.5
}

/// The beginning of `text`: a script may make one of megabytes.
pub(crate) fn short(text: &str) -> &str {
    text.char_indices().nth(200).map_or(text, |(end, _)| &text[..end])
}

impl Page {
    fn warn(&mut self, warning: String) {
        let warning = short(&warning).to_owned();
        // One of each is enough, and a script may draw a thousand.
        if self.warnings.len() < 20 && !self.warnings.contains(&warning) {
            self.warnings.push(warning);
        }
    }

    fn color(&mut self, text: &str) -> Color {
        color(text).unwrap_or_else(|| {
            self.warn(format!("{:?} is not a color like \"#ffc800\"", short(text)));
            NO_COLOR
        })
    }

    pub(crate) fn rect(&mut self, [x, y, w, h]: [f64; 4], color: &str) {
        if !on_page(x, y, w, h) {
            self.warn(format!("the rect at {x:.0},{y:.0} of {w:.0}x{h:.0} leaves the page"));
        }
        let color = self.color(color);
        self.parts.push(Part::Rect(cut(x, y, w, h), color));
    }

    pub(crate) fn line(&mut self, [x1, y1, x2, y2]: [f64; 4], color: &str) {
        if !on_page(x1, y1, 0.0, 0.0) || !on_page(x2, y2, 0.0, 0.0) {
            self.warn(format!("the line from {x1:.0},{y1:.0} to {x2:.0},{y2:.0} leaves the page"));
        }
        let color = self.color(color);
        // It is two pixels wide.
        let point = |x, y| (pixel(x, WIDTH - 2), pixel(y, HEIGHT - 1));
        self.parts.push(Part::Line(point(x1, y1), point(x2, y2), color));
    }

    pub(crate) fn text(&mut self, [x, y, size]: [f64; 3], color: &str, text: &str) {
        let (size, text) = (pixel(size, 40).max(1), short(text));
        if !text.chars().all(has_glyph) {
            self.warn(format!("the text {text:?} has signs that the panel cannot draw"));
        }
        let (w, h) = (text_width(text, size), GLYPH_H * size);
        if !on_page(x, y, f64::from(w), f64::from(h)) {
            self.warn(format!("the text {text:?} leaves the page"));
        }
        let color = self.color(color);
        let (at, room) = ((pixel(x, WIDTH), pixel(y, HEIGHT)), (WIDTH - pixel(x, WIDTH)) / size);
        if at.1 + h <= HEIGHT {
            self.parts.push(Part::Text(at, size, color, text.chars().take((room / ADVANCE) as usize).collect()));
        }
    }

    pub(crate) fn button(&mut self, name: &str, [x, y, w, h]: [f64; 4], lit: bool, label: &str) {
        let (name, label) = (short(name), short(label));
        if !on_page(x, y, w, h) {
            self.warn(format!("the button {name:?} leaves the page"));
        } else if w < SMALLEST || h < SMALLEST {
            self.warn(format!("the button {name:?} is smaller than 24x24"));
        } else if f64::from(text_width(label, 1)) > w - 12.0 {
            self.warn(format!("the label {label:?} does not fit its button"));
        }
        let at = cut(x, y, w, h);
        let over = |a: Rect, b: Rect| a.0 < b.0 + b.2 && b.0 < a.0 + a.2 && a.1 < b.1 + b.3 && b.1 < a.1 + a.3;
        let clash = self.parts.iter().find_map(|part| match part {
            Part::Button { name: other, .. } if other == name => Some(format!("two buttons have the name {name:?}")),
            Part::Button { name: other, at: there, .. } if over(at, *there) => Some(format!("the buttons {other:?} and {name:?} overlap")),
            _ => None,
        });
        if let Some(clash) = clash {
            self.warn(clash);
        }
        self.parts.push(Part::Button { name: name.to_owned(), at, lit, label: label.to_owned() });
    }

    /// Paints it for a panel of this size, in a picture of its own: what leaves that is not there.
    pub(crate) fn painted(self, panel: Scale) -> Picture {
        let x = |v: u32| v * panel.width / PANEL.width;
        let y = |v: u32| v * panel.height / PANEL.height;
        // Rounded at both edges, so that what touches still does.
        let rect = |(l, t, w, h): Rect| (x(l), y(t), x(l + w) - x(l), y(t + h) - y(t));
        let size = (x(WIDTH), y(HEIGHT));
        let mut pixels = [0, 0, 0, 255].repeat(size.0 as usize * size.1 as usize);
        let canvas = &mut Canvas::new(&mut pixels, size.0);
        let mut hits = Hits::new();
        for part in &self.parts {
            match part {
                Part::Rect(r, color) => canvas.fill(rect(*r), *color),
                Part::Line(a, b, color) => canvas.line((x(a.0), y(a.1)), (x(b.0), y(b.1)), *color),
                Part::Text((l, t), size, color, text) => canvas.text((x(*l), y(*t)), x(*size).min(y(*size)).max(1), *color, text),
                Part::Button { name, at, lit, label } => {
                    let colors = if *lit { (PRESSED_FILL, PRESSED_LABEL) } else { (MACRO_FILL, LABEL) };
                    panel.button(canvas, rect(*at), label, colors);
                    hits.push((rect(*at), name.clone()));
                }
            }
        }
        Picture { size, pixels, hits, warnings: self.warnings }
    }
}

/// A page as it comes onto the panel. It is painted once, by the script's thread, however often the panel is drawn.
#[derive(Debug, Default)]
pub(crate) struct Picture {
    size: Point,
    pixels: Vec<u8>,
    hits: Hits<String>,
    pub warnings: Vec<String>,
}

impl Picture {
    pub(crate) fn show(&self, canvas: &mut Canvas<'_>) -> Hits<String> {
        canvas.picture((0, 0, self.size.0, self.size.1), &self.pixels, self.size);
        self.hits.clone()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nothing_is_drawn_or_clicked_outside_the_page() {
        let mut page = Page::default();
        page.rect([-50.0, -50.0, 5000.0, 5000.0], "#ffffff");
        page.line([f64::NAN, -1e300, 1e300, f64::INFINITY], "#ffffff");
        page.text([600.0, 500.0, 2.0], "#ffffff", "much too long for what is left");
        page.text([10.0, 515.0, 3.0], "#ffffff", "low");
        page.button("low", [0.0, 518.0, 670.0, 2.0], false, "LABEL");
        page.text([0.0, 513.0, 1.0], "#ffffff", &"wide ".repeat(40));
        page.button("STOP", [600.0, 400.0, 900.0, 900.0], true, "STOP");
        for panel in [Scale { width: 1024, height: 576 }, Scale::default(), Scale { width: 640, height: 360 }] {
            let mut pixels = vec![7; panel.width as usize * panel.height as usize * 4];
            let hits = page.clone().painted(panel).show(&mut Canvas::new(&mut pixels, panel.width));
            let (right, bottom) = (WIDTH * panel.width / 1024, HEIGHT * panel.height / 576);
            for (i, pixel) in (0..).zip(pixels.as_chunks::<4>().0) {
                let inside = i % panel.width < right && i / panel.width < bottom;
                assert_eq!(*pixel == [7; 4], !inside, "{panel:?} at {},{}", i % panel.width, i / panel.width);
            }
            assert!(hits.len() == 2 && hits.iter().all(|((x, y, w, h), _)| x + w <= right && y + h <= bottom));
        }
        assert_eq!(page.warnings.len(), 8, "{:?}", page.warnings);
    }

    #[test]
    fn what_would_look_wrong_is_warned_of_once() {
        let mut page = Page::default();
        for _ in 0..3 {
            page.rect([0.0, 0.0, 10.0, 10.0], "red");
        }
        page.text([0.0, 0.0, 2.0], "#ffffff", "21 \u{b0}C");
        page.button("a", [0.0, 0.0, 100.0, 44.0], false, "a");
        page.button("b", [50.0, 0.0, 100.0, 44.0], false, "b");
        page.button("a", [200.0, 0.0, 20.0, 44.0], false, "a");
        page.button("c", [300.0, 0.0, 50.0, 44.0], false, "much longer than that");
        let said = page.warnings.join("\n");
        assert_eq!(page.warnings.len(), 6, "{said}");
        for what in ["\"red\"", "cannot draw", "overlap", "smaller", "the name \"a\"", "does not fit"] {
            assert!(said.contains(what), "{what}: {said}");
        }
    }
}
