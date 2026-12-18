use std::time::Duration;

use portos_skydive_core::bounded::{ArenaRead, ArenaRef};
use portos_skydive_core::wire::types::{Command, Ink, Point as WirePoint, ResultCode};
use portos_skydive_input::coords::{Mapper, Picture};
use portos_skydive_input::edge::CoordEpoch;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::window::{Overlay, Rect, WindowSurface};
use portos_skydive_overlay::{Command as Paint, Glyphs, Ink as PaintInk, Point, Pt};

use super::FAIL;
use super::queue::{OverlayMsg, Request};

pub(super) struct Presenter<W, G> {
    overlay: Overlay<W, G>,
    epoch: Option<CoordEpoch>,
    pub(super) outside: u32,
    pub(super) drew_stroke: bool,
    barriers: (u64, u64),
}

impl<W: WindowSurface, G: Glyphs> Presenter<W, G> {
    pub(super) const fn new(overlay: Overlay<W, G>) -> Self {
        Self { overlay, epoch: None, outside: 0, drew_stroke: false, barriers: (0, 0) }
    }

    pub(super) fn hide_and_clear(&mut self) -> std::io::Result<()> {
        self.overlay.hide_and_clear()
    }

    pub(super) fn invalidate(&mut self) {
        let _ = self.hide_and_clear();
    }

    pub(super) fn spotlight(
        &mut self,
        maps: &EpochMaps,
        allows: &impl Fn(Rect) -> bool,
        text: Option<&str>,
        epoch: CoordEpoch,
        granted: impl Fn() -> bool,
    ) {
        if granted() && self.sync_display(maps, allows).is_ok() && current(maps, epoch) {
            let _ = self.overlay.spotlight(text, || granted() && current(maps, epoch));
        }
    }

    pub(super) fn poll(&mut self, maps: &EpochMaps, allows: &impl Fn(Rect) -> bool, now: Duration, granted: impl Fn() -> bool) {
        if granted()
            && let Ok(mapper) = self.sync_display(maps, allows)
        {
            let valid = || granted() && current(maps, CoordEpoch(u64::from(mapper.epoch().0)));
            let _ = self.overlay.animate_if(now, valid);
        }
    }

    #[cfg(test)]
    pub(super) fn overlay(&self) -> &Overlay<W, G> {
        &self.overlay
    }

    fn sync_display(&mut self, maps: &EpochMaps, allows: &impl Fn(Rect) -> bool) -> Result<Mapper, ResultCode> {
        let (epoch, mapper) = maps.current().ok_or(FAIL)?;
        if self.epoch != Some(epoch) {
            self.overlay.hide_and_clear().map_err(|_| FAIL)?;
            self.epoch = Some(epoch);
        }
        let mapper = mapper.ok_or(FAIL)?;
        let d = mapper.display();
        let rect = Rect { left: d.left, top: d.top, width: d.width, height: d.height };
        if !self.overlay.has_display(epoch.0, rect) {
            if !allows(rect) {
                return Err(FAIL);
            }
            self.overlay.set_display(epoch.0, rect).map_err(|_| FAIL)?;
        }
        Ok(mapper)
    }

    pub(super) fn cleanup(&mut self, next: (u64, u64), maps: &EpochMaps, now: Duration, granted: impl Fn() -> bool) {
        let (clear, hide) = self.barriers;
        self.barriers = next;
        let epoch = self.epoch;
        let valid = || granted() && epoch.is_some_and(|e| current(maps, e));
        if next.1 > hide {
            let _ = self.overlay.hide_review(valid);
        }
        if next.0 > clear {
            let _ = self.overlay.draw_if(&Paint::Clear, now, valid);
        }
    }

    pub(super) fn paint(
        &mut self,
        maps: &EpochMaps,
        allows: &impl Fn(Rect) -> bool,
        work: &Request,
        now: Duration,
        granted: impl Fn() -> bool,
    ) -> Result<(), ResultCode> {
        self.drew_stroke = false;
        let epoch = CoordEpoch(u64::from(work.epoch.0));
        let valid = || granted() && current(maps, epoch);
        if !granted() {
            return Err(FAIL);
        }
        let mapper = self.sync_display(maps, allows)?;
        if mapper.epoch().0 != work.epoch.0 || !valid() {
            return Err(FAIL);
        }
        let arena = || work.slot.as_ref().map(|s| s.read()).ok_or(FAIL);
        let cmd = match &work.msg {
            OverlayMsg::Show { generation, at, action, clock, until } => {
                if work.seq <= self.barriers.1 {
                    return Ok(());
                }
                let arena = arena()?;
                let action = action.and_then(|r| std::str::from_utf8(arena.get(r)).ok()).unwrap_or_default();
                let at = at.and_then(|p| {
                    if let Ok(Pt::Abs(p)) = map_point(&mapper, p) {
                        return Some(p);
                    }
                    self.outside = self.outside.saturating_add(1);
                    None
                });
                let end = now.saturating_add(Duration::from_nanos(until.saturating_since(clock.now())));
                return self.overlay.show_review(*generation, action, at, now, end, valid).map_err(|_| FAIL);
            }
            OverlayMsg::Draw(_) if work.seq <= self.barriers.0 => return Ok(()),
            OverlayMsg::Draw(cmd) => *cmd,
        };
        match cmd {
            Command::Ink(ink) => self.ink(ink, arena()?, &mapper, now, &valid),
            Command::Angle { degrees } => {
                let (x, y) = self.overlay.cursor_position().ok_or(FAIL)?;
                self.present(&Paint::Angle { at: local_xy(&mapper, x, y)?, degrees }, now, &valid)
            }
            Command::AnnotationsClear => self.present(&Paint::Clear, now, &valid),
            _ => Err(FAIL),
        }
    }

    fn ink(&mut self, ink: Ink, arena: ArenaRead<'_>, mapper: &Mapper, now: Duration, valid: &impl Fn() -> bool) -> Result<(), ResultCode> {
        let string = |r: Option<ArenaRef>| r.and_then(|r| std::str::from_utf8(arena.get(r)).ok());
        let tool = string(ink.tool).unwrap_or_default();
        let mut cur = portos_skydive_overlay::Tool::parse(tool).and_then(|t| self.overlay.scene().last_point(t)).unwrap_or_default();
        let mut points = Vec::with_capacity(ink.points.len());
        for (p, relative) in ink.points.marked_in(arena) {
            if let Some(mapped) = mapped_point(mapper, p, relative, &mut cur) {
                points.push(mapped);
            } else {
                self.outside = self.outside.saturating_add(1);
            }
        }
        // A filtered-out point list must not become a point-free bg down or paste.
        if points.is_empty() && !ink.points.is_empty() {
            return Ok(());
        }
        let scale = mapper.delta_to_screen(Picture::Context, 1.0, 0.0).0;
        if portos_skydive_overlay::Tool::parse(tool) == Some(portos_skydive_overlay::Tool::Text1) {
            self.overlay.set_text_reveal(mapper.display().dpi);
        }
        self.present(
            &Paint::Ink(PaintInk {
                tool,
                gesture: string(ink.gesture),
                points: &points,
                color: string(ink.color),
                size: ink.style.size().map(|size| size * scale),
                text: string(ink.text),
                speed: ink.style.speed().map(|speed| speed * scale),
            }),
            now,
            valid,
        )
    }

    fn present(&mut self, cmd: &Paint<'_>, now: Duration, valid: &impl Fn() -> bool) -> Result<(), ResultCode> {
        let group = self.overlay.draw_if(cmd, now, valid).map_err(|_| FAIL)?;
        self.drew_stroke = group.is_some_and(|id| self.overlay.scene().is_ink_stroke(id));
        Ok(())
    }
}

fn current(maps: &EpochMaps, epoch: CoordEpoch) -> bool {
    maps.with_current(epoch, || ()).is_some()
}

#[allow(clippy::cast_possible_truncation)] // non-finite or out-of-display results are rejected below
fn mapped_point(mapper: &Mapper, p: WirePoint, relative: bool, cur: &mut Point) -> Option<Pt> {
    if !relative {
        let Pt::Abs(point) = map_point(mapper, p).ok()? else { return None };
        *cur = point;
        return Some(Pt::Abs(point));
    }
    let (dx, dy) = mapper.delta_to_screen(Picture::Context, f64::from(p.x), f64::from(p.y));
    let delta = Point::new(dx as f32, dy as f32);
    let next = cur.offset(delta);
    let d = mapper.display();
    if !(0.0..f64::from(d.width)).contains(&f64::from(next.x)) || !(0.0..f64::from(d.height)).contains(&f64::from(next.y)) {
        return None;
    }
    *cur = next;
    Some(Pt::Rel(delta))
}

fn map_point(mapper: &Mapper, p: WirePoint) -> Result<Pt, ResultCode> {
    let p = mapper.to_screen(Picture::Context, f64::from(p.x), f64::from(p.y)).map_err(|_| ResultCode::InvalidCommand)?;
    local_xy(mapper, p.x, p.y).map(Pt::Abs)
}

#[allow(clippy::cast_precision_loss)] // Local indices are bounded by the rasterizer's 16384-pixel side.
fn local_xy(mapper: &Mapper, x: i32, y: i32) -> Result<Point, ResultCode> {
    let d = mapper.display();
    let x = x.checked_sub(d.left).and_then(|x| u32::try_from(x).ok()).filter(|x| *x < d.width);
    let y = y.checked_sub(d.top).and_then(|y| u32::try_from(y).ok()).filter(|y| *y < d.height);
    Ok(Point::new(x.ok_or(ResultCode::InvalidCommand)? as f32, y.ok_or(ResultCode::InvalidCommand)? as f32))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]

    use portos_skydive_input::coords::DisplayRect;

    use super::*;

    #[test]
    fn ink_points_are_local_pixels_on_the_granted_display() {
        let mapper = Mapper::new(DisplayRect::new(-1920, 240, 1920, 1080, 144)).unwrap();
        let picture = mapper.letterbox(Picture::Context);
        let centre = WirePoint {
            x: f32::from(u16::try_from(picture.picture.width).unwrap()) / 2.0,
            y: f32::from(u16::try_from(picture.picture.height).unwrap()) / 2.0,
        };
        let Pt::Abs(point) = map_point(&mapper, centre).unwrap() else {
            unreachable!("the wire point is absolute");
        };
        assert!((point.x - 960.0).abs() <= 1.0 && (point.y - 540.0).abs() <= 1.0);
        let outside = WirePoint { x: -1.0, y: 0.0 };
        assert_eq!(map_point(&mapper, outside), Err(ResultCode::InvalidCommand));
    }
}
