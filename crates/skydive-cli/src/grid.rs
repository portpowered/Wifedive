//! The toy grid game (`wifedive run --grid`): a blue square walks a 16×12 grid to a red door, which
//! moves on each time it is reached. Drawn in-process at 320×240, on every OS.

use std::sync::{Arc, Mutex, PoisonError};

use skydive::{Button, InputError, InputSink, Key, Size};

/// The surface: small enough that the model gets it unscaled.
pub const SIZE: Size = Size::new(320, 240);
const CELL: u32 = 20;
const COLS: u32 = SIZE.width / CELL;
const ROWS: u32 = SIZE.height / CELL;
/// Where the door goes, in turn.
const DOORS: [(u32, u32); 5] = [(12, 8), (3, 10), (14, 2), (7, 5), (1, 1)];

/// What the model is told when the command line gives no `--instructions`.
pub const INSTRUCTIONS: &str = "You walk around a grid world. The arrow keys move the blue square one cell. \
Walk it to the red door; the door moves somewhere else each time you reach it.";

/// A step.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Dir {
    Up,
    Down,
    Left,
    Right,
}

impl Dir {
    /// The arrow key for this step.
    #[must_use]
    pub const fn key(self) -> Key {
        match self {
            Dir::Up => Key::ARROW_UP,
            Dir::Down => Key::ARROW_DOWN,
            Dir::Left => Key::ARROW_LEFT,
            Dir::Right => Key::ARROW_RIGHT,
        }
    }
}

/// The step a key stands for: the arrows, and W, A, S, D.
#[must_use]
pub fn dir_of(key: Key) -> Option<Dir> {
    Some(match key {
        Key::ARROW_UP => Dir::Up,
        Key::ARROW_DOWN => Dir::Down,
        Key::ARROW_LEFT => Dir::Left,
        Key::ARROW_RIGHT => Dir::Right,
        k if Some(k) == Key::letter('w') => Dir::Up,
        k if Some(k) == Key::letter('s') => Dir::Down,
        k if Some(k) == Key::letter('a') => Dir::Left,
        k if Some(k) == Key::letter('d') => Dir::Right,
        _ => return None,
    })
}

/// The game's state.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct World {
    pub player: (u32, u32),
    pub door: (u32, u32),
    /// Steps taken (a refused step into a wall does not count).
    pub steps: u64,
    /// Doors reached.
    pub doors: u64,
    /// Inputs taken: the sequence number a picture shows the effect of.
    pub seen: u64,
}

impl Default for World {
    fn default() -> Self {
        World { player: (1, 1), door: DOORS[0], steps: 0, doors: 0, seen: 0 }
    }
}

impl World {
    /// One step; false into a wall.
    pub fn step(&mut self, dir: Dir) -> bool {
        let (x, y) = self.player;
        let next = match dir {
            Dir::Up if y > 0 => (x, y - 1),
            Dir::Down if y + 1 < ROWS => (x, y + 1),
            Dir::Left if x > 0 => (x - 1, y),
            Dir::Right if x + 1 < COLS => (x + 1, y),
            _ => return false,
        };
        self.player = next;
        self.steps += 1;
        if next == self.door {
            self.doors += 1;
            let i = usize::try_from(self.doors).unwrap_or(0) % DOORS.len();
            self.door = if DOORS[i] == next { DOORS[(i + 1) % DOORS.len()] } else { DOORS[i] };
        }
        true
    }

    /// The step towards `(cx, cy)` (a cell), along the longer way first; `None` when there.
    #[must_use]
    pub fn toward(&self, (cx, cy): (u32, u32)) -> Option<Dir> {
        let (x, y) = self.player;
        let (dx, dy) = (i64::from(cx) - i64::from(x), i64::from(cy) - i64::from(y));
        if dx == 0 && dy == 0 {
            None
        } else if dx.abs() >= dy.abs() {
            Some(if dx > 0 { Dir::Right } else { Dir::Left })
        } else {
            Some(if dy > 0 { Dir::Down } else { Dir::Up })
        }
    }

    /// The cell under a surface pixel.
    #[must_use]
    pub fn cell_at(x: u32, y: u32) -> (u32, u32) {
        ((x / CELL).min(COLS - 1), (y / CELL).min(ROWS - 1))
    }

    /// The picture, RGBA at [`SIZE`], into `out`.
    pub fn draw(&self, out: &mut Vec<u8>) {
        out.clear();
        out.resize(SIZE.width as usize * SIZE.height as usize * 4, 0);
        for (i, px) in out.as_chunks_mut::<4>().0.iter_mut().enumerate() {
            let i = u32::try_from(i).unwrap_or(0);
            let (x, y) = (i % SIZE.width, i / SIZE.width);
            let cell = Self::cell_at(x, y);
            let edge = x % CELL == 0 || y % CELL == 0;
            let inset = (2..CELL - 2).contains(&(x % CELL)) && (2..CELL - 2).contains(&(y % CELL));
            let rgb = if cell == self.player && inset {
                [40, 90, 230]
            } else if cell == self.door && inset {
                [220, 40, 40]
            } else if edge {
                [190, 190, 190]
            } else {
                [245, 245, 240]
            };
            px.copy_from_slice(&[rgb[0], rgb[1], rgb[2], 255]);
        }
    }
}

/// The world as the call and the drawing thread share it.
pub type Shared = Arc<Mutex<World>>;

/// The game's input: arrow keys (and W, A, S, D) step; a left click steps once towards the cell
/// clicked; typed `w`, `a`, `s`, `d` step too.
pub struct GridInput {
    world: Shared,
    at: (u32, u32),
}

impl GridInput {
    #[must_use]
    pub fn new(world: Shared) -> GridInput {
        GridInput { world, at: (SIZE.width / 2, SIZE.height / 2) }
    }

    fn with<T>(&self, f: impl FnOnce(&mut World) -> T) -> T {
        let mut w = self.world.lock().unwrap_or_else(PoisonError::into_inner);
        w.seen += 1;
        f(&mut w)
    }
}

impl InputSink for GridInput {
    fn pointer(&mut self, x: u32, y: u32) -> Result<(), InputError> {
        self.at = (x, y);
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), InputError> {
        if button == Button::Left && down {
            let target = World::cell_at(self.at.0, self.at.1);
            self.with(|w| w.toward(target).map(|d| w.step(d)));
        }
        Ok(())
    }

    fn wheel(&mut self, _: i32, _: i32) -> Result<(), InputError> {
        Ok(())
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), InputError> {
        if down && let Some(d) = dir_of(key) {
            self.with(|w| w.step(d));
        }
        Ok(())
    }

    fn text(&mut self, text: &str) -> Result<(), InputError> {
        for ch in text.chars() {
            if let Some(d) = Key::letter(ch).and_then(dir_of) {
                self.with(|w| w.step(d));
            }
        }
        Ok(())
    }

    fn acknowledged(&self) -> u64 {
        self.world.lock().unwrap_or_else(PoisonError::into_inner).seen
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn steps_stop_at_the_walls() {
        let mut w = World { player: (0, 0), ..World::default() };
        assert!(!w.step(Dir::Up) && !w.step(Dir::Left));
        assert!(w.step(Dir::Right));
        assert_eq!((w.player, w.steps), ((1, 0), 1));
        let mut w = World { player: (COLS - 1, ROWS - 1), ..World::default() };
        assert!(!w.step(Dir::Right) && !w.step(Dir::Down));
    }

    #[test]
    fn reaching_the_door_counts_and_moves_it() {
        let mut w = World { player: (11, 8), ..World::default() };
        assert!(w.step(Dir::Right));
        assert_eq!((w.doors, w.door), (1, DOORS[1]));
    }

    #[test]
    fn walking_towards_the_door_reaches_it() {
        let mut w = World::default();
        for _ in 0..200 {
            if let Some(d) = w.toward(w.door) {
                w.step(d);
            }
        }
        assert!(w.doors >= 5, "{w:?}");
    }

    #[test]
    fn keys_clicks_and_text_drive_it() {
        let world: Shared = Arc::default();
        let mut input = GridInput::new(world.clone());
        input.key(Key::ARROW_RIGHT, true).unwrap_or_default();
        input.key(Key::ARROW_RIGHT, false).unwrap_or_default();
        input.text("sd").unwrap_or_default();
        // A click two cells to the right of (3, 2): one step right.
        input.pointer(5 * CELL + 3, 2 * CELL + 3).unwrap_or_default();
        input.button(Button::Left, true).unwrap_or_default();
        input.button(Button::Left, false).unwrap_or_default();
        let w = world.lock().unwrap_or_else(PoisonError::into_inner).clone();
        assert_eq!((w.player, w.steps), ((4, 2), 4));
        assert_eq!(input.acknowledged(), 4);
    }

    #[test]
    fn the_picture_shows_the_player_and_the_door() {
        let w = World::default();
        let mut px = Vec::new();
        w.draw(&mut px);
        let at = |x: u32, y: u32| {
            let i = (y * SIZE.width + x) as usize * 4;
            [px[i], px[i + 1], px[i + 2]]
        };
        assert_eq!(px.len(), (SIZE.width * SIZE.height * 4) as usize);
        assert_eq!(at(CELL + CELL / 2, CELL + CELL / 2), [40, 90, 230]);
        assert_eq!(at(12 * CELL + CELL / 2, 8 * CELL + CELL / 2), [220, 40, 40]);
        assert_eq!(at(5 * CELL + CELL / 2, 5 * CELL + CELL / 2), [245, 245, 240]);
    }
}
