//! `text1`: a label laid out once, and, when the window animates, written in left to right
//! ([`crate::reveal`]) on the scene's clock, as a stroke with `@speed` is.

use std::sync::Arc;

use super::{Anim, Item, Join, Kind, MAX_TEXT_SIZE, Scene, Style, TEXT_COLOR, TEXT_SIZE};
use crate::ink::{InkError, Pt, Tool};
use crate::reveal;
use crate::text::Glyphs;

impl<G: Glyphs> Scene<G> {
    /// How the labels drawn from now on appear: written in at `rate` overlay pixels a second
    /// ([`reveal::rate`] for the display's DPI; a label's own `@speed` wins), or at once with
    /// `None`, as when Windows' "Show animations" is off. Labels already drawn are not changed.
    pub fn set_text_reveal(&mut self, rate: Option<f64>) {
        self.text_reveal = rate.filter(|r| r.is_finite() && *r > 0.0);
    }

    pub(super) fn text(&mut self, pts: &[Pt], text: &str, style: Style) -> Result<(), InkError> {
        let (color, size) = self.style(Tool::Text1, style, TEXT_COLOR, TEXT_SIZE);
        let at = self.resolve(Tool::Text1, pts.get(..1).unwrap_or(&[]), Join::Never).first().copied();
        let Some(at) = at.filter(|_| !text.is_empty()) else { return Ok(()) };
        let mask = self.glyphs.render(text, size.min(MAX_TEXT_SIZE));
        if mask.is_empty() {
            return Ok(());
        }
        let mut item = Item::stroke(Kind::Text, color, 0.0, vec![at], None, self.now);
        if let Some(rate) = self.text_reveal {
            let length = reveal::length(&mask);
            let time = reveal::duration(length, style.speed, rate).filter(|t| !t.is_zero());
            item.anim = time.map(|t| Anim { start: self.now, speed: length / t.as_secs_f64() });
            item.length = length;
        }
        item.mask = Some(Arc::new(mask));
        item.background = self.text_background;
        self.add(item, 0)
    }
}
