//! The selection: `outline`, `copy`, `cut` and `paste`, on the composited ink.
//!
//! - A copy takes what the overlay shows inside the outline, as pixels: the strokes, text and
//!   pastes drawn so far, with what the eraser and earlier cuts took out, clipped to the outline. A
//!   pixel is inside when its centre is (even-odd).
//! - A cut copies, then clears the same pixels: items wholly inside the outline go, and a cut item
//!   clears the rest where they overlap it. A cut is not a group: it cannot be closed. When the
//!   copy is cut down to [`MAX_CLIP_PIXELS`], the cut takes only the part the copy keeps, so a paste
//!   can always put back what it took. A cut whose cut item would make the scene drop older ink
//!   is refused with [`InkError::TooMuchInk`] before anything changes, copy included.
//! - A paste puts the copy down as one new group, with the outline's top-left at the paste point
//!   (in place when there is none), moved by whole pixels so the copy is exact, and moves the
//!   outline there. The copy keeps where it came from, so every paste of it lands where its point
//!   says, however many came before.

use std::sync::Arc;

use super::{FRAME_WORK, Item, Join, Kind, Scene, admit, over};
use crate::coverage::{Canvas, fill_region};
use crate::group::Bounds;
use crate::ink::{Color, Gesture, InkError, Point, Pt, Tool};
use crate::raster::{MAX_SIDE, Rgba, draw_items, item_cost, outline_cost};
use crate::select::Region;
use crate::text::Glyphs;

/// The most pixels one copy keeps (32 MiB, a 3840×2160 screen), so a paste of it fits the work
/// budget; a larger copy keeps its top-left part and is counted as dropped.
pub const MAX_CLIP_PIXELS: u64 = 1 << 23;
/// The most corners a selection outline keeps; the rest are dropped and counted.
pub const MAX_REGION_POINTS: usize = 4096;

/// What the last copy or cut took.
#[derive(Debug)]
pub(crate) struct Clip {
    pixels: Arc<Rgba>,
    /// The overlay pixel at `pixels`' top-left.
    origin: Point,
    /// The outline it was copied through; it never moves.
    source: Region,
}

impl Clip {
    pub fn size(&self) -> (u32, u32) {
        (self.pixels.width(), self.pixels.height())
    }
}

/// Whole pixels `[x0, x1) × [y0, y1)` covering `b`, at most `MAX_SIDE` a side and
/// [`MAX_CLIP_PIXELS`] in all (the top-left part kept), and whether it was cut down.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)] // clamped first
fn pixel_rect(b: Bounds) -> Option<(Point, u32, u32, bool)> {
    let (x0, y0) = (b.min.x.floor(), b.min.y.floor());
    let (w, h) = ((b.max.x.ceil() - x0).max(0.0), (b.max.y.ceil() - y0).max(0.0));
    if !(w.is_finite() && h.is_finite()) || w < 1.0 || h < 1.0 {
        return None;
    }
    let side = MAX_SIDE as f32;
    let (w, mut h) = (w.min(side) as u32, h.min(side) as u32);
    let mut cut = (w as f32) < (b.max.x.ceil() - x0) || (h as f32) < (b.max.y.ceil() - y0);
    if u64::from(w) * u64::from(h) > MAX_CLIP_PIXELS {
        h = u32::try_from(MAX_CLIP_PIXELS / u64::from(w)).unwrap_or(h);
        cut = true;
    }
    Some((Point::new(x0, y0), w, h, cut))
}

/// Whether a cut through `region` keeping the pixels `kept` takes `item` whole.
fn taken(item: &Item, region: &Region, kept: Bounds) -> bool {
    Bounds::of_item(item).is_some_and(|b| region.contains_rect(b) && b.intersect(kept) == Some(b))
}

/// A pixel count as a distance.
#[allow(clippy::cast_precision_loss)] // at most MAX_SIDE, exact in f32
fn f32_of(n: u32) -> f32 {
    n as f32
}

impl<G: Glyphs> Scene<G> {
    pub(super) fn select(&mut self, gesture: Option<Gesture>, pts: &[Pt]) -> Result<(), InkError> {
        match gesture {
            None | Some(Gesture::Outline | Gesture::Stroke) => self.outline(pts),
            Some(Gesture::Copy) => self.copy(false),
            Some(Gesture::Cut) => self.copy(true),
            Some(Gesture::Paste) => {
                let at = self.resolve(Tool::Selection, pts.get(..1).unwrap_or(&[]), Join::Never).first().copied();
                self.paste(at)
            }
            Some(Gesture::Hold | Gesture::On | Gesture::Off | Gesture::Move | Gesture::Down | Gesture::Lift) => Ok(()),
        }
    }

    fn outline(&mut self, pts: &[Pt]) -> Result<(), InkError> {
        let mut pts = self.resolve(Tool::Selection, pts, Join::Never);
        if pts.len() > MAX_REGION_POINTS {
            pts.truncate(MAX_REGION_POINTS);
            self.counters.dropped += 1;
        }
        let region = Region::new(&pts);
        let cost = region.as_ref().map_or(0, |r| outline_cost(r.outline()));
        admit(cost)?;
        (self.selection, self.selection_work) = (region, cost);
        self.settle();
        Ok(())
    }

    /// The bounds of the ink that shows (strokes, text and pastes; not erasers or cuts) within `within`.
    fn ink_within(&self, within: Bounds) -> Option<Bounds> {
        let shows = |i: &&Item| matches!(i.kind, Kind::Pen | Kind::Highlight | Kind::Text | Kind::Image);
        self.items.iter().filter(shows).filter_map(Bounds::of_item).filter_map(|b| b.intersect(within)).reduce(Bounds::union)
    }

    fn copy(&mut self, cut: bool) -> Result<(), InkError> {
        let region = self.selection.clone().ok_or(InkError::MissingSelection)?;
        let area = self.ink_within(region.bbox());
        let rect = area.and_then(pixel_rect);
        let (origin, w, h) = rect.map_or((region.bbox().min, 0, 0), |(o, w, h, _)| (o, w, h));
        // A cut takes only what the copy keeps, so a paste can put back all it removed.
        let kept = Bounds { min: origin, max: origin.offset(Point::new(f32_of(w), f32_of(h))) };
        let cut_item = if cut && rect.is_some() { self.cut_item(&region, kept) } else { None };
        if let Some(item) = &cut_item {
            admit(item.cost)?;
            self.cut_fits(&region, kept, item)?;
        }
        if rect.is_some_and(|r| r.3) {
            self.counters.dropped += 1;
        }
        let mut pixels = Rgba::new(w, h).unwrap_or_else(|_| Rgba::empty());
        let mut c = Canvas::new(&mut pixels, origin);
        draw_items(&mut c, self.items.iter(), self.now);
        fill_region(&mut c, region.outline(), None, false, |p| p.fill(0));
        self.clip = Some(Clip { pixels: Arc::new(pixels), origin, source: region.clone() });
        if cut && rect.is_some() {
            self.items.retain(|it| it.kind == Kind::Cut || !taken(it, &region, kept));
            self.recount();
            if let Some(item) = cut_item {
                self.push(item);
            }
        }
        Ok(())
    }

    /// `Ok` when what a cut leaves, with its cut item, is within every bound and the budget, so
    /// adding the item drops no ink: ink dropped elsewhere is not in the copy, and a paste could
    /// not put it back. Checked before anything changes.
    fn cut_fits(&self, region: &Region, kept: Bounds, item: &Item) -> Result<(), InkError> {
        let left = self.items.iter().filter(|it| it.kind == Kind::Cut || !taken(it, region, kept));
        let start = (1, item.points.len(), item.bitmap_bytes(), item.cost.saturating_add(self.selection_work));
        let (n, points, bytes, work) =
            left.fold(start, |(n, p, b, w), it| (n + 1, p + it.points.len(), b + it.bitmap_bytes(), w.saturating_add(it.cost)));
        if over(n, points, bytes, work) { Err(InkError::TooMuchInk) } else { Ok(()) }
    }

    /// The cut item that clears, within `kept` (the pixels the copy keeps), what a cut through
    /// `region` leaves of the items it does not take whole, or `None` when no item is left touching it.
    fn cut_item(&self, region: &Region, kept: Bounds) -> Option<Item> {
        let left = |i: &&Item| i.kind != Kind::Cut && !taken(i, region, kept);
        let within = region.bbox().intersect(kept)?;
        let limit = self.items.iter().filter(left).filter_map(Bounds::of_item).filter_map(|b| b.intersect(within)).reduce(Bounds::union)?;
        let mut item = Item::stroke(Kind::Cut, Color::rgb(0, 0, 0), 0.0, region.outline().to_vec(), None, self.now);
        item.limit = Some(limit);
        item.cost = item_cost(&item);
        Some(item)
    }

    fn paste(&mut self, at: Option<Point>) -> Result<(), InkError> {
        let clip = self.clip.as_ref().ok_or(InkError::EmptyClipboard)?;
        let anchor = clip.source.anchor();
        let d = at.map_or(Point::default(), |p| Point::new((p.x - anchor.x).round(), (p.y - anchor.y).round()));
        let mut region = clip.source.clone();
        region.translate(d);
        let outline = outline_cost(region.outline());
        let item = (clip.pixels.width() > 0 && clip.pixels.height() > 0).then(|| {
            let mut item = Item::stroke(Kind::Image, Color::rgb(0, 0, 0), 0.0, vec![clip.origin.offset(d)], None, self.now);
            item.image = Some(Arc::clone(&clip.pixels));
            item.cost = item_cost(&item);
            item
        });
        admit(item.as_ref().map_or(0, |i| i.cost).saturating_add(outline))?;
        // The new outline goes in first, so the old one's work cannot push the paste itself out.
        (self.selection, self.selection_work) = (Some(region), outline);
        match item {
            Some(item) => self.add(item, outline)?,
            None => self.settle(),
        }
        debug_assert!(self.work() <= FRAME_WORK, "the paste fits the budget");
        Ok(())
    }
}
