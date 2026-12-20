//! First-person software renderer: what the robot's camera sees.
//!
//! One ray per column against every block (walls and furniture are boxes standing on the floor,
//! taller than the low camera, so only their near faces show), then the dock and the ball as
//! billboards, all through a per-pixel depth buffer. Depth is the distance along the camera's
//! forward axis, so walls do not bulge. Plain `f64` arithmetic with no randomness: the same pose
//! gives the same bytes.
// Pixel coordinates go between `f64` and `usize`; every conversion is clamped to the frame first.
#![allow(clippy::cast_possible_truncation, clippy::cast_sign_loss, clippy::cast_precision_loss)]

use std::ops::Range;

use crate::robot::Pose;
use crate::world::{Block, Sprite, SpriteShape, World};

/// Half of the 70 degree horizontal field of view, in radians.
const HALF_FOV: f64 = 35.0 * std::f64::consts::PI / 180.0;
/// The camera's height above the floor, in metres (a robot vacuum's front camera).
const CAMERA_HEIGHT: f64 = 0.1;
/// Nothing closer than this is drawn.
const NEAR: f64 = 0.01;
/// Shading factor of faces seen along `x` (east and west faces).
const X_FACE: f64 = 1.0;
/// Shading factor of faces seen along `y` (north and south faces): a little darker, so corners read.
const Y_FACE: f64 = 0.8;
/// How fast colours darken with distance.
const FALLOFF: f64 = 0.15;

const CEILING_TOP: [u8; 3] = [236, 236, 230];
const CEILING_HORIZON: [u8; 3] = [150, 150, 146];
const FLOOR_HORIZON: [u8; 3] = [92, 78, 64];
const FLOOR_NEAR: [u8; 3] = [178, 152, 120];
/// The dock's status light.
const DOCK_LIGHT: [u8; 3] = [60, 200, 90];

/// Draws the view from `pose` into `out` as RGBA8, resized to `width * height * 4` bytes (empty if
/// either is zero or the size does not fit in memory).
pub(crate) fn render(world: &World, pose: Pose, width: u32, height: u32, out: &mut Vec<u8>) {
    out.clear();
    let (Ok(w), Ok(h)) = (usize::try_from(width), usize::try_from(height)) else {
        return;
    };
    let Some(pixels) = w.checked_mul(h) else {
        return;
    };
    let Some(len) = pixels.checked_mul(4) else {
        return;
    };
    if len == 0 {
        return;
    }
    out.resize(len, 255);
    let mut frame = Frame { rgba: out, depth: vec![f64::INFINITY; pixels], w, h };
    let cam = Camera::new(pose, w, h);
    frame.background(cam.horizon);
    for col in 0..w {
        let (dx, dy) = cam.ray(col);
        for block in world.blocks() {
            if let Some((depth, face)) = hit(block, pose.x, pose.y, dx, dy) {
                let rows = span(cam.screen_y(block.height, depth), cam.screen_y(0.0, depth), h);
                let color = shade(block.color, depth, face);
                for row in rows {
                    frame.put(col, row, depth, color);
                }
            }
        }
    }
    for sprite in world.sprites() {
        frame.sprite(&cam, sprite);
    }
}

/// `color` darkened by `distance` and multiplied by `factor`.
fn shade(color: [u8; 3], distance: f64, factor: f64) -> [u8; 3] {
    let k = factor / (1.0 + FALLOFF * distance.max(0.0));
    color.map(|c| (f64::from(c) * k).round().clamp(0.0, 255.0) as u8)
}

fn lerp(a: [u8; 3], b: [u8; 3], t: f64) -> [u8; 3] {
    let t = t.clamp(0.0, 1.0);
    let mut out = [0; 3];
    for ((o, a), b) in out.iter_mut().zip(a).zip(b) {
        *o = (f64::from(a) + (f64::from(b) - f64::from(a)) * t).round().clamp(0.0, 255.0) as u8;
    }
    out
}

/// The rows (or columns) whose pixel centres lie in `from..to`, clamped to `0..n`.
fn span(from: f64, to: f64, n: usize) -> Range<usize> {
    let clamp = |v: f64| if v.is_nan() { 0 } else { (v - 0.5).ceil().clamp(0.0, n as f64) as usize };
    clamp(from)..clamp(to)
}

/// The near face of `block` along the ray from (`ox`, `oy`) in direction (`dx`, `dy`): the ray
/// parameter at the hit (the forward depth, since the ray's forward component is 1) and the face's
/// shading factor. `None` when the ray misses or starts inside the block.
fn hit(block: &Block, ox: f64, oy: f64, dx: f64, dy: f64) -> Option<(f64, f64)> {
    let (tx0, tx1) = slab(ox, dx, block.min_x, block.max_x)?;
    let (ty0, ty1) = slab(oy, dy, block.min_y, block.max_y)?;
    let (near, far) = (tx0.max(ty0), tx1.min(ty1));
    if near > far || near < NEAR {
        return None;
    }
    Some((near, if tx0 >= ty0 { X_FACE } else { Y_FACE }))
}

/// Where a ray `o + t * d` is between `lo` and `hi` on one axis.
fn slab(o: f64, d: f64, lo: f64, hi: f64) -> Option<(f64, f64)> {
    if d.abs() < 1e-12 {
        return (lo..=hi).contains(&o).then_some((f64::NEG_INFINITY, f64::INFINITY));
    }
    let (a, b) = ((lo - o) / d, (hi - o) / d);
    Some((a.min(b), a.max(b)))
}

struct Camera {
    x: f64,
    y: f64,
    /// Unit forward and right vectors on the floor.
    forward: (f64, f64),
    right: (f64, f64),
    /// Pixels per unit of lateral (or vertical) offset at depth 1; pixels are square.
    focal: f64,
    half_w: f64,
    horizon: f64,
    w: f64,
}

impl Camera {
    fn new(pose: Pose, w: usize, h: usize) -> Self {
        let (sin, cos) = pose.heading.sin_cos();
        let half_w = w as f64 / 2.0;
        Camera {
            x: pose.x,
            y: pose.y,
            forward: (cos, sin),
            right: (sin, -cos),
            focal: half_w / HALF_FOV.tan(),
            half_w,
            horizon: h as f64 / 2.0,
            w: w as f64,
        }
    }

    /// The ray through the centre of column `col`, with a forward component of 1.
    fn ray(&self, col: usize) -> (f64, f64) {
        let across = (2.0 * (col as f64 + 0.5) / self.w - 1.0) * HALF_FOV.tan();
        (self.forward.0 + self.right.0 * across, self.forward.1 + self.right.1 * across)
    }

    /// The screen row of a point `z` metres above the floor at forward depth `depth`.
    fn screen_y(&self, z: f64, depth: f64) -> f64 {
        self.horizon - (z - CAMERA_HEIGHT) * self.focal / depth
    }

    /// Forward depth and screen column of a floor point.
    fn project(&self, x: f64, y: f64) -> (f64, f64) {
        let (dx, dy) = (x - self.x, y - self.y);
        let depth = dx * self.forward.0 + dy * self.forward.1;
        let lateral = dx * self.right.0 + dy * self.right.1;
        (depth, self.half_w + lateral * self.focal / depth)
    }
}

struct Frame<'a> {
    rgba: &'a mut [u8],
    depth: Vec<f64>,
    w: usize,
    h: usize,
}

impl Frame<'_> {
    /// Ceiling and floor gradients, darker towards the horizon.
    fn background(&mut self, horizon: f64) {
        let h = self.h as f64;
        for row in 0..self.h {
            let centre = row as f64 + 0.5;
            let color = if centre < horizon {
                lerp(CEILING_TOP, CEILING_HORIZON, centre / horizon)
            } else {
                lerp(FLOOR_HORIZON, FLOOR_NEAR, (centre - horizon) / (h - horizon))
            };
            let start = row * self.w * 4;
            if let Some(line) = self.rgba.get_mut(start..start + self.w * 4) {
                line.as_chunks_mut::<4>().0.fill([color[0], color[1], color[2], 255]);
            }
        }
    }

    /// Writes `color` at (`col`, `row`) if nothing nearer is there.
    fn put(&mut self, col: usize, row: usize, depth: f64, color: [u8; 3]) {
        let i = row * self.w + col;
        let Some(d) = self.depth.get_mut(i) else {
            return;
        };
        if depth >= *d {
            return;
        }
        if let Some(px) = self.rgba.get_mut(i * 4..i * 4 + 4) {
            *d = depth;
            px.copy_from_slice(&[color[0], color[1], color[2], 255]);
        }
    }

    /// Draws `sprite` as a billboard facing the camera.
    fn sprite(&mut self, cam: &Camera, sprite: &Sprite) {
        let (depth, centre_x) = cam.project(sprite.x, sprite.y);
        if !(depth >= NEAR && centre_x.is_finite()) {
            return;
        }
        let half = sprite.radius * cam.focal / depth;
        let cols = span(centre_x - half, centre_x + half, self.w);
        match sprite.shape {
            SpriteShape::Disc => {
                let centre_y = cam.screen_y(sprite.radius, depth);
                for row in span(centre_y - half, centre_y + half, self.h) {
                    for col in cols.clone() {
                        let u = (col as f64 + 0.5 - centre_x) / half;
                        let v = (row as f64 + 0.5 - centre_y) / half;
                        let r2 = u * u + v * v;
                        if r2 > 1.0 {
                            continue;
                        }
                        // Lit from above and to the left, like a ball under a ceiling light.
                        let n = (1.0 - r2).sqrt();
                        let light = (-0.4 * u - 0.5 * v + 0.77 * n).max(0.0);
                        self.put(col, row, depth, shade(sprite.color, depth, 0.35 + 0.75 * light));
                    }
                }
            }
            SpriteShape::Rect => {
                let top = cam.screen_y(sprite.height, depth);
                let bottom = cam.screen_y(0.0, depth);
                let light_rows = span(top, top + (bottom - top) / 4.0, self.h);
                let light_cols = span(centre_x - half / 5.0, centre_x + half / 5.0, self.w);
                let body = shade(sprite.color, depth, 1.0);
                let light = shade(DOCK_LIGHT, depth, 1.0);
                for row in span(top, bottom, self.h) {
                    for col in cols.clone() {
                        let lit = light_rows.contains(&row) && light_cols.contains(&col);
                        self.put(col, row, depth, if lit { light } else { body });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use std::f64::consts::PI;

    use super::*;
    use crate::{Bounds, SimRobot};

    const W: u32 = 160;
    const H: u32 = 120;

    fn frame(pose: Pose) -> Vec<u8> {
        let mut out = Vec::new();
        render(&World::demo(), pose, W, H, &mut out);
        out
    }

    fn pixel(out: &[u8], col: u32, row: u32) -> [u8; 4] {
        let i = ((row * W + col) * 4) as usize;
        match out.get(i..i + 4) {
            Some(&[r, g, b, a]) => [r, g, b, a],
            _ => unreachable!("pixel ({col}, {row}) outside the frame"),
        }
    }

    fn is_red(p: [u8; 4]) -> bool {
        let [r, g, b, _] = p.map(u32::from);
        r > 100 && r > 2 * g && r > 2 * b
    }

    #[test]
    fn fills_exactly_w_h_4_bytes() {
        for (w, h) in [(1, 1), (7, 3), (W, H), (640, 360)] {
            let mut out = vec![9; 17];
            render(&World::demo(), Pose { x: 1.0, y: 1.0, heading: 0.0 }, w, h, &mut out);
            assert_eq!(out.len(), (w * h * 4) as usize, "{w}x{h}");
            assert!(out.as_chunks::<4>().0.iter().all(|p| p[3] == 255), "opaque");
        }
        let mut out = vec![1; 100];
        render(&World::demo(), Pose::default(), 0, 10, &mut out);
        assert_eq!(out, Vec::<u8>::new());
    }

    #[test]
    fn deterministic_for_the_same_pose() {
        let pose = Pose { x: 2.3, y: 3.1, heading: 0.7 };
        assert_eq!(frame(pose), frame(pose));
        assert_ne!(frame(pose), frame(Pose { heading: 0.8, ..pose }));
    }

    #[test]
    fn facing_the_ball_from_1m_puts_red_near_the_centre() {
        let out = frame(Pose { x: 5.5, y: 4.5, heading: 0.0 });
        let (cx, cy) = (W / 2, H / 2);
        assert!(is_red(pixel(&out, cx, cy)), "centre {:?}", pixel(&out, cx, cy));
        let window: Vec<[u8; 4]> =
            (cx - 4..=cx + 4).flat_map(|c| (cy - 4..=cy + 4).map(move |r| (c, r))).map(|(c, r)| pixel(&out, c, r)).collect();
        let red = window.iter().filter(|p| is_red(**p)).count();
        assert!(red * 10 >= window.len() * 9, "{red} of {} red", window.len());
        let column_red = (0..H).filter(|&r| is_red(pixel(&out, cx, r))).count();
        assert!(column_red >= 10, "the ball is about 23 px tall at 1 m: {column_red}");
        assert!(!is_red(pixel(&out, 5, cy)), "the edge of the view is not the ball");

        let away = frame(Pose { x: 5.5, y: 4.5, heading: PI });
        assert!(!is_red(pixel(&away, cx, cy)), "looking away");
    }

    #[test]
    fn a_wall_half_a_metre_ahead_fills_the_centre_with_its_colour() {
        let world = World::demo();
        let east = world.blocks().iter().find(|b| b.min_x >= world.width()).map(|b| b.color);
        let Some(east) = east else { unreachable!("the demo room has an east wall") };
        let out = frame(Pose { x: 7.5, y: 3.0, heading: 0.0 });
        let [r, g, b] = shade(east, 0.5, X_FACE);
        assert_eq!(pixel(&out, W / 2, H / 2), [r, g, b, 255]);
        assert_ne!([r, g, b], east, "shaded by distance");
    }

    #[test]
    fn the_dock_is_drawn_on_the_floor() {
        let world = World::demo();
        let out = frame(Pose { x: 2.0, y: 0.5, heading: PI });
        let [r, g, b] = shade(world.dock().color, 1.5, 1.0);
        assert_eq!(pixel(&out, W / 2, H / 2 + 4), [r, g, b, 255]);
    }

    #[test]
    fn the_robot_renders_its_own_pose() {
        let robot = SimRobot::new(World::demo(), Bounds::default());
        let mut out = Vec::new();
        robot.render(W, H, &mut out);
        assert_eq!(out, frame(robot.pose()));
    }
}
