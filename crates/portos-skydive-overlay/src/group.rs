//! Ink groups: ink drawn in about the same place, closable together.
//!
//! The protocol gives no grouping field (`computer.ink` carries tool, points, gesture, colour,
//! size and text only), so the scene groups by place, as a person reads a whiteboard: the lines of
//! one note, the strokes of a handwritten word, an underline and the text it underlines are one
//! drawing, and one × closes it all. Each command's ink (a pen, eraser or `text1` command, a
//! `selection paste`, a `bg down`, or each `bg move` while it is down) joins every group that has
//! an item [near](Bounds::near) it; when it is near several, they merge into the oldest. Ink near
//! nothing starts a new group. Only place counts, not time: ink added next to a note minutes later
//! still belongs to it.
//!
//! A label written [over](Bounds::over) an earlier label replaces it: the old label goes, as a
//! person wipes a line before writing a new one in its place. Only text replaces text: a stroke on
//! text (an underline, a strike-through, a circle round it, a highlight under it) annotates it and
//! keeps it.
//!
//! Ids come from a counter that never goes back, not even on `annotations.clear`, so an id is
//! never reused within a scene's life; a group merged into an older one keeps that one's id, and
//! its own is gone for good. A group exists while it has a stroke: its bounds are computed from
//! what it still has, and it is gone when that is removed, replaced, cut whole, cleared or dropped
//! for the bounds. A selection cut, the selection outline and the angle pointer are not groups.

use crate::coverage::{HALF, pixel_origin, radius};
use crate::ink::Point;
use crate::reveal;
use crate::scene::{Item, Kind, TEXT_SIZE};

/// How far apart two pieces of ink may be and still be one drawing, in line sizes of the larger
/// piece ([`Bounds::near`]): one and a half lines, so the lines of a note (a line apart, or two
/// with a blank line between paragraphs), the words of a sentence and the letters of a handwritten
/// word stay together, while a note a few lines away is a drawing of its own.
pub const GROUP_GAP: f32 = 1.5;
/// The smallest line size [`GROUP_GAP`] is measured in: a default `text1` line, so a dot beside a
/// stroke or a thin pen's letters still read as one note.
pub const MIN_LINE: f32 = TEXT_SIZE;
/// The largest line size: four default lines, so a big circle, a long arrow or large text does not
/// pull in ink from across the screen.
pub const MAX_LINE: f32 = 4.0 * TEXT_SIZE;
/// How much of the smaller of two labels' boxes must lie under the other for the newer one to be
/// written [over](Bounds::over) the older: half, so a line written in the same place as another
/// (even half a line off, or shorter or longer) replaces it, and the line below it does not.
pub const OVERWRITE_SHARE: f32 = 0.5;

/// A group's id, unique within the scene's life.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct GroupId(pub(crate) u64);

impl GroupId {
    /// The number behind the id (1 for the first group).
    #[must_use]
    pub const fn get(self) -> u64 {
        self.0
    }
}

/// An axis-aligned box in overlay pixels, covering every pixel a group draws: the renderer's own
/// geometry (a stroke at least 1 px wide, anti-aliased half a pixel past its edge; text and pastes
/// at whole pixels). A later task places a group's close control next to it.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Bounds {
    pub min: Point,
    pub max: Point,
}

impl Bounds {
    #[must_use]
    pub fn union(self, o: Self) -> Self {
        Self {
            min: Point::new(self.min.x.min(o.min.x), self.min.y.min(o.min.y)),
            max: Point::new(self.max.x.max(o.max.x), self.max.y.max(o.max.y)),
        }
    }

    /// The overlap of two boxes, `None` when they do not overlap.
    #[must_use]
    pub fn intersect(self, o: Self) -> Option<Self> {
        let b = Self {
            min: Point::new(self.min.x.max(o.min.x), self.min.y.max(o.min.y)),
            max: Point::new(self.max.x.min(o.max.x), self.max.y.min(o.max.y)),
        };
        (b.min.x < b.max.x && b.min.y < b.max.y).then_some(b)
    }

    #[must_use]
    pub fn width(self) -> f32 {
        self.max.x - self.min.x
    }

    #[must_use]
    pub fn height(self) -> f32 {
        self.max.y - self.min.y
    }

    #[must_use]
    pub fn area(self) -> f32 {
        self.width() * self.height()
    }

    /// The size of a line of this ink: its box's smaller side (a label's line height, a stroke's
    /// width or a letter's size), within [`MIN_LINE`] and [`MAX_LINE`].
    #[must_use]
    pub fn line(self) -> f32 {
        self.width().min(self.height()).clamp(MIN_LINE, MAX_LINE)
    }

    /// Whether ink in `self` and ink in `o` are one drawing: the gap between their boxes, along
    /// each axis, is at most [`GROUP_GAP`] of the larger [line](Self::line). Overlapping boxes are
    /// always near.
    #[must_use]
    pub fn near(self, o: Self) -> bool {
        let reach = GROUP_GAP * self.line().max(o.line());
        let dx = (self.min.x - o.max.x).max(o.min.x - self.max.x);
        let dy = (self.min.y - o.max.y).max(o.min.y - self.max.y);
        dx <= reach && dy <= reach
    }

    /// Whether a label in `self` is written over a label in `under`: their overlap covers at least
    /// [`OVERWRITE_SHARE`] of the smaller of the two boxes.
    #[must_use]
    pub fn over(self, under: Self) -> bool {
        self.intersect(under).is_some_and(|both| both.area() >= OVERWRITE_SHARE * self.area().min(under.area()))
    }

    /// The whole stroke (not only the part revealed so far), text or paste; `None` for a cut.
    #[allow(clippy::cast_precision_loss)] // pixel origins and sides are far below 2^24
    pub(crate) fn of_item(item: &Item) -> Option<Self> {
        let first = *item.points.first()?;
        let sized = |w: u32, h: u32| {
            let (x, y) = pixel_origin(first);
            let min = Point::new(x as f32, y as f32);
            Some(Self { min, max: min.offset(Point::new(w as f32, h as f32)) })
        };
        match item.kind {
            Kind::Text => item.mask.as_ref().and_then(|m| {
                // A label's background reaches its padding past the text, all round.
                let pad = if item.background.is_some() { reveal::pad(m) } else { 0 };
                let b = sized(m.width().saturating_add(pad * 2), m.height().saturating_add(pad * 2))?;
                let p = Point::new(pad as f32, pad as f32);
                Some(Self { min: Point::new(b.min.x - p.x, b.min.y - p.y), max: Point::new(b.max.x - p.x, b.max.y - p.y) })
            }),
            Kind::Image => item.image.as_ref().and_then(|i| sized(i.width(), i.height())),
            Kind::Cut => None,
            Kind::Pen | Kind::Highlight | Kind::Erase => {
                let r = radius(item.width) + HALF;
                let b = item.path.iter().fold(Self { min: first, max: first }, |b, p| b.union(Self { min: *p, max: *p }));
                Some(Self { min: Point::new(b.min.x - r, b.min.y - r), max: Point::new(b.max.x + r, b.max.y + r) })
            }
        }
    }
}
