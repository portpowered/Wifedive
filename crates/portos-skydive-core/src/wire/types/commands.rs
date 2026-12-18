//! The `computer.*` commands a batch carries, and the batch's update list.

use crate::bounded::{ArenaRead, ArenaRef, BumpArena, Full};
use crate::ids::IdStr;
use crate::time::NtpMs;

// ---------------------------------------------------------------------------------------------
// Commands
// ---------------------------------------------------------------------------------------------

/// `updates[].op`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UpdateOp {
    Ready,
    Begin,
    Delta,
    Cancelled,
}

/// One entry of a batch's `updates`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct CommandUpdate {
    pub op: UpdateOp,
    pub command_id: IdStr,
    /// `input_video_capture_ntp_ms`; `None` when absent, not an integer, or below 1 (as the reference).
    pub capture: Option<NtpMs>,
    /// Always `Some` for `Ready` (malformed commands are `Command::Invalid`); `None` for previews.
    pub command: Option<Command>,
    /// A `begin` of `computer.text`: the model has started typing (the reference's `beginsTyping`).
    pub begins_typing: bool,
}

/// A coordinate of `computer.move`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Coord {
    Absolute(f64),
    Relative(f64),
}

/// A context-space point.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Point {
    pub x: f32,
    pub y: f32,
}

/// Little-endian f32 pairs, with relative flags in the arena's separate bitmap.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Points(pub ArenaRef);

impl Points {
    /// One coordinate: a little-endian `f32`.
    pub const COORD_BYTES: usize = size_of::<f32>();
    pub const POINT_BYTES: usize = 2 * Self::COORD_BYTES;

    #[must_use]
    pub fn len(&self) -> usize {
        self.0.len as usize / Self::POINT_BYTES
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    #[must_use]
    pub fn get<const N: usize>(&self, arena: &BumpArena<N>, i: usize) -> Option<Point> {
        self.get_in(arena.read(), i)
    }

    fn get_in(&self, arena: ArenaRead<'_>, i: usize) -> Option<Point> {
        let start = i.checked_mul(Self::POINT_BYTES)?;
        let end = start.checked_add(Self::POINT_BYTES)?;
        Self::decode(arena.get(self.0).get(start..end)?)
    }

    fn decode(coords: &[u8]) -> Option<Point> {
        let (x, y) = coords.split_at_checked(Self::COORD_BYTES)?;
        let (x, y) = (f32::from_le_bytes(x.try_into().ok()?), f32::from_le_bytes(y.try_into().ok()?));
        Some(Point { x, y })
    }

    /// A sign on the first coordinate is significant even on positive and zero deltas.
    pub fn marked_in<'a>(&self, arena: ArenaRead<'a>) -> impl Iterator<Item = (Point, bool)> + 'a {
        let span = self.0;
        arena
            .get(span)
            .as_chunks::<{ Self::POINT_BYTES }>()
            .0
            .iter()
            .enumerate()
            .filter_map(move |(i, bytes)| Some((Self::decode(bytes)?, arena.marked(span, i))))
    }

    pub fn iter<'a, const N: usize>(&self, arena: &'a BumpArena<N>) -> impl Iterator<Item = Point> + 'a {
        self.iter_in(arena.read())
    }

    pub fn iter_in<'a>(&self, arena: ArenaRead<'a>) -> impl Iterator<Item = Point> + 'a {
        self.marked_in(arena).map(|(p, _)| p)
    }
}

/// The key of `press` and `hold`: a named key (`key`) or a typed character (`character`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key {
    Named(ArenaRef),
    Character(ArenaRef),
}

/// The drawing forms that carry only points (and, for `label`, text).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DrawForm {
    Box,
    Fill,
    Rect,
    Line,
    Circle,
    Arc,
    Polyline,
    Label,
    Canvas,
    Platter,
}

/// `computer.task.*`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TaskAction {
    Activate,
    Dismiss,
    Finish,
}

/// Both fields are strictly positive when supplied. Zero encodes absence so adding speed
/// does not grow the fixed command queue or discard any precision.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct InkStyle {
    size: f64,
    speed: f64,
}

impl InkStyle {
    #[must_use]
    pub fn new(size: Option<f64>, speed: Option<f64>) -> Self {
        Self { size: size.unwrap_or_default(), speed: speed.unwrap_or_default() }
    }

    #[must_use]
    pub fn size(self) -> Option<f64> {
        (self.size != 0.0).then_some(self.size)
    }

    #[must_use]
    pub fn speed(self) -> Option<f64> {
        (self.speed != 0.0).then_some(self.speed)
    }
}

/// `computer.ink`; one command for the whole ink family (plan §2.2).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Ink {
    pub tool: Option<ArenaRef>,
    pub points: Points,
    pub gesture: Option<ArenaRef>,
    pub color: Option<ArenaRef>,
    pub style: InkStyle,
    pub text: Option<ArenaRef>,
}

/// One `computer.*` command. Names, text and points live in the decode arena. Defaults follow the
/// reference backend: a missing button is `None` (left), missing scroll deltas and sleep are 0, a
/// missing move axis is `Relative(0)`, missing text is empty.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Command {
    Move {
        x: Coord,
        y: Coord,
    },
    Click {
        button: Option<ArenaRef>,
    },
    Drag {
        button: Option<ArenaRef>,
    },
    Press {
        key: Key,
    },
    Hold {
        key: Key,
    },
    Release,
    Text {
        text: ArenaRef,
    },
    Hotkey {
        name: ArenaRef,
        argument: Option<ArenaRef>,
    },
    Scroll {
        dx: f64,
        dy: f64,
    },
    Sleep {
        ms: f64,
    },
    /// Model-clock seconds.
    Wait {
        timestamp: f64,
    },
    Stop,
    Hangup,
    Inspect,
    Confirm {
        at: Option<Point>,
        ms: Option<f64>,
        action: Option<ArenaRef>,
    },
    ConfirmCancel,
    Ink(Ink),
    Draw {
        form: DrawForm,
        points: Points,
        text: Option<ArenaRef>,
    },
    Angle {
        degrees: f64,
    },
    AnnotationsClear,
    CanvasList,
    Task {
        action: TaskAction,
        task_id: u64,
    },
    /// A `type` the client does not know (cut to 64 bytes).
    Unknown {
        type_name: IdStr,
    },
    /// A known type with a missing or malformed field, or a `command` that is not an object with a
    /// string `type`. Ends `failed/invalid_command`.
    Invalid {
        type_name: IdStr,
    },
}

impl Command {
    /// Commands that change the annotation overlay.
    #[must_use]
    pub const fn is_annotation(&self) -> bool {
        matches!(self, Self::Ink(_) | Self::Angle { .. } | Self::AnnotationsClear)
    }

    /// An input command the executor runs on the desktop: real input stops it (spec 5.4 rule 2).
    #[must_use]
    pub const fn needs_desktop(&self) -> bool {
        matches!(
            self,
            Self::Move { .. }
                | Self::Click { .. }
                | Self::Drag { .. }
                | Self::Press { .. }
                | Self::Hold { .. }
                | Self::Release
                | Self::Text { .. }
                | Self::Hotkey { .. }
                | Self::Scroll { .. }
        )
    }

    /// The bytes of text and points the command references: what copying it takes.
    #[must_use]
    pub fn text_len(self) -> usize {
        let mut n = 0usize;
        let _ = self.map_refs(|r| {
            n = n.saturating_add(usize::try_from(r.len).unwrap_or(usize::MAX));
            Ok::<_, ()>(r)
        });
        n
    }

    /// Copy all referenced bytes and point markers together, without reducing payload capacity.
    pub fn copy_into<const N: usize>(self, source: ArenaRead<'_>, dest: &mut BumpArena<N>) -> Result<Self, Full> {
        let copy = self.map_refs(|r| dest.alloc(source.get(r)))?;
        let points = |cmd| {
            let (Self::Ink(Ink { points, .. }) | Self::Draw { points, .. }) = cmd else { return None };
            Some(points)
        };
        if let (Some(from), Some(to)) = (points(self), points(copy)) {
            for i in 0..to.len() {
                dest.mark(to.0, i, source.marked(from.0, i))?;
            }
        }
        Ok(copy)
    }

    fn map_refs<E>(self, mut f: impl FnMut(ArenaRef) -> Result<ArenaRef, E>) -> Result<Self, E> {
        fn opt<E>(r: Option<ArenaRef>, f: &mut dyn FnMut(ArenaRef) -> Result<ArenaRef, E>) -> Result<Option<ArenaRef>, E> {
            r.map(f).transpose()
        }
        fn key<E>(k: Key, f: &mut dyn FnMut(ArenaRef) -> Result<ArenaRef, E>) -> Result<Key, E> {
            match k {
                Key::Named(r) => f(r).map(Key::Named),
                Key::Character(r) => f(r).map(Key::Character),
            }
        }
        let f: &mut dyn FnMut(ArenaRef) -> Result<ArenaRef, E> = &mut f;
        Ok(match self {
            Self::Click { button } => Self::Click { button: opt(button, f)? },
            Self::Drag { button } => Self::Drag { button: opt(button, f)? },
            Self::Press { key: k } => Self::Press { key: key(k, f)? },
            Self::Hold { key: k } => Self::Hold { key: key(k, f)? },
            Self::Text { text } => Self::Text { text: f(text)? },
            Self::Hotkey { name, argument } => Self::Hotkey { name: f(name)?, argument: opt(argument, f)? },
            Self::Confirm { at, ms, action } => Self::Confirm { at, ms, action: opt(action, f)? },
            Self::Ink(i) => Self::Ink(Ink {
                tool: opt(i.tool, f)?,
                points: Points(f(i.points.0)?),
                gesture: opt(i.gesture, f)?,
                color: opt(i.color, f)?,
                style: i.style,
                text: opt(i.text, f)?,
            }),
            Self::Draw { form, points, text } => Self::Draw { form, points: Points(f(points.0)?), text: opt(text, f)? },
            Self::Move { .. }
            | Self::Release
            | Self::Scroll { .. }
            | Self::Sleep { .. }
            | Self::Wait { .. }
            | Self::Stop
            | Self::Hangup
            | Self::Inspect
            | Self::ConfirmCancel
            | Self::Angle { .. }
            | Self::AnnotationsClear
            | Self::CanvasList
            | Self::Task { .. }
            | Self::Unknown { .. }
            | Self::Invalid { .. } => self,
        })
    }
}

/// A batch's updates: `count` fixed-size records starting at `at` in the decode arena.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UpdateList {
    pub at: ArenaRef,
    pub count: u16,
}

impl UpdateList {
    /// Bytes per update record.
    pub const RECORD_LEN: usize = 144;

    #[must_use]
    pub const fn len(&self) -> usize {
        self.count as usize
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.count == 0
    }

    /// Writes `updates` into `arena` as records, in the decoder's layout: how tests and the sim build
    /// a batch without JSON.
    ///
    /// # Errors
    /// [`Full`] when the records do not fit.
    pub fn write<const N: usize>(arena: &mut BumpArena<N>, updates: &[CommandUpdate]) -> Result<Self, Full> {
        let count = u16::try_from(updates.len()).map_err(|_| Full)?;
        let at = arena.alloc_zeroed(Self::RECORD_LEN.checked_mul(updates.len()).ok_or(Full)?)?;
        for (u, rec) in updates.iter().zip(arena.get_mut(at).as_chunks_mut::<{ Self::RECORD_LEN }>().0) {
            u.write(rec)?;
        }
        Ok(Self { at, count })
    }

    /// The `i`th update; `None` past the end or when the arena no longer holds the record.
    #[must_use]
    pub fn get<const N: usize>(&self, arena: &BumpArena<N>, i: usize) -> Option<CommandUpdate> {
        self.get_in(arena.read(), i)
    }

    /// [`Self::get`] through a read view of the arena.
    #[must_use]
    pub fn get_in(&self, arena: ArenaRead<'_>, i: usize) -> Option<CommandUpdate> {
        if i >= self.len() {
            return None;
        }
        let start = i.checked_mul(Self::RECORD_LEN)?;
        let end = start.checked_add(Self::RECORD_LEN)?;
        // The record's own references are as current as the list's, which `get` just checked.
        CommandUpdate::read(arena.get(self.at).get(start..end)?, arena.generation())
    }

    pub fn iter<'a, const N: usize>(&self, arena: &'a BumpArena<N>) -> impl Iterator<Item = CommandUpdate> + 'a {
        self.iter_in(arena.read())
    }

    /// [`Self::iter`] through a read view of the arena.
    pub fn iter_in<'a>(&self, arena: ArenaRead<'a>) -> impl Iterator<Item = CommandUpdate> + 'a {
        let me = *self;
        (0..me.len()).filter_map(move |i| me.get_in(arena, i))
    }
}
