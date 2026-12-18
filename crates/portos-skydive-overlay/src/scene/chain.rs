//! Lines drawn in several commands: a `bg down` and the `move`s after it, a held pen, a stroke
//! whose points start relative to the last one. Each command is its own item, but the
//! commands that continue one line share a chain, and the strokes of a chain that meet end to end
//! with the same paint are joined:
//!
//! - **Smooth across the join.** Each stroke's curve takes its tangent at a joined end from the
//!   point beside it on the other stroke (its `lead` and `tail`), so the line has no kink where
//!   one command ends and the next begins ([`crate::smooth`]).
//! - **One even colour.** The renderer draws a run of joined strokes as one stroke, so a
//!   translucent line is not darker where two commands' round ends overlap ([`same_line`]).
//!
//! Links are worked out again whenever strokes come or go ([`Scene::relink`]); a stroke whose
//! neighbour is removed, cut or dropped gets a plain end again.

use std::collections::HashMap;

use super::{Item, Join, Kind, Scene, dist};
use crate::ink::{Point, Pt};
use crate::raster::item_cost;
use crate::text::Glyphs;

impl Item {
    /// Whether the item is a stroke: drawn along `path`.
    pub fn is_stroke(&self) -> bool {
        matches!(self.kind, Kind::Pen | Kind::Highlight | Kind::Erase)
    }

    /// Draws a stroke's `path` through its points between `lead` and `tail`, and measures it.
    pub(super) fn trace(&mut self) {
        if self.is_stroke() {
            self.path = crate::smooth::path(&self.points, self.lead, self.tail);
            self.length = self.path.windows(2).map(|w| if let [a, b] = w { dist(*a, *b) } else { 0.0 }).sum();
        }
    }
}

/// Whether `b` continues `a` as one line: strokes of the same chain, kind, colour and width,
/// `b` starting where `a` ends.
pub(crate) fn same_line(a: &Item, b: &Item) -> bool {
    a.is_stroke()
        && a.chain.is_some()
        && a.chain == b.chain
        && a.kind == b.kind
        && a.color == b.color
        && a.width.to_bits() == b.width.to_bits()
        && a.points.last().is_some_and(|end| b.points.first() == Some(end))
}

/// Whether a command's points start from the tool's last point, as `join` says.
pub(super) fn joins(join: Join, pts: &[Pt]) -> bool {
    match join {
        Join::Never => false,
        Join::IfRelative => matches!(pts.first(), Some(Pt::Rel(_))),
        Join::Always => true,
    }
}

/// The first of `points` that is not where the first one is: the point beside an end.
fn beside<'a>(mut points: impl Iterator<Item = &'a Point>) -> Option<Point> {
    let end = *points.next()?;
    points.find(|p| crate::smooth::apart(**p, end)).copied()
}

impl<G: Glyphs> Scene<G> {
    /// Sets the `lead` of a stroke about to be added from the line it continues.
    pub(super) fn lead(&self, item: &mut Item) {
        let Some(prev) = self.items.iter().rev().find(|i| i.chain.is_some() && i.chain == item.chain) else { return };
        if same_line(prev, item) {
            item.lead = beside(prev.points.iter().rev());
            item.trace();
        }
    }

    /// Joins every chain's strokes that meet and unjoins those that no longer do, redrawing the
    /// strokes whose ends changed. Returns whether any stroke's work changed (kept in the scene's sum).
    pub(super) fn relink(&mut self) -> bool {
        let mut ends = vec![(None, None); self.items.len()];
        let mut last: HashMap<u64, usize> = HashMap::new();
        for (i, item) in self.items.iter().enumerate() {
            let Some(chain) = item.chain else { continue };
            if let Some(&j) = last.get(&chain)
                && let Some(prev) = self.items.get(j)
                && same_line(prev, item)
            {
                if let Some(e) = ends.get_mut(i) {
                    e.0 = beside(prev.points.iter().rev());
                }
                if let Some(e) = ends.get_mut(j) {
                    e.1 = beside(item.points.iter());
                }
            }
            last.insert(chain, i);
        }
        let mut changed = false;
        for (item, (lead, tail)) in self.items.iter_mut().zip(ends) {
            if item.lead == lead && item.tail == tail {
                continue;
            }
            (item.lead, item.tail) = (lead, tail);
            item.trace();
            let cost = item_cost(item);
            if cost != item.cost {
                self.work = self.work.saturating_sub(item.cost).saturating_add(cost);
                item.cost = cost;
                changed = true;
            }
        }
        changed
    }
}
