//! The overlay's input vocabulary: the plan §2.2 ink family, as the driver hands it over.
//!
//! The driver (Task 34, `edge/overlay.rs`) builds these from the core's `Command::Ink`, `Angle` and
//! `AnnotationsClear`. Every point is already in overlay pixels: an absolute point was mapped from
//! picture pixels at the command's epoch, and a relative point was mapped as a delta (scale only).
//! Names and colours stay strings, as the core's `Ink` carries them, so anything the decoder
//! (Task 32) should have refused is refused here once more ([`InkError`]) instead of drawn.

use std::fmt;

use crate::raster::BPP;

/// An overlay pixel position: x to the right, y down, the top-left pixel's corner at (0, 0).
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

impl Point {
    #[must_use]
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }

    #[must_use]
    pub fn offset(self, d: Self) -> Self {
        Self::new(self.x + d.x, self.y + d.y)
    }
}

/// One point of an ink command: absolute, or relative to the tool's previous point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Pt {
    Abs(Point),
    /// A `+` / `-` point: a delta from the tool's last point (or from the previous point of the
    /// same command).
    Rel(Point),
}

impl Pt {
    /// Parses a point string: `"x,y"` is absolute, and a first coordinate with a sign (`"+5,0"`,
    /// `"-3,4"`) makes the whole point relative. Like the core's decoder, only the first two
    /// comma-separated numbers count, and both must be finite.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let mut it = s.split(',');
        let xs = it.next()?.trim();
        let x = xs.parse::<f32>().ok().filter(|f| f.is_finite())?;
        let y = it.next()?.trim().parse::<f32>().ok().filter(|f| f.is_finite())?;
        let p = Point::new(x, y);
        Some(if xs.starts_with(['+', '-']) { Self::Rel(p) } else { Self::Abs(p) })
    }
}

/// `computer.ink`'s `tool`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Tool {
    Text1,
    Bg,
    /// `pen` is `Pen(1)`; `pen2`–`pen7` are `Pen(2)`–`Pen(7)`, each with its own state.
    Pen(u8),
    Selection,
    /// `eraser`, and its alias `erase`.
    Eraser,
}

impl Tool {
    /// How many tools keep state: `text1`, `bg`, seven pens, `selection`, `eraser`.
    pub const COUNT: usize = Self::ERASER_SLOT + 1;

    /// The pens, `pen` first: `PENS[n - 1]` is `Pen(n)`.
    pub const PENS: [&str; Self::PEN_COUNT as usize] = ["pen", "pen2", "pen3", "pen4", "pen5", "pen6", "pen7"];
    const PEN_COUNT: u8 = 7;
    /// Slots in the state table: `text1`, `bg`, the pens, then `selection` and `eraser`.
    const TEXT1_SLOT: usize = 0;
    const BG_SLOT: usize = 1;
    const SELECTION_SLOT: usize = Self::BG_SLOT + Self::PEN_COUNT as usize + 1;
    const ERASER_SLOT: usize = Self::SELECTION_SLOT + 1;

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        if let Some(i) = Self::PENS.iter().position(|p| *p == name) {
            return u8::try_from(i + 1).ok().map(Self::Pen);
        }
        Some(match name {
            "text1" => Self::Text1,
            "bg" => Self::Bg,
            "selection" => Self::Selection,
            "eraser" | "erase" => Self::Eraser,
            _ => return None,
        })
    }

    /// The tool's slot in the scene's state table, `< COUNT`; `None` for a pen outside 1–7.
    #[must_use]
    pub const fn index(self) -> Option<usize> {
        match self {
            Self::Text1 => Some(Self::TEXT1_SLOT),
            Self::Bg => Some(Self::BG_SLOT),
            Self::Pen(n @ 1..=Self::PEN_COUNT) => Some(Self::BG_SLOT + n as usize),
            Self::Pen(_) => None,
            Self::Selection => Some(Self::SELECTION_SLOT),
            Self::Eraser => Some(Self::ERASER_SLOT),
        }
    }
}

/// `computer.ink`'s `gesture`: `bg` takes on / off / move / down / lift, and `selection` takes
/// outline / copy / cut / paste. A stroke is the default. The recordings omit hold. For compatibility,
/// hold joins subsequent pen or eraser strokes, including absolute points, until lift.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Gesture {
    Stroke,
    Hold,
    On,
    Off,
    Move,
    Down,
    Lift,
    Outline,
    Copy,
    Cut,
    Paste,
}

impl Gesture {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "stroke" => Self::Stroke,
            "hold" => Self::Hold,
            "on" => Self::On,
            "off" => Self::Off,
            "move" => Self::Move,
            "down" => Self::Down,
            "lift" => Self::Lift,
            "outline" => Self::Outline,
            "copy" => Self::Copy,
            "cut" => Self::Cut,
            "paste" => Self::Paste,
            _ => return None,
        })
    }
}

/// A straight-alpha sRGB colour.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Color {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

/// The named set, matched without regard to case: the server's effective `ink` palette (plan §2.2,
/// `session.created.computer.drawing`: black, blue, cyan, gray, green, orange, primary, purple, red,
/// secondary, white, yellow), plus a few CSS keywords. The palette's names follow `SwiftUI`'s
/// standard colours, so `primary` is the light-mode label colour (black) and `secondary` the
/// secondary label colour (#3c3c43 at 60%); the rest keep their CSS values.
const NAMED: [(&str, [u8; 4]); 16] = [
    ("black", [0x00, 0x00, 0x00, 0xFF]),
    ("white", [0xFF, 0xFF, 0xFF, 0xFF]),
    ("red", [0xFF, 0x00, 0x00, 0xFF]),
    ("green", [0x00, 0x80, 0x00, 0xFF]),
    ("blue", [0x00, 0x00, 0xFF, 0xFF]),
    ("yellow", [0xFF, 0xFF, 0x00, 0xFF]),
    ("orange", [0xFF, 0xA5, 0x00, 0xFF]),
    ("purple", [0x80, 0x00, 0x80, 0xFF]),
    ("gray", [0x80, 0x80, 0x80, 0xFF]),
    ("cyan", [0x00, 0xFF, 0xFF, 0xFF]),
    ("primary", [0x00, 0x00, 0x00, 0xFF]),
    ("secondary", [0x3C, 0x3C, 0x43, 0x99]),
    ("pink", [0xFF, 0xC0, 0xCB, 0xFF]),
    ("grey", [0x80, 0x80, 0x80, 0xFF]),
    ("magenta", [0xFF, 0x00, 0xFF, 0xFF]),
    ("brown", [0xA5, 0x2A, 0x2A, 0xFF]),
];

impl Color {
    #[must_use]
    pub const fn rgb(r: u8, g: u8, b: u8) -> Self {
        Self { r, g, b, a: u8::MAX }
    }

    /// The named colours this parser knows, in order.
    pub fn names() -> impl Iterator<Item = &'static str> {
        NAMED.iter().map(|(n, _)| *n)
    }

    /// A named colour, or hex: `#rgb`, `#rgba`, `#rrggbb` or `#rrggbbaa`.
    #[must_use]
    pub fn parse(s: &str) -> Option<Self> {
        let s = s.trim();
        if let Some(hex) = s.strip_prefix('#') {
            return Self::hex(hex);
        }
        NAMED.iter().find(|(n, _)| n.eq_ignore_ascii_case(s)).map(|&(_, [r, g, b, a])| Self { r, g, b, a })
    }

    fn hex(h: &str) -> Option<Self> {
        /// Hex digits; one digit `d` of the short forms is the byte `d × 0x11` (`f` is `ff`).
        const RADIX: u32 = 16;
        const NIBBLE_BITS: u8 = 4;
        const SHORT: u8 = 0x11;
        let d: Vec<u8> = h.chars().map(|c| c.to_digit(RADIX).and_then(|v| u8::try_from(v).ok())).collect::<Option<_>>()?;
        let s = |v: &u8| v * SHORT;
        let l = |hi: &u8, lo: &u8| (hi << NIBBLE_BITS) | lo;
        match d.as_slice() {
            [r, g, b] => Some(Self::rgb(s(r), s(g), s(b))),
            [r, g, b, a] => Some(Self { r: s(r), g: s(g), b: s(b), a: s(a) }),
            [r1, r0, g1, g0, b1, b0] => Some(Self::rgb(l(r1, r0), l(g1, g0), l(b1, b0))),
            [r1, r0, g1, g0, b1, b0, a1, a0] => Some(Self { r: l(r1, r0), g: l(g1, g0), b: l(b1, b0), a: l(a1, a0) }),
            _ => None,
        }
    }

    /// Premultiplied components in 0..=1, with the alpha scaled by `alpha`.
    #[must_use]
    pub fn premul(self, alpha: f32) -> [f32; BPP] {
        let max = f32::from(u8::MAX);
        let a = f32::from(self.a) / max * alpha.clamp(0.0, 1.0);
        [f32::from(self.r) / max * a, f32::from(self.g) / max * a, f32::from(self.b) / max * a, a]
    }
}

/// One `computer.ink`, borrowed from the driver's buffers. The scene copies what it keeps.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Ink<'a> {
    pub tool: &'a str,
    pub gesture: Option<&'a str>,
    pub points: &'a [Pt],
    pub color: Option<&'a str>,
    /// Pen width, highlighter width, eraser width or text size, in overlay pixels.
    pub size: Option<f64>,
    pub text: Option<&'a str>,
    /// `@speed`, in overlay pixels a second along the stroke; `None` draws it at once.
    pub speed: Option<f64>,
}

/// A command the overlay draws.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command<'a> {
    Ink(Ink<'a>),
    /// `computer.angle`: a pointer with its tip at `at` (the caller's cursor, mapped), turned
    /// `degrees` clockwise from straight up.
    Angle {
        at: Point,
        degrees: f64,
    },
    /// `computer.annotations.clear`.
    Clear,
}

/// Why the scene refused a command. Refusals leave the drawing and tool state unchanged.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InkError {
    MissingSelection,
    EmptyClipboard,
    UnknownTool,
    UnknownGesture,
    /// A gesture the tool does not take (a pen with `copy`, `text1` with `on`).
    GestureNotForTool,
    BadColor,
    /// A size that is not finite and positive.
    BadSize,
    /// A speed that is not finite and positive.
    BadSpeed,
    /// Angle degrees that are not finite.
    BadAngle,
    /// The command alone would take more than a frame's work budget to draw
    /// ([`crate::scene::FRAME_WORK`]), as a very wide stroke zigzagging across the screen, or a cut
    /// would have to drop older ink to fit. Nothing of it is drawn, the ink and clipboard are kept as
    /// they were, and the refusal is counted.
    TooMuchInk,
}

impl fmt::Display for InkError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            Self::MissingSelection => "copy or cut requires a selection",
            Self::EmptyClipboard => "paste requires a previous copy or cut",
            Self::UnknownTool => "unknown ink tool",
            Self::UnknownGesture => "unknown ink gesture",
            Self::GestureNotForTool => "gesture not taken by this ink tool",
            Self::BadColor => "colour is neither a known name nor hex",
            Self::BadSize => "size is not finite and positive",
            Self::BadSpeed => "speed is not finite and positive",
            Self::BadAngle => "angle is not finite",
            Self::TooMuchInk => "the ink would take more than a frame's work budget to draw",
        })
    }
}

impl std::error::Error for InkError {}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn points_parse_absolute_and_relative() {
        assert_eq!(Pt::parse("10,20"), Some(Pt::Abs(Point::new(10.0, 20.0))));
        assert_eq!(Pt::parse(" +5, -3 "), Some(Pt::Rel(Point::new(5.0, -3.0))));
        assert_eq!(Pt::parse("-2,4,9"), Some(Pt::Rel(Point::new(-2.0, 4.0))));
        assert_eq!(Pt::parse("1"), None);
        assert_eq!(Pt::parse("inf,2"), None);
        assert_eq!(Pt::parse("a,b"), None);
    }

    #[test]
    fn tools_and_gestures_parse() {
        assert_eq!(Tool::parse("erase"), Some(Tool::Eraser));
        assert_eq!(Tool::parse("pen7"), Some(Tool::Pen(7)));
        assert_eq!(Tool::parse("pen8"), None);
        assert_eq!(Tool::Pen(0).index(), None);
        let idx: Vec<_> = ["text1", "bg", "pen", "pen2", "pen3", "pen4", "pen5", "pen6", "pen7", "selection", "eraser"]
            .iter()
            .map(|n| Tool::parse(n).and_then(Tool::index))
            .collect();
        assert_eq!(idx, (0..Tool::COUNT).map(Some).collect::<Vec<_>>());
        assert_eq!(Gesture::parse("lift"), Some(Gesture::Lift));
        assert_eq!(Gesture::parse("up"), None);
    }

    #[test]
    fn colours_parse_named_and_hex() {
        assert_eq!(Color::parse("Blue"), Some(Color::rgb(0, 0, 255)));
        assert_eq!(Color::parse("#f80"), Some(Color::rgb(0xFF, 0x88, 0x00)));
        assert_eq!(Color::parse("#11223380"), Some(Color { r: 0x11, g: 0x22, b: 0x33, a: 0x80 }));
        assert_eq!(Color::parse("#12345"), None);
        assert_eq!(Color::parse("#+1+2+3"), None);
        assert_eq!(Color::parse("chartreuse"), None);
        assert_eq!(Color::names().count(), NAMED.len());
    }
}
