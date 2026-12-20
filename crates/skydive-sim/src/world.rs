//! The room: walls and furniture as axis-aligned boxes, plus the dock and the ball as sprites.
//!
//! Coordinates are metres on the floor plane: `x` to the east, `y` to the north, the room spans
//! `0..width` by `0..depth`. Heights are metres above the floor.

/// An axis-aligned box standing on the floor: a wall or a piece of furniture.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Block {
    pub min_x: f64,
    pub min_y: f64,
    pub max_x: f64,
    pub max_y: f64,
    /// Height above the floor, in metres.
    pub height: f64,
    /// RGB colour of its faces before shading.
    pub color: [u8; 3],
}

/// How a sprite is drawn.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SpriteShape {
    /// A disc of `radius`, its centre `radius` above the floor (a ball).
    Disc,
    /// A rectangle `2 * radius` wide and `height` tall, standing on the floor (the dock).
    Rect,
}

/// A billboard drawn facing the camera: the ball or the dock.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Sprite {
    pub x: f64,
    pub y: f64,
    /// Radius of a disc, or half the width of a rectangle, in metres.
    pub radius: f64,
    /// Height of a rectangle in metres (a disc is `2 * radius` tall).
    pub height: f64,
    pub color: [u8; 3],
    pub shape: SpriteShape,
    /// Whether the robot collides with it (as a circle of `radius`).
    pub solid: bool,
}

/// The simulated room.
#[derive(Clone, Debug, PartialEq)]
pub struct World {
    width: f64,
    depth: f64,
    ceiling: f64,
    blocks: Vec<Block>,
    dock: Sprite,
    ball: Sprite,
}

const WALL_THICKNESS: f64 = 0.2;

impl World {
    /// An 8 m by 6 m living room: four walls of different colours, a couch along the north wall, a
    /// table in the middle, the dock in the south-west corner at (0.5, 0.5) and a red ball at
    /// (6.5, 4.5).
    #[must_use]
    pub fn demo() -> World {
        let (width, depth, ceiling) = (8.0, 6.0, 2.5);
        let t = WALL_THICKNESS;
        let wall = |min_x, min_y, max_x, max_y, color| Block { min_x, min_y, max_x, max_y, height: ceiling, color };
        let blocks = vec![
            // South, north, west and east walls, just outside the room.
            wall(-t, -t, width + t, 0.0, [196, 180, 150]),
            wall(-t, depth, width + t, depth + t, [150, 180, 205]),
            wall(-t, 0.0, 0.0, depth, [165, 200, 155]),
            wall(width, 0.0, width + t, depth, [215, 165, 135]),
            // Couch along the north wall.
            Block { min_x: 2.5, min_y: 5.1, max_x: 4.5, max_y: depth, height: 0.85, color: [70, 90, 150] },
            // Table in the middle of the room.
            Block { min_x: 3.2, min_y: 2.2, max_x: 4.4, max_y: 3.0, height: 0.75, color: [140, 95, 60] },
        ];
        let dock = Sprite { x: 0.5, y: 0.5, radius: 0.17, height: 0.1, color: [40, 40, 48], shape: SpriteShape::Rect, solid: false };
        let ball = Sprite { x: 6.5, y: 4.5, radius: 0.1, height: 0.2, color: [220, 30, 30], shape: SpriteShape::Disc, solid: true };
        World { width, depth, ceiling, blocks, dock, ball }
    }

    /// Whether a circle of `radius` centred at (`x`, `y`) is inside the room and clear of every
    /// block and solid sprite. Touching counts as free.
    #[must_use]
    pub fn is_free(&self, x: f64, y: f64, radius: f64) -> bool {
        if !(x.is_finite() && y.is_finite() && radius.is_finite()) || radius < 0.0 {
            return false;
        }
        if x - radius < 0.0 || y - radius < 0.0 || x + radius > self.width || y + radius > self.depth {
            return false;
        }
        let clear_of_blocks = self.blocks.iter().all(|b| {
            let dx = x - x.clamp(b.min_x, b.max_x);
            let dy = y - y.clamp(b.min_y, b.max_y);
            dx * dx + dy * dy >= radius * radius
        });
        let clear_of_sprites = self.sprites().iter().filter(|s| s.solid).all(|s| {
            let reach = radius + s.radius;
            let (dx, dy) = (x - s.x, y - s.y);
            dx * dx + dy * dy >= reach * reach
        });
        clear_of_blocks && clear_of_sprites
    }

    /// Width of the room along `x`, in metres.
    #[must_use]
    pub fn width(&self) -> f64 {
        self.width
    }

    /// Depth of the room along `y`, in metres.
    #[must_use]
    pub fn depth(&self) -> f64 {
        self.depth
    }

    /// Height of the ceiling, in metres.
    #[must_use]
    pub fn ceiling(&self) -> f64 {
        self.ceiling
    }

    /// Walls and furniture.
    #[must_use]
    pub fn blocks(&self) -> &[Block] {
        &self.blocks
    }

    /// The charging dock.
    #[must_use]
    pub fn dock(&self) -> &Sprite {
        &self.dock
    }

    /// The red ball.
    #[must_use]
    pub fn ball(&self) -> &Sprite {
        &self.ball
    }

    /// The dock and the ball.
    #[must_use]
    pub fn sprites(&self) -> [&Sprite; 2] {
        [&self.dock, &self.ball]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const R: f64 = 0.17;

    #[test]
    fn centre_of_the_room_is_free() {
        let w = World::demo();
        assert!(w.is_free(1.0, 1.0, R), "the robot's start");
        assert!(w.is_free(2.0, 4.0, R));
        assert!(w.is_free(6.0, 2.0, R));
    }

    #[test]
    fn walls_block() {
        let w = World::demo();
        assert!(!w.is_free(0.1, 3.0, R), "west wall");
        assert!(!w.is_free(7.9, 3.0, R), "east wall");
        assert!(!w.is_free(4.0, 0.1, R), "south wall");
        assert!(!w.is_free(6.0, 5.9, R), "north wall");
        assert!(!w.is_free(-1.0, 3.0, R), "outside the room");
        assert!(!w.is_free(9.0, 3.0, R), "outside the room");
        assert!(w.is_free(R, 3.0, R), "touching the west wall is free");
    }

    #[test]
    fn couch_and_table_block() {
        let w = World::demo();
        assert!(!w.is_free(3.5, 5.0, R), "just in front of the couch");
        assert!(!w.is_free(3.5, 5.5, R), "on the couch");
        assert!(w.is_free(3.5, 4.8, R), "clear of the couch");
        assert!(!w.is_free(3.8, 2.6, R), "inside the table");
        assert!(!w.is_free(3.8, 2.1, R), "brushing the table");
        assert!(w.is_free(3.8, 1.9, R), "clear of the table");
    }

    #[test]
    fn ball_is_solid_and_dock_is_not() {
        let w = World::demo();
        assert!(!w.is_free(6.5, 4.5, R));
        assert!(!w.is_free(6.3, 4.5, R));
        assert!(w.is_free(6.2, 4.5, R));
        assert!(w.is_free(0.5, 0.5, R), "the robot can drive onto its dock");
    }

    #[test]
    fn nonsense_is_not_free() {
        let w = World::demo();
        assert!(!w.is_free(f64::NAN, 1.0, R));
        assert!(!w.is_free(1.0, f64::INFINITY, R));
        assert!(!w.is_free(1.0, 1.0, -0.1));
    }

    #[test]
    fn demo_layout() {
        let w = World::demo();
        assert_eq!((w.width(), w.depth()), (8.0, 6.0));
        assert_eq!((w.dock().x, w.dock().y), (0.5, 0.5));
        assert_eq!((w.ball().x, w.ball().y), (6.5, 4.5));
        assert_eq!(w.blocks().len(), 6, "four walls, a couch and a table");
        let mut colors: Vec<[u8; 3]> = w.blocks().iter().map(|b| b.color).collect();
        colors.extend(w.sprites().iter().map(|s| s.color));
        let count = colors.len();
        colors.sort_unstable();
        colors.dedup();
        assert_eq!(colors.len(), count, "every block and sprite has its own colour");
    }
}
