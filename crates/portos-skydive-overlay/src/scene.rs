//! The retained scene: everything the model has drawn, in order, with each tool's state.
//!
//! - Pens `pen`, `pen2`–`pen7`, `text1`, `bg`, `selection` and the eraser each keep their own
//!   colour, size and last point. A `+` / `-` point is relative to the tool's last point (a pen
//!   with no last point starts from the origin); a command whose first point is relative continues
//!   the tool's previous line instead of starting a new one.
//! - `bg` is a translucent highlighter drawn **under** everything already drawn: `on [colour]`
//!   sets the background of subsequent labels. `down [colour] [size]` puts the highlighter down
//!   at its points, or as a dot at its last point. This does not change the label background.
//!   `move points` draws while it is down and only moves it otherwise, `lift` raises it and `off`
//!   raises it and disables the background for future labels. Its strokes stay until erased or cleared.
//! - The eraser clears everything drawn before it under its stroke.
//! - `@speed` animates a stroke from the scene's time when it is applied: [`Scene::advance`] moves
//!   the clock, the renderer reveals `speed × elapsed` pixels of its length, and
//!   [`Scene::next_due`] says when the next frame is due. With [`Scene::set_text_reveal`] a label
//!   writes itself in the same way ([`crate::reveal`]).
//! - Ink drawn in about the same place is one group ([`crate::group`]), and a label written over
//!   an earlier label replaces it: [`Scene::groups`] lists each group with its bounds, and
//!   [`Scene::remove_group`] closes one; the rest render exactly as before.
//! - The selection (`scene::clip`) copies, cuts and pastes the composited ink: what the overlay shows
//!   inside the outline, erasures included.
//! - Bounded: at most [`MAX_STROKES`] strokes (text and pastes count as one), [`MAX_POINTS`]
//!   points and [`MAX_BITMAP_BYTES`] of text masks and pasted pixels. Past that the oldest stroke
//!   is dropped and counted.
//! - **Work budget.** Each stroke, text, paste and cut carries an estimate of the work drawing it
//!   takes ([`FRAME_WORK`] says what is charged), never below what [`crate::render`] counts, for any
//!   buffer. The scene keeps their sum, plus the selection outline's, the pointer's and the row
//!   buffer's, within [`FRAME_WORK`], so one render does a bounded, deterministic amount of work. A
//!   command whose own ink would exceed the budget is refused with [`InkError::TooMuchInk`] and
//!   draws nothing; otherwise the oldest strokes are dropped to make room, like the other bounds.
//!   A cut is the exception: one that would drop any ink is refused instead, since a paste could
//!   not put that ink back.

mod chain;
mod clip;
mod label;
mod place;

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;
use std::time::Duration;

use crate::group::{Bounds, GroupId};
use crate::ink::{Color, Command, Gesture, Ink, InkError, Point, Pt, Tool};
use crate::raster::{Rgba, item_cost, pointer_cost};
use crate::select::Region;
use crate::text::{BitmapFont, Glyphs, Mask};
use chain::joins;
pub(crate) use chain::same_line;
use clip::Clip;
pub use clip::{MAX_CLIP_PIXELS, MAX_REGION_POINTS};

/// At most this many strokes (pen, highlighter, eraser or text) are kept.
pub const MAX_STROKES: usize = 4096;
/// At most this many points across all strokes.
pub const MAX_POINTS: usize = 262_144;
/// At most this many bytes of text coverage masks and pasted pixels in all (64 MiB).
pub const MAX_BITMAP_BYTES: usize = 64 << 20;
/// The most work one render may count: the scene's [work budget](self), about sixteen times every
/// pixel of a 1080p frame.
///
/// What is charged, one unit each: a stroke's coverage evaluation of a pixel, and its compositing
/// of a pixel onto the buffer (over the union of the intervals its segments touched on a row);
/// each pixel a text mask, pasted image or pointer fill goes over; each pixel a cut clears, plus
/// one crossing test an outline edge a row; and once a render, the strokes' row buffer
/// ([`ROW_WORK`]). Clearing the output buffer before drawing is not counted: it is the caller's
/// buffer, proportional to its size and not to the ink. Charging compositing as well as
/// evaluation doubles a stroke's estimate, so this is twice round one's 2^24, for about the same
/// ink, and room for [`MAX_POINTS`] points in 1 px strokes.
pub const FRAME_WORK: u64 = 1 << 25;
/// The part of [`FRAME_WORK`] kept for the angle pointer, at any angle.
pub const POINTER_WORK: u64 = 1 << 13;
/// The part of [`FRAME_WORK`] kept for the strokes' row buffer: one float a buffer column,
/// allocated and charged once a render by the first stroke (outlines and the pointer's edge
/// included), and sized for the widest buffer, a [`crate::raster::MAX_SIDE`] row.
pub const ROW_WORK: u64 = 1 << 14;
/// What every frame keeps back from [`FRAME_WORK`] beside the ink.
const RESERVE: u64 = POINTER_WORK + ROW_WORK;
/// `text1`'s default size: the profile `context` line.
pub const TEXT_SIZE: f32 = 11.9;
/// Degrees in a turn; the pointer's angle is kept within one.
const FULL_TURN: f64 = 360.0;
/// The render interval while a stroke animates.
pub const FRAME: Duration = Duration::from_millis(16);

pub const PEN_COLOR: Color = Color::rgb(0xFF, 0x00, 0x00);
pub const PEN_SIZE: f32 = 4.0;
pub const TEXT_COLOR: Color = Color::rgb(0x00, 0x00, 0x00);
pub const BG_COLOR: Color = Color::rgb(0xFF, 0xFF, 0x00);
pub const BG_SIZE: f32 = 24.0;
/// The highlighter's opacity on top of its colour's own alpha.
pub const BG_ALPHA: f32 = 0.35;
pub const ERASER_SIZE: f32 = 20.0;
/// Stroke widths are clamped to this (overlay pixels).
pub const MAX_WIDTH: f32 = 1024.0;
/// Text sizes are clamped to this (overlay pixels a line).
pub const MAX_TEXT_SIZE: f32 = 512.0;

/// How an item composites.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Kind {
    Pen,
    Highlight,
    Erase,
    Text,
    /// Pasted pixels: `image` with its top-left at the one point.
    Image,
    /// A selection cut: clears what was drawn before it inside the polygon `points`, within `limit`.
    Cut,
}

/// A stroke being revealed at `speed` pixels a second from `start`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Anim {
    pub start: Duration,
    pub speed: f64,
}

/// One drawn thing. Text and pastes have one point, their top-left.
#[derive(Debug, Clone)]
pub(crate) struct Item {
    pub kind: Kind,
    pub color: Color,
    pub width: f32,
    pub points: Vec<Point>,
    /// A stroke's drawn line: the smooth curve through `points` ([`crate::smooth`]); empty for
    /// anything else.
    pub path: Vec<Point>,
    /// The line a stroke belongs to ([`chain`]): the number ([`Item::piece`]) of its first command.
    pub chain: Option<u64>,
    /// The points beside a stroke's ends on the line it continues and the one continuing it.
    pub lead: Option<Point>,
    pub tail: Option<Point>,
    /// The length of `path`.
    pub length: f64,
    pub anim: Option<Anim>,
    pub mask: Option<Arc<Mask>>,
    pub background: Option<Color>,
    pub image: Option<Arc<Rgba>>,
    pub limit: Option<Bounds>,
    /// The item's group; `None` for a cut, which is not closable.
    pub group: Option<GroupId>,
    /// The command that drew it: its number among the scene's drawing commands, from the same
    /// counter as group ids (0 for a cut).
    pub piece: u64,
    /// An upper bound on the work of drawing all of it ([`crate::raster::item_cost`]).
    pub cost: u64,
}

impl Item {
    fn stroke(kind: Kind, color: Color, width: f32, points: Vec<Point>, speed: Option<f64>, now: Duration) -> Self {
        let anim = speed.map(|speed| Anim { start: now, speed });
        let mut item = Self {
            kind,
            color,
            width,
            points,
            path: Vec::new(),
            chain: None,
            lead: None,
            tail: None,
            length: 0.0,
            anim,
            mask: None,
            background: None,
            image: None,
            limit: None,
            group: None,
            piece: 0,
            cost: 0,
        };
        item.trace();
        item
    }

    fn bitmap_bytes(&self) -> usize {
        self.mask.as_ref().map_or(0, |m| m.len()) + self.image.as_ref().map_or(0, |i| i.data().len())
    }

    /// The pixels of the stroke revealed at `now`.
    pub fn revealed(&self, now: Duration) -> f64 {
        match self.anim {
            None => self.length,
            Some(a) => (now.saturating_sub(a.start).as_secs_f64() * a.speed).min(self.length),
        }
    }

    /// When the animation ends; `Duration::MAX` if never.
    fn ends(&self) -> Option<Duration> {
        let a = self.anim?;
        let secs = Duration::try_from_secs_f64(self.length / a.speed).unwrap_or(Duration::MAX);
        Some(a.start.saturating_add(secs))
    }
}

pub(crate) fn dist(a: Point, b: Point) -> f64 {
    f64::from(b.x - a.x).hypot(f64::from(b.y - a.y))
}

/// What the scene has done since it was made.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    /// Commands drawn (or that changed tool state).
    pub applied: u64,
    /// Commands refused as [`InkError`], including missing selection state and excessive work.
    pub refused: u64,
    /// Strokes dropped (oldest first) to stay within the bounds and the work budget, points cut
    /// from a stroke longer than [`MAX_POINTS`], and copies cut to [`MAX_CLIP_PIXELS`] or outlines to
    /// [`MAX_REGION_POINTS`].
    pub dropped: u64,
}

#[derive(Debug, Clone, Copy, Default)]
struct ToolState {
    color: Option<Color>,
    size: Option<f32>,
    last: Option<Point>,
    held: bool,
    /// The line the tool's last stroke belongs to, which a joined stroke continues.
    chain: Option<u64>,
}

/// How a command's points join the tool's last point.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Join {
    Never,
    IfRelative,
    Always,
}

/// The validated optional fields of an ink command.
#[derive(Debug, Clone, Copy)]
struct Style {
    color: Option<Color>,
    size: Option<f32>,
    speed: Option<f64>,
}

/// The angle pointer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct Pointer {
    pub at: Point,
    pub degrees: f32,
}

/// The retained scene. `G` lays out `text1`.
#[derive(Debug)]
pub struct Scene<G = BitmapFont> {
    pub(crate) glyphs: G,
    items: VecDeque<Item>,
    points: usize,
    bitmap_bytes: usize,
    /// The items' summed [`Item::cost`].
    work: u64,
    tools: [ToolState; Tool::COUNT],
    text_background: Option<Color>,
    /// The default rate labels write in at (overlay pixels a second); `None`: they show at once.
    text_reveal: Option<f64>,
    bg_down: bool,
    selection: Option<Region>,
    /// The selection outline's work.
    selection_work: u64,
    clip: Option<Clip>,
    pointer: Option<Pointer>,
    now: Duration,
    counters: Counters,
    /// The last drawing command's number, which is also the last group id handed out; never goes back.
    last_group: u64,
    /// The group the command being applied drew into.
    drawing: Option<GroupId>,
}

impl Default for Scene<BitmapFont> {
    fn default() -> Self {
        Self::new(BitmapFont)
    }
}

impl<G: Glyphs> Scene<G> {
    #[must_use]
    pub fn new(glyphs: G) -> Self {
        Self {
            glyphs,
            items: VecDeque::new(),
            points: 0,
            bitmap_bytes: 0,
            work: 0,
            tools: [ToolState::default(); Tool::COUNT],
            text_background: None,
            text_reveal: None,
            bg_down: false,
            selection: None,
            selection_work: 0,
            clip: None,
            pointer: None,
            now: Duration::ZERO,
            counters: Counters::default(),
            last_group: 0,
            drawing: None,
        }
    }

    /// Draws one command at the scene's current time, and returns the group it drew into: the
    /// group of the ink it landed near, or a new one ([`crate::group`]); `None` when it drew nothing
    /// (as `bg on` or `selection copy`). A refused command leaves the scene as it was.
    pub fn apply(&mut self, cmd: &Command<'_>) -> Result<Option<GroupId>, InkError> {
        self.drawing = None;
        let saved = (self.tools, self.text_background, self.bg_down);
        let r = match cmd {
            Command::Ink(ink) => self.ink(ink),
            Command::Angle { at, degrees } => self.angle(*at, *degrees),
            Command::Clear => {
                self.clear();
                Ok(())
            }
        };
        if r.is_ok() {
            self.counters.applied += 1;
        } else {
            (self.tools, self.text_background, self.bg_down) = saved;
            self.counters.refused += 1;
        }
        r.map(|()| self.drawing.take())
    }

    /// Every group that still has a stroke, oldest first, with its bounds.
    #[must_use]
    pub fn groups(&self) -> Vec<(GroupId, Bounds)> {
        let mut all: BTreeMap<GroupId, Bounds> = BTreeMap::new();
        for item in &self.items {
            if let (Some(g), Some(b)) = (item.group, Bounds::of_item(item)) {
                all.entry(g).and_modify(|u| *u = u.union(b)).or_insert(b);
            }
        }
        all.into_iter().collect()
    }

    /// Whether the last drawing command, which drew into group `id`, drew a pen or highlighter
    /// stroke with nonzero opacity in the 8-bit surface (not whether earlier ink of the group
    /// did). Use the resolved (possibly inherited) tool colour, including the highlighter's extra
    /// opacity factor.
    #[must_use]
    pub fn is_ink_stroke(&self, id: GroupId) -> bool {
        self.items.iter().rev().any(|item| {
            item.group == Some(id)
                && item.piece == self.last_group
                && match item.kind {
                    Kind::Pen => item.color.a > 0,
                    Kind::Highlight => (f32::from(item.color.a) * BG_ALPHA).round() > 0.0,
                    _ => false,
                }
        })
    }

    /// The group's bounds; `None` once it has no stroke left.
    #[must_use]
    pub fn group_bounds(&self, id: GroupId) -> Option<Bounds> {
        self.items.iter().filter(|i| i.group == Some(id)).filter_map(Bounds::of_item).reduce(Bounds::union)
    }

    /// Closes one group: its strokes and text go, everything else stays as drawn. `false` if the
    /// group had nothing left. Its id is never handed out again.
    pub fn remove_group(&mut self, id: GroupId) -> bool {
        let before = self.items.len();
        self.items.retain(|i| i.group != Some(id));
        self.recount();
        self.items.len() != before
    }

    /// `annotations.clear`: empties the scene: strokes, text, the highlighter, the selection and its
    /// clipboard, the pointer and every tool's state. The clock and the counters stay.
    pub fn clear(&mut self) {
        self.items.clear();
        (self.points, self.bitmap_bytes, self.work, self.selection_work) = (0, 0, 0, 0);
        self.tools = [ToolState::default(); Tool::COUNT];
        (self.text_background, self.bg_down) = (None, false);
        self.selection = None;
        self.clip = None;
        self.pointer = None;
    }

    /// Moves the scene's clock to `now` (never backwards) and settles finished animations.
    pub fn advance(&mut self, now: Duration) {
        self.now = self.now.max(now);
        for item in &mut self.items {
            if item.ends().is_some_and(|end| end <= self.now) {
                item.anim = None;
            }
        }
    }

    /// When the next frame should be rendered: `None` when nothing animates.
    #[must_use]
    pub fn next_due(&self) -> Option<Duration> {
        let end = self.items.iter().filter_map(Item::ends).min()?;
        Some(end.min(self.now.saturating_add(FRAME)))
    }

    #[must_use]
    pub const fn now(&self) -> Duration {
        self.now
    }

    #[must_use]
    pub const fn counters(&self) -> Counters {
        self.counters
    }

    #[must_use]
    pub fn stroke_count(&self) -> usize {
        self.items.len()
    }

    #[must_use]
    pub const fn point_count(&self) -> usize {
        self.points
    }

    /// The most work a render of the scene can take now: the items', the selection outline's and
    /// the pointer's estimates, and the row buffer's when anything draws. Never above [`FRAME_WORK`].
    #[must_use]
    pub fn work(&self) -> u64 {
        let pointer = if self.pointer.is_some() { POINTER_WORK } else { 0 };
        let row = if self.items.is_empty() && self.selection.is_none() && self.pointer.is_none() { 0 } else { ROW_WORK };
        self.work + self.selection_work + pointer + row
    }

    /// Nothing drawn, selected, copied or pointed at.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.items.is_empty() && self.selection.is_none() && self.clip.is_none() && self.pointer.is_none()
    }

    /// The tool's last point, which the next relative point starts from.
    #[must_use]
    pub fn last_point(&self, tool: Tool) -> Option<Point> {
        tool.index().and_then(|i| self.tools.get(i)).and_then(|t| t.last)
    }

    /// The size in pixels of what the last copy or cut took, `None` before any.
    #[must_use]
    pub fn clipboard_size(&self) -> Option<(u32, u32)> {
        self.clip.as_ref().map(Clip::size)
    }

    pub(crate) fn items(&self) -> impl DoubleEndedIterator<Item = &Item> {
        self.items.iter()
    }

    pub(crate) fn selection(&self) -> Option<&[Point]> {
        self.selection.as_ref().map(Region::outline)
    }

    pub(crate) const fn pointer(&self) -> Option<Pointer> {
        self.pointer
    }

    fn ink(&mut self, ink: &Ink<'_>) -> Result<(), InkError> {
        let tool = Tool::parse(ink.tool).ok_or(InkError::UnknownTool)?;
        let gesture = ink.gesture.map(|g| Gesture::parse(g).ok_or(InkError::UnknownGesture)).transpose()?;
        let takes = |g: Gesture| {
            g == Gesture::Stroke
                || match tool {
                    Tool::Bg => matches!(g, Gesture::Hold | Gesture::On | Gesture::Off | Gesture::Move | Gesture::Down | Gesture::Lift),
                    Tool::Selection => matches!(g, Gesture::Outline | Gesture::Copy | Gesture::Cut | Gesture::Paste),
                    Tool::Pen(_) | Tool::Eraser => matches!(g, Gesture::Hold | Gesture::Lift),
                    Tool::Text1 => false,
                }
        };
        if gesture.is_some_and(|g| !takes(g)) {
            return Err(InkError::GestureNotForTool);
        }
        let style = Style {
            color: ink.color.map(|c| Color::parse(c).ok_or(InkError::BadColor)).transpose()?,
            size: ink.size.map(|v| positive(v).map(narrow).ok_or(InkError::BadSize)).transpose()?,
            speed: ink.speed.map(|v| positive(v).ok_or(InkError::BadSpeed)).transpose()?,
        };
        match tool {
            Tool::Text1 => self.text(ink.points, ink.text.unwrap_or(""), style),
            Tool::Pen(_) | Tool::Eraser => {
                let kind = if tool == Tool::Eraser { Kind::Erase } else { Kind::Pen };
                let held = &mut self.state(tool).held;
                let join = if *held && !ink.points.is_empty() { Join::Always } else { Join::IfRelative };
                match gesture {
                    Some(Gesture::Hold) => *held = true,
                    Some(Gesture::Lift) => *held = false,
                    _ => {}
                }
                self.stroke(tool, kind, ink.points, style, join)
            }
            Tool::Bg => self.bg(gesture, ink.points, style),
            Tool::Selection => self.select(gesture, ink.points),
        }
    }

    fn angle(&mut self, at: Point, degrees: f64) -> Result<(), InkError> {
        if !degrees.is_finite() {
            return Err(InkError::BadAngle);
        }
        #[allow(clippy::cast_possible_truncation)] // reduced to (-360, 360) first
        let degrees = (degrees % FULL_TURN) as f32;
        let p = Pointer { at, degrees };
        debug_assert!(pointer_cost(p) <= POINTER_WORK, "the pointer fits its reserve");
        self.pointer = Some(p);
        Ok(())
    }

    fn state(&mut self, tool: Tool) -> &mut ToolState {
        let i = tool.index().unwrap_or(0).min(Tool::COUNT - 1);
        &mut self.tools[i]
    }

    /// Records the style on the tool and returns its colour and size.
    fn style(&mut self, tool: Tool, style: Style, color: Color, size: f32) -> (Color, f32) {
        let st = self.state(tool);
        st.color = style.color.or(st.color);
        st.size = style.size.or(st.size);
        (st.color.unwrap_or(color), st.size.unwrap_or(size))
    }

    /// The command's points in overlay pixels, joined to the tool's last point as `join` says, and
    /// the tool's last point moved to the final one.
    fn resolve(&mut self, tool: Tool, pts: &[Pt], join: Join) -> Vec<Point> {
        if pts.len() > MAX_POINTS {
            self.counters.dropped += 1;
        }
        let st = self.state(tool);
        let mut out = Vec::with_capacity(pts.len().min(MAX_POINTS) + 1);
        if let (true, Some(last)) = (joins(join, pts), st.last) {
            out.push(last);
        }
        let mut cur = st.last.unwrap_or_default();
        for p in pts.iter().take(MAX_POINTS - out.len()) {
            let next = match *p {
                Pt::Abs(a) => a,
                Pt::Rel(d) => cur.offset(d),
            };
            // A point the decoder would never pass (or one pushed past f32 by deltas) is skipped.
            if next.x.is_finite() && next.y.is_finite() {
                cur = next;
                out.push(cur);
            }
        }
        if let Some(&l) = out.last() {
            st.last = Some(l);
        }
        out
    }

    fn stroke(&mut self, tool: Tool, kind: Kind, pts: &[Pt], style: Style, join: Join) -> Result<(), InkError> {
        let (color, size) = match kind {
            Kind::Erase => self.style(tool, style, Color::rgb(0, 0, 0), ERASER_SIZE),
            Kind::Highlight => self.style(tool, style, BG_COLOR, BG_SIZE),
            _ => self.style(tool, style, PEN_COLOR, PEN_SIZE),
        };
        let joined = joins(join, pts) && self.state(tool).last.is_some();
        let points = self.resolve(tool, pts, join);
        if points.is_empty() {
            return Ok(());
        }
        let next = self.last_group + 1;
        let st = self.state(tool);
        let chain = st.chain.filter(|_| joined).unwrap_or(next);
        st.chain = Some(chain);
        let mut item = Item::stroke(kind, color, size.min(MAX_WIDTH), points, style.speed, self.now);
        item.chain = Some(chain);
        self.add(item, 0)
    }

    /// `bg`: `down` and each `move` while down are commands of their own, so each is its own
    /// group; a `move` continues from where the highlighter is, so the gesture still reads as one line.
    fn bg(&mut self, gesture: Option<Gesture>, pts: &[Pt], style: Style) -> Result<(), InkError> {
        match gesture {
            None | Some(Gesture::Outline | Gesture::Copy | Gesture::Cut | Gesture::Paste) => {
                self.style(Tool::Bg, style, BG_COLOR, BG_SIZE);
            }
            Some(Gesture::On) => {
                self.text_background = Some(self.style(Tool::Bg, style, BG_COLOR, BG_SIZE).0);
            }
            Some(Gesture::Off) => (self.text_background, self.bg_down) = (None, false),
            Some(Gesture::Lift) => self.bg_down = false,
            Some(Gesture::Stroke) => return self.stroke(Tool::Bg, Kind::Highlight, pts, style, Join::IfRelative),
            Some(Gesture::Down | Gesture::Hold) => {
                self.bg_down = true;
                let dot = self.last_point(Tool::Bg).filter(|_| pts.is_empty()).map(Pt::Abs);
                let pts = dot.as_ref().map_or(pts, std::slice::from_ref);
                return self.stroke(Tool::Bg, Kind::Highlight, pts, style, Join::IfRelative);
            }
            Some(Gesture::Move) if self.bg_down => return self.stroke(Tool::Bg, Kind::Highlight, pts, style, Join::Always),
            Some(Gesture::Move) => {
                self.style(Tool::Bg, style, BG_COLOR, BG_SIZE);
                self.resolve(Tool::Bg, pts, Join::Never);
            }
        }
        Ok(())
    }

    /// Adds a command's item, after checking it fits the work budget beside `extra` (the selection
    /// outline it brings, if any), in the group of the ink near it or a new one, replacing the
    /// labels it is written over ([`place`]). Then drops the oldest items past the bounds.
    fn add(&mut self, mut item: Item, extra: u64) -> Result<(), InkError> {
        self.lead(&mut item);
        item.cost = item_cost(&item);
        admit(item.cost.saturating_add(extra))?;
        self.last_group += 1;
        item.piece = self.last_group;
        self.place(&mut item, GroupId(self.last_group));
        self.push(item);
        // The item is admitted on its own beside everything but the oldest ink, so it outlasts
        // `fit`; a group is returned only for what is still there.
        self.drawing = self.items.back().filter(|i| i.piece == self.last_group).and_then(|i| i.group);
        Ok(())
    }

    fn push(&mut self, item: Item) {
        self.points += item.points.len();
        self.bitmap_bytes += item.bitmap_bytes();
        self.work = self.work.saturating_add(item.cost);
        self.items.push_back(item);
        self.settle();
    }

    /// Fits the scene to its bounds and budget, and the strokes' lines to what is left: dropping a
    /// stroke can unjoin a line, and rejoining can change a stroke's work.
    fn settle(&mut self) {
        loop {
            self.fit();
            if !self.relink() {
                break;
            }
        }
    }

    /// Drops the oldest items until the scene is within its bounds and its work budget.
    fn fit(&mut self) {
        while over(self.items.len(), self.points, self.bitmap_bytes, self.work.saturating_add(self.selection_work)) {
            let Some(old) = self.items.pop_front() else { break };
            self.points = self.points.saturating_sub(old.points.len());
            self.bitmap_bytes = self.bitmap_bytes.saturating_sub(old.bitmap_bytes());
            self.work = self.work.saturating_sub(old.cost);
            self.counters.dropped += 1;
        }
    }

    fn recount(&mut self) {
        self.relink();
        self.points = self.items.iter().map(|i| i.points.len()).sum();
        self.bitmap_bytes = self.items.iter().map(Item::bitmap_bytes).sum();
        self.work = self.items.iter().fold(0, |w, i| w.saturating_add(i.cost));
        self.settle();
    }
}

/// Whether a scene of `items` items, `points` points, `bitmap_bytes` of masks and pixels and `work`
/// (with its outline's) is past a bound or the budget: what [`Scene::fit`] drops the oldest ink for.
fn over(items: usize, points: usize, bitmap_bytes: usize, work: u64) -> bool {
    items > MAX_STROKES || points > MAX_POINTS || bitmap_bytes > MAX_BITMAP_BYTES || work.saturating_add(RESERVE) > FRAME_WORK
}

/// `Ok` when work `cost` fits the budget beside the frame's reserve.
fn admit(cost: u64) -> Result<(), InkError> {
    if cost.saturating_add(RESERVE) > FRAME_WORK { Err(InkError::TooMuchInk) } else { Ok(()) }
}

/// A finite, positive size or speed.
fn positive(v: f64) -> Option<f64> {
    (v.is_finite() && v > 0.0).then_some(v)
}

/// A positive `f64` as a positive `f32` (saturating at both ends).
#[allow(clippy::cast_possible_truncation)] // saturating float narrowing is what we want
fn narrow(v: f64) -> f32 {
    (v as f32).max(f32::MIN_POSITIVE)
}
