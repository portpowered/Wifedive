//! The close control: hovering a group's ink shows a small round **×** at the top-right corner of
//! the group's bounds, and a click on it removes that group only.
//!
//! The ink window stays click-through; only the × itself, a separate small window, takes clicks.
//! Which group the cursor is over, most precise first:
//!
//! 1. the group whose × the cursor is on, so moving onto the × keeps it;
//! 2. the topmost group with ink within [`NEAR`] pixels of the cursor (the pixels drawn, so a label's
//!    or a paste's transparent pixels and the unrevealed part of an animated stroke are not ink);
//! 3. the group whose × shows, while the cursor is within its bounds and [`MARGIN`];
//! 4. the smallest group whose bounds and [`MARGIN`] hold the cursor, the latest on a tie.
use std::io;

use super::{Rect, WindowSurface};
use crate::coverage::{Canvas, fill_region, stroke};
use crate::raster::{ALPHA, BPP, Paint, draw_item};
use crate::scene::Kind;
use crate::{Bounds, Color, Glyphs, GroupId, Point, Rgba, Scene};

/// The × is this many pixels a side, centred on the group's top-right corner.
const SIDE: u32 = 22;
const MID: f32 = 11.0;
/// Ink this near the cursor (pixels) is under it.
const NEAR: u32 = 4;
/// A group's bounds hold the cursor this far (pixels) outside them too.
const MARGIN: f32 = 8.0;
const INSET: f32 = 7.0;
const FAR: f32 = 15.0;
const DARK: Color = Color::rgb(24, 30, 42);
const LIGHT: Color = Color::rgb(255, 255, 255);

#[derive(Default)]
pub(super) struct Hover {
    cursor: Option<(i32, i32)>,
    active: Option<(GroupId, Rect)>,
}

impl Hover {
    pub fn clicked(&self, window: &mut impl WindowSurface) -> Option<GroupId> {
        let click = window.take_close_click()?;
        self.active.map(|(id, _)| id).filter(|id| id.get() == click)
    }

    /// Shows, moves or hides the × for where the cursor is. `redraw`: the ink was just presented,
    /// so the group may have moved or gone even if the cursor has not.
    pub fn update(
        &mut self,
        window: &mut impl WindowSurface,
        rect: Rect,
        scene: &Scene<impl Glyphs>,
        valid: &dyn Fn() -> bool,
        redraw: bool,
    ) -> io::Result<()> {
        let cursor = (scene.stroke_count() > 0).then(|| window.cursor_position()).flatten();
        if !redraw && self.cursor == cursor {
            return Ok(());
        }
        self.cursor = cursor;
        let next = cursor.and_then(|p| self.hit(rect, scene, p));
        if self.active != next {
            self.active = None;
            if let Some((id, r)) = next {
                window.close_button(Some((id.get(), r, &icon()?)), valid)?;
                self.active = next;
            } else {
                window.close_button(None, valid)?;
            }
        } else if self.active.is_some() && redraw {
            // The ink window was raised as it was presented: the × goes back above it.
            window.raise_close_button()?;
        }
        Ok(())
    }

    fn hit(&self, rect: Rect, scene: &Scene<impl Glyphs>, (x, y): (i32, i32)) -> Option<(GroupId, Rect)> {
        let over = |v: i32, start: i32| v.checked_sub(start).and_then(|d| u32::try_from(d).ok()).is_some_and(|d| d < SIDE);
        if let Some((id, button)) = self.active
            && over(x, button.left)
            && over(y, button.top)
            && scene.group_bounds(id).is_some()
        {
            return self.active;
        }
        let x = u32::try_from(x.checked_sub(rect.left)?).ok()?;
        let y = u32::try_from(y.checked_sub(rect.top)?).ok()?;
        if x >= rect.width || y >= rect.height || rect.width < SIDE || rect.height < SIDE {
            return None;
        }
        #[allow(clippy::cast_precision_loss)] // display-local coordinates bounded by MAX_SIDE
        let at = Point::new(x as f32 + 0.5, y as f32 + 0.5);
        let held = |b: Bounds| at.x >= b.min.x - MARGIN && at.x <= b.max.x + MARGIN && at.y >= b.min.y - MARGIN && at.y <= b.max.y + MARGIN;
        let kept = self.active.map(|(id, _)| id).filter(|id| scene.group_bounds(*id).is_some_and(held));
        let id = painted(scene, rect, x, y).or(kept).or_else(|| smallest(scene, held))?;
        Some((id, button(rect, scene.group_bounds(id)?)?))
    }
}

/// The smallest group whose bounds are `held`, the latest on a tie.
fn smallest(scene: &Scene<impl Glyphs>, held: impl Fn(Bounds) -> bool) -> Option<GroupId> {
    let area = |b: Bounds| (b.max.x - b.min.x) * (b.max.y - b.min.y);
    let groups = scene.groups().into_iter().filter(|(_, b)| held(*b));
    groups.min_by(|(a, x), (b, y)| area(*x).total_cmp(&area(*y)).then(b.cmp(a))).map(|(id, _)| id)
}

/// The × for a group with bounds `b`: centred on their top-right corner, kept on the display.
#[allow(clippy::cast_possible_truncation, clippy::cast_precision_loss)] // clamped to the display first
fn button(rect: Rect, b: Bounds) -> Option<Rect> {
    let place = |v: f32, len: u32| v.round().clamp(0.0, (len - SIDE) as f32) as i32;
    let left = rect.left.checked_add(place(b.max.x - MID, rect.width))?;
    let top = rect.top.checked_add(place(b.min.y - MID, rect.height))?;
    Some(Rect { left, top, width: SIDE, height: SIDE })
}

/// Reuse the renderer on a cursor-sized crop. This includes glyph holes, transparent
/// paste pixels and exactly the part of an animated stroke that has been revealed.
#[allow(clippy::cast_precision_loss)] // display-local coordinates bounded by MAX_SIDE
fn painted(scene: &Scene<impl Glyphs>, rect: Rect, x: u32, y: u32) -> Option<GroupId> {
    let (left, top) = (x.saturating_sub(NEAR), y.saturating_sub(NEAR));
    let (right, bottom) = ((x + NEAR + 1).min(rect.width), (y + NEAR + 1).min(rect.height));
    let area = Bounds { min: Point::new(left as f32, top as f32), max: Point::new(right as f32, bottom as f32) };
    let mut patch = Rgba::new(right - left, bottom - top).ok()?;
    let mut cuts = patch.clone();
    let mut canvas = Canvas::new(&mut patch, area.min);
    let mut excluded = Canvas::new(&mut cuts, area.min);
    for item in scene.items().rev() {
        if item.kind == Kind::Cut {
            fill_region(&mut excluded, &item.points, item.limit, true, |p| p.fill(u8::MAX));
            continue;
        }
        if Bounds::of_item(item).and_then(|b| b.intersect(area)).is_none() {
            continue;
        }
        // A closable eraser changes alpha on an opaque test surface.
        let initial = if item.kind == Kind::Erase { u8::MAX } else { 0 };
        for row in 0..canvas.buf.height() {
            canvas.buf.row_mut(row).fill(initial);
        }
        draw_item(&mut canvas, item, scene.now());
        let pixels = canvas.buf.data().as_chunks::<BPP>().0;
        let mask = excluded.buf.data().as_chunks::<BPP>().0;
        if pixels.iter().zip(mask).any(|(p, m)| p[ALPHA] != initial && m[ALPHA] == 0) {
            return item.group;
        }
    }
    None
}

fn icon() -> io::Result<Rgba> {
    let mut img = Rgba::new(SIDE, SIDE).map_err(io::Error::other)?;
    let p = Point::new;
    let mut canvas = Canvas::new(&mut img, Point::default());
    let dot = [(p(MID, MID), p(MID, MID))];
    stroke(&mut canvas, &dot, MID * 2.0, Paint::over(LIGHT));
    stroke(&mut canvas, &dot, (MID - 1.0) * 2.0, Paint::over(DARK));
    stroke(&mut canvas, &[(p(INSET, INSET), p(FAR, FAR)), (p(INSET, FAR), p(FAR, INSET))], 2.0, Paint::over(LIGHT));
    Ok(img)
}
