//! The screen the model sees, drawn in software into RGBA8: the camera picture top left; on the
//! right the drive buttons (the steps, End session where the host can, STOP, GO HOME; a pan-tilt camera has the tilts in place of
//! forward and back, and no GO HOME) and the macro row (New, Edit, Rec, the
//! filters, eight macro buttons a page and the page buttons); under the camera the MOVE and NOTES
//! lines with their Go and Play buttons, or the writer while a macro is open; then the status
//! lines along the bottom.
//!
//! The layout is designed at 1280x720 (camera area 832x468, 16:9) and scaled to the panel's size,
//! after `docs/superpowers/specs/skydive-part2/*.svg`.

pub mod writer;

use droid_devices::Direction;

use crate::apps::Tab;
use crate::controls::ControlStatus;
use crate::font::{ADVANCE, GLYPH_H, draw_text, text_width};
use crate::macros::{Filter, Kind};
use crate::moves::Motion;
use crate::robot::CameraFrame;
use crate::sounds::Sound;
pub use writer::{Preview, WriterView};

/// The design size every coordinate below is given in.
const DESIGN_W: u32 = 1280;
const DESIGN_H: u32 = 720;
/// The camera area, in design pixels.
const CAMERA_W: u32 = 832;
const CAMERA_H: u32 = 468;
/// The camera area while another tab than the device's is open: where the macros are otherwise.
const SMALL_CAMERA: (u32, u32, u32, u32) = (848, 214, 424, 238);
/// The two button columns on the right, in design pixels.
const COLUMN_X: [u32; 2] = [848, 1064];
const BUTTON_W: u32 = 208;
const BUTTON_H: u32 = 44;
/// The drive buttons' rows.
const DRIVE_Y: u32 = 8;
const ROW_STEP: u32 = 50;
/// The macro row: New, Edit and Rec; the filters; the grid of macros; the page buttons.
const MACRO_HEAD_Y: u32 = 214;
const MACRO_HEAD_H: u32 = 36;
const MACRO_HEAD_X: [u32; 3] = [960, 1066, 1172];
const MACRO_HEAD_W: u32 = 100;
const FILTER_Y: u32 = 258;
const FILTER_H: u32 = 34;
const FILTER_STEP: u32 = 106;
const FILTER_W: u32 = 100;
const GRID_Y: u32 = 300;
const PAGE_Y: u32 = 504;
const PAGE_H: u32 = 38;
const PAGE_W: u32 = 80;
const PAGE_NEXT_X: u32 = 1192;
/// The MOVE and NOTES rows under the camera, in design pixels.
const ROW_Y: [u32; 2] = [478, 530];
const ROW_H: u32 = 44;
const ROW_LABEL_X: u32 = 12;
const FIELD_X: u32 = 90;
const FIELD_W: u32 = 620;
const ROW_BUTTON_X: u32 = 718;
const ROW_BUTTON_W: u32 = 114;
/// The help line under the rows (when the writer is closed).
const HELP_Y: u32 = 590;
const HELP: &str = "MOVE takes moves (F B L R AL AR M W), macros (@name) and sounds (\u{266a}name). NOTES plays notes.";
/// The same for a pan-tilt camera.
const HELP_PAN_TILT: &str = "MOVE takes turns (L R), tilts (U D), waits (W), macros (@name) and sounds (\u{266a}name). NOTES plays notes.";
/// How far a click on a tilt button tilts, in degrees.
pub const TILT_DEG: u32 = 20;
/// The first status line.
const STATUS_Y: u32 = 662;
/// The most characters the MOVE and NOTES lines hold.
pub const FIELD_MAX: usize = 200;
/// Outline thickness of a button.
const BORDER: u32 = 3;
/// Label scale: 5x7 glyphs drawn 3x, smaller when the label does not fit.
const LABEL_SCALE: u32 = 3;
/// Scale of the field text, the row labels and the status lines.
const SMALL_SCALE: u32 = 2;
/// A picture older than this is shown as lost.
pub const CAMERA_LOST_MS: u64 = 2000;

const BACKGROUND: [u8; 4] = [18, 18, 22, 255];
const LETTERBOX: [u8; 4] = [0, 0, 0, 255];
const NO_CAMERA: [u8; 4] = [40, 40, 46, 255];
pub const MOVE_FILL: [u8; 4] = [28, 70, 170, 255];
pub const SOUND_FILL: [u8; 4] = [20, 120, 60, 255];
pub const MACRO_FILL: [u8; 4] = [40, 90, 120, 255];
pub const STOP_FILL: [u8; 4] = [190, 20, 20, 255];
pub const HOME_FILL: [u8; 4] = [90, 60, 150, 255];
pub const ROW_BUTTON_FILL: [u8; 4] = [60, 60, 70, 255];
pub const FIELD_FILL: [u8; 4] = [40, 40, 46, 255];
const FOCUS_OUTLINE: [u8; 4] = [255, 200, 0, 255];
pub const PRESSED_FILL: [u8; 4] = [255, 200, 0, 255];
pub const GREYED_FILL: [u8; 4] = [80, 80, 84, 255];
const OUTLINE: [u8; 4] = [190, 190, 200, 255];
const LABEL: [u8; 4] = [255, 255, 255, 255];
const PRESSED_LABEL: [u8; 4] = [0, 0, 0, 255];
const GREYED_LABEL: [u8; 4] = [150, 150, 150, 255];
const ROW_LABEL: [u8; 4] = [160, 160, 170, 255];
const FIELD_TEXT: [u8; 4] = [230, 230, 160, 255];
/// The "camera lost" banner.
pub const BANNER: [u8; 4] = [200, 0, 0, 255];
const STATUS_TEXT: [u8; 4] = [235, 235, 235, 255];
const ERROR_TEXT: [u8; 4] = [255, 150, 60, 255];
const NOTE_TEXT: [u8; 4] = [150, 200, 255, 255];

/// A text line on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Field {
    /// The move line: tokens run by Go or Enter.
    Move,
    /// The note line: notes played by Play or Enter.
    Notes,
    /// The writer's name for the open macro.
    Name,
    /// The writer's text box: the macro's moves or notes (Enter is Preview).
    Text,
}

impl Field {
    /// Its label, left of the field.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Field::Move => "MOVE",
            Field::Notes => "NOTES",
            Field::Name => "name",
            Field::Text => "text",
        }
    }

    /// Whether the field belongs to the writer (shown only while it is open).
    #[must_use]
    pub fn in_writer(self) -> bool {
        matches!(self, Field::Name | Field::Text)
    }
}

/// A button (or text field) on the panel.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum PanelButton {
    Move(Motion),
    /// Tilts a pan-tilt camera up by [`TILT_DEG`]: in the place of Forward.
    TiltUp,
    /// Tilts it down: in the place of Back.
    TiltDown,
    /// A built-in sound by key (1 to 3): plays the built-in macro of that name. Not drawn; the
    /// sounds are buttons on the macro row.
    Sound(Sound),
    /// Clears the queue and halts the robot.
    Stop,
    /// Clears the queue and sends the robot to its dock.
    GoHome,
    /// Ends the session: a second click does it. Shown only where the host can end one.
    EndSession,
    /// Runs the MOVE line.
    Go,
    /// Plays the NOTES line.
    Play,
    /// A click focuses the field: typed text goes into it.
    Field(Field),
    /// Opens the writer on a new macro.
    MacroNew,
    /// Edit mode: the next macro clicked opens in the writer instead of playing.
    MacroEdit,
    /// Records driving into a draft; a second click opens it in the writer.
    MacroRec,
    /// Shows one kind of macro (and goes back to page 1).
    Filter(Filter),
    PagePrev,
    PageNext,
    /// The macro button in this slot of the page (0 to 7, two columns of four).
    Macro(usize),
    /// The writer's Moves or Sound tab.
    Tab(Kind),
    /// Checks the writer's text and draws it (the path, or the piano roll).
    Preview,
    /// Plays the writer's text on the robot without saving it.
    Try,
    /// Saves the open macro (a second click replaces one of the same name).
    Save,
    /// Closes the writer without saving.
    Cancel,
    /// Deletes the open saved macro: a second click does it.
    Delete,
    /// Pins or unpins the open macro.
    Pin,
}

impl PanelButton {
    /// The way this button turns a pan-tilt camera.
    #[must_use]
    pub fn way(self) -> Option<Direction> {
        Some(match self {
            PanelButton::Move(Motion::TurnLeft) => Direction::Left,
            PanelButton::Move(Motion::TurnRight) => Direction::Right,
            PanelButton::TiltUp => Direction::Up,
            PanelButton::TiltDown => Direction::Down,
            _ => return None,
        })
    }

    /// Every button that may be drawn: the right-hand columns row by row, the macro row, the rows
    /// under the camera, then the writer's.
    pub const ALL: [PanelButton; 42] = [
        PanelButton::Move(Motion::Forward),
        PanelButton::Move(Motion::Back),
        PanelButton::TiltUp,
        PanelButton::TiltDown,
        PanelButton::Move(Motion::TurnLeft),
        PanelButton::Move(Motion::TurnRight),
        PanelButton::Move(Motion::TurnAround),
        PanelButton::EndSession,
        PanelButton::Stop,
        PanelButton::GoHome,
        PanelButton::MacroNew,
        PanelButton::MacroEdit,
        PanelButton::MacroRec,
        PanelButton::Filter(Filter::All),
        PanelButton::Filter(Filter::Moves),
        PanelButton::Filter(Filter::Sounds),
        PanelButton::Filter(Filter::Letters),
        PanelButton::Macro(0),
        PanelButton::Macro(1),
        PanelButton::Macro(2),
        PanelButton::Macro(3),
        PanelButton::Macro(4),
        PanelButton::Macro(5),
        PanelButton::Macro(6),
        PanelButton::Macro(7),
        PanelButton::PagePrev,
        PanelButton::PageNext,
        PanelButton::Field(Field::Move),
        PanelButton::Go,
        PanelButton::Field(Field::Notes),
        PanelButton::Play,
        PanelButton::Tab(Kind::Moves),
        PanelButton::Tab(Kind::Sound),
        PanelButton::Field(Field::Name),
        PanelButton::Pin,
        PanelButton::Field(Field::Text),
        PanelButton::Delete,
        PanelButton::Preview,
        PanelButton::Try,
        PanelButton::Save,
        PanelButton::Cancel,
        // Drawn only through its macro button; listed so every action has a place.
        PanelButton::Sound(Sound::Happy),
    ];

    /// The button's fixed label (empty for a field, which shows its text, and for a macro
    /// button, whose label is the macro's: see [`PanelState::label`]).
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            PanelButton::Move(m) => m.label(),
            PanelButton::TiltUp => "Tilt up",
            PanelButton::TiltDown => "Tilt down",
            PanelButton::Sound(s) => s.label(),
            PanelButton::Stop => "STOP",
            PanelButton::GoHome => "GO HOME",
            PanelButton::EndSession => "End session",
            PanelButton::Go => "Go",
            PanelButton::Play => "Play",
            PanelButton::Field(_) | PanelButton::Macro(_) => "",
            PanelButton::MacroNew => "New",
            PanelButton::MacroEdit => "Edit",
            PanelButton::MacroRec => "Rec",
            PanelButton::Filter(f) => f.label(),
            PanelButton::PagePrev => "<",
            PanelButton::PageNext => ">",
            PanelButton::Tab(Kind::Moves) => "Moves",
            PanelButton::Tab(Kind::Sound) => "Sound",
            PanelButton::Preview => "Preview",
            PanelButton::Try => "Try on robot",
            PanelButton::Save => "Save",
            PanelButton::Cancel => "Cancel",
            PanelButton::Delete => "Delete",
            PanelButton::Pin => "Pin",
        }
    }

    /// Its rectangle in design pixels (a key-only sound has none).
    fn design_rect(self) -> Option<(u32, u32, u32, u32)> {
        let cell = |row: u32, col: usize| (COLUMN_X[col], DRIVE_Y + row * ROW_STEP, BUTTON_W, BUTTON_H);
        Some(match self {
            PanelButton::Move(Motion::Forward) | PanelButton::TiltUp => cell(0, 0),
            PanelButton::Move(Motion::Back) | PanelButton::TiltDown => cell(0, 1),
            PanelButton::Move(Motion::TurnLeft) => cell(1, 0),
            PanelButton::Move(Motion::TurnRight) => cell(1, 1),
            PanelButton::Move(Motion::TurnAround) => cell(2, 0),
            PanelButton::EndSession => cell(2, 1),
            PanelButton::Stop => cell(3, 0),
            PanelButton::GoHome => cell(3, 1),
            PanelButton::MacroNew => (MACRO_HEAD_X[0], MACRO_HEAD_Y, MACRO_HEAD_W, MACRO_HEAD_H),
            PanelButton::MacroEdit => (MACRO_HEAD_X[1], MACRO_HEAD_Y, MACRO_HEAD_W, MACRO_HEAD_H),
            PanelButton::MacroRec => (MACRO_HEAD_X[2], MACRO_HEAD_Y, MACRO_HEAD_W, MACRO_HEAD_H),
            PanelButton::Filter(f) => {
                let i = Filter::ALL.iter().position(|x| *x == f).unwrap_or(0);
                (COLUMN_X[0] + FILTER_STEP * u32::try_from(i).unwrap_or(0), FILTER_Y, FILTER_W, FILTER_H)
            }
            PanelButton::Macro(i) if i < crate::macros::PAGE_SIZE => {
                let i = u32::try_from(i).unwrap_or(0);
                (COLUMN_X[(i % 2) as usize], GRID_Y + (i / 2) * ROW_STEP, BUTTON_W, BUTTON_H)
            }
            PanelButton::PagePrev => (COLUMN_X[0], PAGE_Y, PAGE_W, PAGE_H),
            PanelButton::PageNext => (PAGE_NEXT_X, PAGE_Y, PAGE_W, PAGE_H),
            PanelButton::Field(Field::Move) => (FIELD_X, ROW_Y[0], FIELD_W, ROW_H),
            PanelButton::Field(Field::Notes) => (FIELD_X, ROW_Y[1], FIELD_W, ROW_H),
            PanelButton::Go => (ROW_BUTTON_X, ROW_Y[0], ROW_BUTTON_W, ROW_H),
            PanelButton::Play => (ROW_BUTTON_X, ROW_Y[1], ROW_BUTTON_W, ROW_H),
            b => return writer::design_rect(b),
        })
    }
}

/// One button of the macro row.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MacroButton {
    pub name: String,
    pub kind: Kind,
    pub pinned: bool,
}

impl MacroButton {
    /// `*~wiggle`: `*` when pinned, `~` for moves or `♪` for a sound, then the name.
    #[must_use]
    pub fn label(&self) -> String {
        let pin = if self.pinned { "*" } else { "" };
        let kind = match self.kind {
            Kind::Moves => "~",
            Kind::Sound => "\u{266a}",
        };
        format!("{pin}{kind}{}", self.name)
    }
}

/// The macro row as shown: this page's buttons, the filter, where the page is, the modes.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MacroRow {
    /// This page's macros, at most eight.
    pub buttons: Vec<MacroButton>,
    pub filter: Filter,
    /// `page 1 of 3 · 21 macros`.
    pub page_label: String,
    /// Edit mode is on: the next macro clicked opens in the writer.
    pub edit: bool,
    /// Rec is on: driving is being recorded.
    pub rec: bool,
}

/// What the panel shows besides the camera.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct PanelState {
    pub status: ControlStatus,
    /// How old the camera picture is, in milliseconds.
    pub camera_age_ms: Option<u64>,
    /// A line of text for the model (for example what the agent said last).
    pub note: Option<String>,
    /// Whole seconds until a run with a time limit (`--seconds`) ends, so the model can go home in
    /// time; `None` without a limit.
    pub time_left_s: Option<u64>,
    /// The sound macro playing: its button is drawn pressed and the other sounds greyed out.
    pub sound_playing: Option<String>,
    /// The text in the MOVE line.
    pub move_text: String,
    /// The text in the NOTES line.
    pub notes_text: String,
    /// The field typed text goes into.
    pub focus: Option<Field>,
    pub macros: MacroRow,
    /// The writer, while a macro is open in it (it takes the place of MOVE and NOTES).
    pub writer: Option<WriterView>,
    /// The End session button: `None` when it is not shown, else whether it was clicked once.
    pub end: Option<bool>,
    /// The open tab, on a panel that has tabs.
    pub tab: Option<Tab>,
}

impl PanelState {
    /// The text in field `f` (empty for a writer field while the writer is closed).
    #[must_use]
    pub fn text(&self, f: Field) -> &str {
        match f {
            Field::Move => &self.move_text,
            Field::Notes => &self.notes_text,
            Field::Name => self.writer.as_ref().map_or("", |w| &w.name),
            Field::Text => self.writer.as_ref().map_or("", |w| &w.text),
        }
    }

    /// Whether the panel shows all there is for the device: not while another tab is open.
    #[must_use]
    pub fn on_device(&self) -> bool {
        self.tab.is_none_or(Tab::is_device)
    }

    /// The buttons drawn (and clickable) in this state.
    #[must_use]
    pub fn visible(&self) -> Vec<PanelButton> {
        PanelButton::ALL.into_iter().filter(|b| self.shows(*b)).collect()
    }

    fn shows(&self, b: PanelButton) -> bool {
        let open = self.writer.is_some();
        match b {
            PanelButton::Sound(_) => false,
            PanelButton::Move(Motion::TurnLeft | Motion::TurnRight | Motion::TurnAround) | PanelButton::Stop => true,
            PanelButton::Move(Motion::Forward | Motion::Back) | PanelButton::GoHome => !self.status.pan_tilts,
            PanelButton::TiltUp | PanelButton::TiltDown => self.status.pan_tilts,
            PanelButton::EndSession => self.end.is_some(),
            _ if !self.on_device() => false,
            PanelButton::Macro(i) => i < self.macros.buttons.len(),
            PanelButton::Field(f) => f.in_writer() == open,
            PanelButton::Go | PanelButton::Play => !open,
            PanelButton::Delete => self.writer.as_ref().is_some_and(|w| w.delete.is_some()),
            PanelButton::Tab(_) | PanelButton::Preview | PanelButton::Try | PanelButton::Save | PanelButton::Cancel | PanelButton::Pin => {
                open
            }
            _ => true,
        }
    }

    /// The label drawn on `b`: the macro's for a macro button, "Click again to delete" for an
    /// armed Delete ("Click again to end" for End session), `*Pin` for a pinned macro.
    #[must_use]
    pub fn label(&self, b: PanelButton) -> String {
        match b {
            PanelButton::Macro(i) => self.macros.buttons.get(i).map_or_else(String::new, MacroButton::label),
            PanelButton::Delete if self.writer.as_ref().is_some_and(|w| w.delete == Some(true)) => "Click again to delete".to_owned(),
            PanelButton::EndSession if self.end == Some(true) => "Click again to end".to_owned(),
            PanelButton::Pin if self.writer.as_ref().is_some_and(|w| w.pinned) => "*Pin".to_owned(),
            b => b.label().to_owned(),
        }
    }
}

/// The status line: `move #N running · queued 2.0 s · last done #M`, with `idle` when no move
/// runs, `none` when no move has finished yet, the queue only when something is queued, and
/// `going home` while the robot drives to its dock. A stationary run starts with
/// `stationary (camera only)`.
#[must_use]
pub fn status_line(s: &ControlStatus) -> String {
    let mode = if s.stationary { "stationary (camera only) · " } else { "" };
    let running = s.running.map_or_else(|| "idle".to_owned(), |n| format!("move #{n} running"));
    let queued = if s.queued_ms > 0 { format!(" · queued {:.1} s", f64::from(s.queued_ms) / 1000.0) } else { String::new() };
    let done = s.last_done.map_or_else(|| "none".to_owned(), |m| format!("#{m}"));
    let home = if s.going_home { " · going home" } else { "" };
    format!("{mode}{running}{queued} · last done {done}{home}")
}

/// The status lines along the bottom: the status line with the camera's age, the last error,
/// and the note.
#[must_use]
pub fn status_lines(state: &PanelState) -> Vec<String> {
    status_rows(state).into_iter().map(|(line, _)| line).collect()
}

fn status_rows(state: &PanelState) -> Vec<(String, [u8; 4])> {
    let camera = match state.camera_age_ms {
        Some(age) => format!("camera {age} ms"),
        None => "no camera".to_owned(),
    };
    let left = state.time_left_s.map_or_else(String::new, |s| format!(" · {}:{:02} left", s / 60, s % 60));
    let mut rows = vec![(format!("{} · {camera}{left}", status_line(&state.status)), STATUS_TEXT)];
    if let Some(error) = &state.status.last_error {
        rows.push((format!("error: {error}"), ERROR_TEXT));
    }
    if let Some(note) = &state.note {
        rows.push((note.clone(), NOTE_TEXT));
    }
    rows
}

/// The panel's layout and drawing.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Panel {
    width: u32,
    height: u32,
}

impl Default for Panel {
    fn default() -> Self {
        Panel::new(DESIGN_W, DESIGN_H)
    }
}

impl Panel {
    /// A panel of `width` x `height` pixels (at least 1x1).
    #[must_use]
    pub fn new(width: u32, height: u32) -> Panel {
        Panel { width: width.max(1), height: height.max(1) }
    }

    #[must_use]
    pub fn width(&self) -> u32 {
        self.width
    }

    #[must_use]
    pub fn height(&self) -> u32 {
        self.height
    }

    /// The button (or field) shown in `state` under (`x`, `y`), if any.
    #[must_use]
    pub fn hit(&self, x: u32, y: u32, state: &PanelState) -> Option<PanelButton> {
        state.visible().into_iter().find(|b| {
            let (bx, by, bw, bh) = self.button_rect(*b);
            x >= bx && x < bx + bw && y >= by && y < by + bh
        })
    }

    /// The button's rectangle: (x, y, width, height) in panel pixels; empty for a key-only sound.
    #[must_use]
    pub fn button_rect(&self, b: PanelButton) -> (u32, u32, u32, u32) {
        self.scaled(b.design_rect().unwrap_or_default())
    }

    /// The camera area: (x, y, width, height) in panel pixels.
    #[must_use]
    pub fn camera_rect(&self) -> (u32, u32, u32, u32) {
        (0, 0, self.sx(CAMERA_W), self.sy(CAMERA_H))
    }

    /// A rectangle in design pixels, in panel pixels.
    #[must_use]
    pub(crate) fn scaled(self, (x, y, w, h): (u32, u32, u32, u32)) -> (u32, u32, u32, u32) {
        (self.sx(x), self.sy(y), self.sx(w), self.sy(h))
    }

    /// The writer's preview box: (x, y, width, height) in panel pixels.
    #[must_use]
    pub fn preview_rect(&self) -> (u32, u32, u32, u32) {
        self.scaled(writer::PREVIEW)
    }

    /// Draws the panel into `out` (resized to `width * height * 4` bytes of RGBA8). A camera
    /// picture of any size is scaled to fit the camera area; an incomplete one counts as none.
    pub fn draw(&self, out: &mut Vec<u8>, camera: Option<&CameraFrame>, state: &PanelState) {
        let w = self.width as usize;
        out.clear();
        out.resize(w * self.height as usize * 4, 0);
        let mut canvas = Canvas { px: out, width: self.width, height: self.height };
        canvas.fill(0, 0, self.width, self.height, BACKGROUND);
        let area = if state.on_device() { self.camera_rect() } else { self.scaled(SMALL_CAMERA) };
        self.draw_camera(&mut canvas, area, camera.filter(|f| f.is_complete()), state.camera_age_ms);
        if state.on_device() {
            self.draw_macro_texts(&mut canvas, state);
        }
        for b in state.visible() {
            match b {
                PanelButton::Field(f) => self.draw_field(&mut canvas, f, state),
                _ => self.draw_button(&mut canvas, b, state),
            }
        }
        if !state.on_device() {
            // The tab's own part is drawn over this.
        } else if let Some(w) = &state.writer {
            self.draw_writer(&mut canvas, w);
        } else {
            let scale = self.text_scale(SMALL_SCALE);
            canvas.text(self.sx(ROW_LABEL_X), self.sy(HELP_Y), scale, ROW_LABEL, if state.status.pan_tilts { HELP_PAN_TILT } else { HELP });
        }
        self.draw_status(&mut canvas, state);
    }

    fn draw_camera(self, c: &mut Canvas<'_>, area: (u32, u32, u32, u32), camera: Option<&CameraFrame>, age_ms: Option<u64>) {
        let (ax, ay, aw, ah) = area;
        let text_scale = self.text_scale(if area == self.camera_rect() { 4 } else { 3 });
        let Some(frame) = camera else {
            c.fill(ax, ay, aw, ah, NO_CAMERA);
            c.text_centered((ax, ay, aw, ah), text_scale, LABEL, "waiting for camera");
            return;
        };
        c.fill(ax, ay, aw, ah, LETTERBOX);
        if aw == 0 || ah == 0 {
            return;
        }
        // Fit keeping the aspect ratio: the limiting side fills the area.
        let (fw, fh) = (u64::from(frame.width), u64::from(frame.height));
        let (dw, dh) = if u64::from(aw) * fh <= u64::from(ah) * fw {
            (u64::from(aw), (u64::from(aw) * fh / fw).max(1))
        } else {
            ((u64::from(ah) * fw / fh).max(1), u64::from(ah))
        };
        let (dw, dh) = (narrow(dw), narrow(dh));
        let (dx, dy) = (ax + (aw - dw) / 2, ay + (ah - dh) / 2);
        for y in 0..dh {
            let sy = narrow(u64::from(y) * fh / u64::from(dh)) as usize;
            for x in 0..dw {
                let sx = narrow(u64::from(x) * fw / u64::from(dw)) as usize;
                let si = (sy * frame.width as usize + sx) * 4;
                let mut rgba = [0; 4];
                rgba.copy_from_slice(&frame.rgba[si..si + 4]);
                rgba[3] = 255;
                c.put(dx + x, dy + y, rgba);
            }
        }
        if age_ms.is_some_and(|age| age > CAMERA_LOST_MS) {
            let bh = self.sy(80);
            let by = ay + ah.saturating_sub(bh) / 2;
            c.fill(ax, by, aw, bh, BANNER);
            c.text_centered((ax, by, aw, bh), text_scale, LABEL, "CAMERA LOST");
        }
    }

    /// "MACROS" left of New, Edit and Rec, and the page label between < and >.
    fn draw_macro_texts(self, c: &mut Canvas<'_>, state: &PanelState) {
        let scale = self.text_scale(SMALL_SCALE);
        let glyph_h = GLYPH_H * scale;
        let (_, hy, _, hh) = self.button_rect(PanelButton::MacroNew);
        c.text(self.sx(COLUMN_X[0]), hy + hh.saturating_sub(glyph_h) / 2, scale, ROW_LABEL, "MACROS");
        let (px, py, pw, ph) = self.button_rect(PanelButton::PagePrev);
        let (nx, _, _, _) = self.button_rect(PanelButton::PageNext);
        let between = (px + pw, py, nx.saturating_sub(px + pw), ph);
        c.text_centered(between, scale, ROW_LABEL, &state.macros.page_label);
    }

    fn draw_button(self, c: &mut Canvas<'_>, b: PanelButton, state: &PanelState) {
        let (x, y, w, h) = self.button_rect(b);
        let macro_button = |i: usize| state.macros.buttons.get(i);
        let writer = state.writer.as_ref();
        let (fill, label) = match b {
            PanelButton::Move(m) if state.status.held == Some(m) => (PRESSED_FILL, PRESSED_LABEL),
            b if state.status.turning.is_some_and(|way| b.way() == Some(way)) => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::Move(_) | PanelButton::TiltUp | PanelButton::TiltDown => (MOVE_FILL, LABEL),
            PanelButton::Macro(i) => match macro_button(i) {
                Some(m) if state.sound_playing.as_deref().is_some_and(|s| s.eq_ignore_ascii_case(&m.name)) => (PRESSED_FILL, PRESSED_LABEL),
                Some(m) if m.kind == Kind::Sound && state.sound_playing.is_some() => (GREYED_FILL, GREYED_LABEL),
                Some(m) if m.kind == Kind::Sound => (SOUND_FILL, LABEL),
                _ => (MACRO_FILL, LABEL),
            },
            PanelButton::Stop => (STOP_FILL, LABEL),
            PanelButton::GoHome if state.status.going_home => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::GoHome => (HOME_FILL, LABEL),
            PanelButton::MacroEdit if state.macros.edit => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::MacroRec if state.macros.rec => (STOP_FILL, LABEL),
            PanelButton::Filter(f) if state.macros.filter == f => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::Tab(k) if writer.is_some_and(|w| w.kind == k) => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::Pin if writer.is_some_and(|w| w.pinned) => (PRESSED_FILL, PRESSED_LABEL),
            PanelButton::EndSession if state.end == Some(true) => (STOP_FILL, LABEL),
            PanelButton::Delete => (STOP_FILL, LABEL),
            _ => (ROW_BUTTON_FILL, LABEL),
        };
        let text = state.label(b);
        let border = self.sx(BORDER).max(1);
        c.fill(x, y, w, h, OUTLINE);
        c.fill(x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border), fill);
        // The largest scale at which the label fits inside the outline, with a little room.
        let room = w.saturating_sub(4 * border);
        let big = self.text_scale(LABEL_SCALE);
        let scale = (1..=big).rev().find(|s| text_width(&text, *s) <= room).unwrap_or(1);
        // A label too long even at the smallest scale is cut, never drawn past the outline.
        let fits = (room / scale.max(1) + 1) / ADVANCE;
        let shown: String = text.chars().take(fits as usize).collect();
        c.text_centered((x, y, w, h), scale, label, &shown);
    }

    fn draw_field(self, c: &mut Canvas<'_>, f: Field, state: &PanelState) {
        let (x, y, w, h) = self.button_rect(PanelButton::Field(f));
        let scale = self.text_scale(SMALL_SCALE);
        let glyph_h = GLYPH_H * scale;
        let label_x = match f {
            Field::Move | Field::Notes => Some(self.sx(ROW_LABEL_X)),
            Field::Name => Some(x.saturating_sub(text_width(f.label(), scale) + self.sx(8))),
            Field::Text => None,
        };
        if let Some(lx) = label_x {
            c.text(lx, y + h.saturating_sub(glyph_h) / 2, scale, ROW_LABEL, f.label());
        }
        let focused = state.focus == Some(f);
        let border = self.sx(BORDER).max(1);
        c.fill(x, y, w, h, if focused { FOCUS_OUTLINE } else { OUTLINE });
        c.fill(x + border, y + border, w.saturating_sub(2 * border), h.saturating_sub(2 * border), FIELD_FILL);
        let text = state.text(f);
        let shown = if focused { format!("{text}_") } else { text.to_owned() };
        let pad = 4 * border;
        let fits = ((w.saturating_sub(2 * pad) / scale.max(1) + 1) / ADVANCE).max(1) as usize;
        if f == Field::Text {
            // Wrapped; the last lines stay in view, that is where the typing is.
            let line_h = (GLYPH_H + 2) * scale;
            let rows = (h.saturating_sub(2 * pad) / line_h.max(1)).max(1) as usize;
            let lines = wrap(&shown, fits);
            let skip = lines.len().saturating_sub(rows);
            for (i, line) in lines.iter().skip(skip).enumerate() {
                let ly = y + pad + u32::try_from(i).unwrap_or(0) * line_h;
                draw_text(c.px, c.width, x + pad, ly, scale, FIELD_TEXT, line);
            }
            return;
        }
        // The end of a long line stays in view: that is where the typing is.
        let skip = shown.chars().count().saturating_sub(fits);
        let tail: String = shown.chars().skip(skip).collect();
        draw_text(c.px, c.width, x + pad, y + h.saturating_sub(glyph_h) / 2, scale, FIELD_TEXT, &tail);
    }

    fn draw_status(self, c: &mut Canvas<'_>, state: &PanelState) {
        let scale = self.text_scale(SMALL_SCALE);
        let line_h = (GLYPH_H + 1) * scale;
        let x = self.sx(ROW_LABEL_X);
        let mut y = self.sy(STATUS_Y);
        for (line, rgba) in status_rows(state) {
            c.text(x, y, scale, rgba, &line);
            y += line_h;
        }
    }

    /// A design-pixel x or width in panel pixels.
    fn sx(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.width) / u64::from(DESIGN_W))
    }

    /// A design-pixel y or height in panel pixels.
    fn sy(self, v: u32) -> u32 {
        narrow(u64::from(v) * u64::from(self.height) / u64::from(DESIGN_H))
    }

    /// A design text scale at this panel's size (at least 1).
    fn text_scale(self, design: u32) -> u32 {
        self.sx(design).min(self.sy(design)).max(1)
    }
}

/// `text` in lines of at most `width` characters, broken at spaces where it can be (a word
/// longer than a line is cut).
fn wrap(text: &str, width: usize) -> Vec<String> {
    let width = width.max(1);
    let mut lines = vec![String::new()];
    for word in text.split(' ') {
        let mut word: Vec<char> = word.chars().collect();
        while let Some(line) = lines.last_mut() {
            let len = line.chars().count();
            let sep = usize::from(len > 0);
            if len + sep + word.len() <= width {
                if sep == 1 {
                    line.push(' ');
                }
                line.extend(word.iter());
                break;
            }
            if len == 0 {
                let rest = word.split_off(width);
                line.extend(word.iter());
                word = rest;
            }
            lines.push(String::new());
        }
    }
    lines
}

/// A `u64` known to fit (a coordinate scaled down from a `u32`) as a `u32`.
fn narrow(v: u64) -> u32 {
    u32::try_from(v).unwrap_or(u32::MAX)
}

/// An RGBA8 buffer with clipped drawing.
struct Canvas<'a> {
    px: &'a mut [u8],
    width: u32,
    height: u32,
}

impl Canvas<'_> {
    fn put(&mut self, x: u32, y: u32, rgba: [u8; 4]) {
        if x < self.width && y < self.height {
            let i = (y as usize * self.width as usize + x as usize) * 4;
            self.px[i..i + 4].copy_from_slice(&rgba);
        }
    }

    fn fill(&mut self, x: u32, y: u32, w: u32, h: u32, rgba: [u8; 4]) {
        let (x1, y1) = (x.saturating_add(w).min(self.width), y.saturating_add(h).min(self.height));
        for yy in y..y1 {
            for xx in x..x1 {
                self.put(xx, yy, rgba);
            }
        }
    }

    /// Draws `text` from (`x`, `y`), cut to the characters that fit before the right edge.
    fn text(&mut self, x: u32, y: u32, scale: u32, rgba: [u8; 4], text: &str) {
        let room = self.width.saturating_sub(x);
        self.text_within(x, y, room, scale, rgba, text);
    }

    /// Draws `text` from (`x`, `y`), cut to the characters that fit in `room` pixels.
    fn text_within(&mut self, x: u32, y: u32, room: u32, scale: u32, rgba: [u8; 4], text: &str) {
        let fits = (room / scale.max(1) + 1) / ADVANCE;
        let fit: String = text.chars().take(fits as usize).collect();
        draw_text(self.px, self.width, x, y, scale, rgba, &fit);
    }

    /// Draws `text` centred in the rectangle.
    fn text_centered(&mut self, (x, y, w, h): (u32, u32, u32, u32), scale: u32, rgba: [u8; 4], text: &str) {
        let tw = text_width(text, scale);
        let th = GLYPH_H * scale;
        draw_text(self.px, self.width, x + w.saturating_sub(tw) / 2, y + h.saturating_sub(th) / 2, scale, rgba, text);
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use super::writer::{BAR, piano_bars};
    use super::*;
    use crate::sounds::parse_notes;

    fn centre(r: (u32, u32, u32, u32)) -> (u32, u32) {
        (r.0 + r.2 / 2, r.1 + r.3 / 2)
    }

    fn pixel(out: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
        let i = (y as usize * width as usize + x as usize) * 4;
        [out[i], out[i + 1], out[i + 2], out[i + 3]]
    }

    fn count_in(out: &[u8], width: u32, r: (u32, u32, u32, u32), rgba: [u8; 4]) -> usize {
        let mut n = 0;
        for y in r.1..r.1 + r.3 {
            for x in r.0..r.0 + r.2 {
                n += usize::from(pixel(out, width, x, y) == rgba);
            }
        }
        n
    }

    fn solid(w: u32, h: u32, rgba: [u8; 4]) -> CameraFrame {
        CameraFrame { rgba: Arc::new(rgba.repeat((w * h) as usize)), width: w, height: h, captured: Instant::now() }
    }

    fn button(name: &str, kind: Kind, pinned: bool) -> MacroButton {
        MacroButton { name: name.into(), kind, pinned }
    }

    /// The row with a full page: three pinned sounds, then moves.
    fn full_row() -> MacroRow {
        let mut buttons = vec![button("happy", Kind::Sound, true), button("sad", Kind::Sound, true), button("alarm", Kind::Sound, true)];
        for name in ["P", "square", "s-curve", "twinkle", "wiggle"] {
            buttons.push(button(name, if name == "twinkle" { Kind::Sound } else { Kind::Moves }, false));
        }
        MacroRow { buttons, page_label: "page 1 of 2 · 9 macros".into(), ..MacroRow::default() }
    }

    fn closed() -> PanelState {
        PanelState { macros: full_row(), ..PanelState::default() }
    }

    fn open(delete: Option<bool>) -> PanelState {
        let writer = WriterView {
            name: "wiggle".into(),
            text: "M0.2,0,0.5 M0,0.8,0.25".into(),
            summary: "5 moves · 0.2 m · 2.0 s · ends at start".into(),
            ok: true,
            preview: Preview::Path((0..=20).map(|i| (0.0, f64::from(i) * 0.01)).collect()),
            delete,
            ..WriterView::default()
        };
        PanelState { macros: full_row(), writer: Some(writer), focus: Some(Field::Text), ..PanelState::default() }
    }

    #[test]
    fn every_button_is_hit_at_its_centre_and_is_big_enough() {
        for panel in [Panel::default(), Panel::new(1920, 1080), Panel::new(1280, 800)] {
            let camera = PanelState { status: ControlStatus { pan_tilts: true, ..ControlStatus::default() }, ..closed() };
            let ends = PanelState { end: Some(false), ..closed() };
            for state in [closed(), camera, ends, open(None), open(Some(false))] {
                for b in state.visible() {
                    let r = panel.button_rect(b);
                    let (dw, dh) = (r.2 * DESIGN_W / panel.width(), r.3 * DESIGN_H / panel.height());
                    assert!(dw >= 79 && dh >= 27, "{b:?} is {r:?} on {panel:?}");
                    let (x, y) = centre(r);
                    assert_eq!(panel.hit(x, y, &state), Some(b), "{b:?} on {panel:?}");
                    assert_eq!(panel.hit(r.0, r.1, &state), Some(b), "top-left corner of {b:?}");
                    assert_eq!(panel.hit(r.0 + r.2, r.1 + r.3 / 2, &state), None, "just right of {b:?}");
                }
            }
        }
    }

    #[test]
    fn only_the_buttons_of_the_state_are_shown() {
        let panel = Panel::default();
        let closed = closed();
        let shown = closed.visible();
        assert!(shown.contains(&PanelButton::Go) && shown.contains(&PanelButton::Field(Field::Notes)));
        assert!(!shown.contains(&PanelButton::Save) && !shown.contains(&PanelButton::Field(Field::Text)));
        assert!(!shown.iter().any(|b| matches!(b, PanelButton::Sound(_))), "sounds are macro buttons now");
        let few =
            PanelState { macros: MacroRow { buttons: vec![button("happy", Kind::Sound, true)], ..MacroRow::default() }, ..closed.clone() };
        assert_eq!(few.visible().iter().filter(|b| matches!(b, PanelButton::Macro(_))).count(), 1);
        let slot = panel.button_rect(PanelButton::Macro(3));
        assert_eq!(panel.hit(centre(slot).0, centre(slot).1, &few), None, "an empty slot is not a button");
        // The writer takes the place of MOVE and NOTES; Delete shows only for a saved macro.
        let new = open(None);
        let go = panel.button_rect(PanelButton::Go);
        assert_ne!(panel.hit(centre(go).0, centre(go).1, &new), Some(PanelButton::Go));
        assert!(!new.visible().contains(&PanelButton::Delete));
        assert!(open(Some(false)).visible().contains(&PanelButton::Delete));
        assert_eq!(open(Some(true)).label(PanelButton::Delete), "Click again to delete");
        assert!(!shown.contains(&PanelButton::EndSession), "only where the host can end a session");
        let ends = |clicked| PanelState { end: Some(clicked), ..closed.clone() };
        assert!(ends(false).visible().contains(&PanelButton::EndSession));
        assert_eq!(ends(false).label(PanelButton::EndSession), "End session");
        assert_eq!(ends(true).label(PanelButton::EndSession), "Click again to end");
        assert_eq!(closed.label(PanelButton::Macro(0)), "*\u{266a}happy");
        assert_eq!(closed.label(PanelButton::Macro(7)), "~wiggle");
    }

    #[test]
    fn a_pan_tilt_camera_has_tilts_in_place_of_what_it_cannot_do() {
        let status = ControlStatus { pan_tilts: true, ..ControlStatus::default() };
        let camera = PanelState { status, ..closed() };
        let (robot, shown) = (closed().visible(), camera.visible());
        let only = |a: &[PanelButton], b: &[PanelButton]| a.iter().filter(|x| !b.contains(x)).copied().collect::<Vec<_>>();
        assert_eq!(only(&shown, &robot), [PanelButton::TiltUp, PanelButton::TiltDown]);
        assert_eq!(only(&robot, &shown), [PanelButton::Move(Motion::Forward), PanelButton::Move(Motion::Back), PanelButton::GoHome]);
        // Its help line fits the panel, and is another one.
        let panel = Panel::default();
        for help in [HELP, HELP_PAN_TILT] {
            assert!(ROW_LABEL_X + text_width(help, SMALL_SCALE) <= DESIGN_W, "{help}");
        }
        let (mut a, mut b) = (Vec::new(), Vec::new());
        panel.draw(&mut a, None, &closed());
        panel.draw(&mut b, None, &camera);
        let row = |out: &[u8]| out[(HELP_Y * DESIGN_W * 4) as usize..((HELP_Y + GLYPH_H * SMALL_SCALE) * DESIGN_W * 4) as usize].to_vec();
        assert_ne!(row(&a), row(&b));
    }

    #[test]
    fn points_outside_every_button_hit_nothing() {
        let panel = Panel::default();
        let state = closed();
        for (x, y) in [(10, 10), (416, 234), (640, 700), (1279, 719), (840, 100), (50, 500), (714, 500), (1000, 520)] {
            assert_eq!(panel.hit(x, y, &state), None, "({x}, {y})");
        }
        // The gap between two buttons.
        let a = panel.button_rect(PanelButton::Move(Motion::Forward));
        assert_eq!(panel.hit(a.0 + 10, a.1 + a.3, &state), None);
    }

    #[test]
    fn buttons_do_not_overlap_and_stay_in_their_places() {
        let panel = Panel::default();
        for state in [closed(), PanelState { end: Some(true), ..closed() }, open(Some(true))] {
            let rects: Vec<_> = state.visible().iter().map(|b| (*b, panel.button_rect(*b))).collect();
            for (i, (a, ra)) in rects.iter().enumerate() {
                for (b, rb) in &rects[i + 1..] {
                    let apart = ra.0 + ra.2 <= rb.0 || rb.0 + rb.2 <= ra.0 || ra.1 + ra.3 <= rb.1 || rb.1 + rb.3 <= ra.1;
                    assert!(apart, "{a:?} {ra:?} overlaps {b:?} {rb:?}");
                }
                if ra.0 >= CAMERA_W {
                    assert!(ra.0 >= 848 && ra.0 + ra.2 <= 1280 && ra.1 + ra.3 <= 542, "{a:?} {ra:?} is in the right-hand columns");
                } else {
                    assert!(ra.0 + ra.2 <= CAMERA_W && ra.1 >= CAMERA_H && ra.1 + ra.3 <= STATUS_Y, "{a:?} {ra:?} is under the camera");
                }
            }
            let preview = panel.preview_rect();
            for (b, r) in &rects {
                let apart =
                    r.0 + r.2 <= preview.0 || r.1 + r.3 <= preview.1 || r.1 >= preview.1 + preview.3 || r.0 >= preview.0 + preview.2;
                assert!(state.writer.is_none() || apart, "{b:?} is clear of the preview");
            }
        }
    }

    #[test]
    fn status_line_names_the_running_and_the_last_done_move() {
        let s = |running, last_done| ControlStatus { running, last_done, ..ControlStatus::default() };
        assert_eq!(status_line(&s(None, None)), "idle · last done none");
        assert_eq!(status_line(&s(Some(12), Some(11))), "move #12 running · last done #11");
        assert_eq!(status_line(&s(None, Some(3))), "idle · last done #3");
        assert_eq!(status_line(&s(Some(1), None)), "move #1 running · last done none");
        let queued = ControlStatus { running: Some(14), last_done: Some(13), queued_ms: 2000, ..ControlStatus::default() };
        assert_eq!(status_line(&queued), "move #14 running · queued 2.0 s · last done #13");
        let home = ControlStatus { going_home: true, ..ControlStatus::default() };
        assert_eq!(status_line(&home), "idle · last done none · going home");
        let still = ControlStatus { stationary: true, ..ControlStatus::default() };
        assert_eq!(status_line(&still), "stationary (camera only) · idle · last done none");
    }

    #[test]
    fn labels_are_drawn_inside_their_buttons() {
        let panel = Panel::default();
        let mut out = Vec::new();
        for state in [closed(), PanelState { end: Some(false), ..closed() }, PanelState { end: Some(true), ..closed() }, open(Some(true))] {
            panel.draw(&mut out, None, &state);
            assert_eq!(out.len(), 1280 * 720 * 4);
            for b in state.visible().into_iter().filter(|b| !matches!(b, PanelButton::Field(_))) {
                let r = panel.button_rect(b);
                let label = state.label(b);
                let colour =
                    if b == PanelButton::Filter(Filter::All) || b == PanelButton::Tab(Kind::Moves) { PRESSED_LABEL } else { LABEL };
                let label_px = count_in(&out, 1280, r, colour);
                assert!(label_px >= 4 * 4 * label.chars().count().min(4), "{b:?}: {label_px} label pixels");
                let (x, y) = centre(r);
                let around = (x - r.2 / 2 + 4, y, 1, 1);
                assert_eq!(count_in(&out, 1280, around, colour), 0, "{b:?}: the label is centred, not at the edge");
            }
        }
    }

    #[test]
    fn a_held_button_is_drawn_pressed_and_a_playing_sound_greys_the_others() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let state = PanelState {
            status: ControlStatus { held: Some(Motion::TurnLeft), ..ControlStatus::default() },
            sound_playing: Some("sad".into()),
            ..closed()
        };
        panel.draw(&mut out, None, &state);
        let inner = |b| {
            let r = panel.button_rect(b);
            pixel(&out, 1280, r.0 + 6, r.1 + 6)
        };
        assert_eq!(inner(PanelButton::Move(Motion::TurnLeft)), PRESSED_FILL);
        assert_eq!(inner(PanelButton::Move(Motion::Forward)), MOVE_FILL);
        assert_eq!(inner(PanelButton::Macro(1)), PRESSED_FILL, "sad plays");
        assert_eq!(inner(PanelButton::Macro(0)), GREYED_FILL);
        assert_eq!(inner(PanelButton::Macro(6)), GREYED_FILL, "twinkle is a sound too");
        assert_eq!(inner(PanelButton::Macro(3)), MACRO_FILL, "a move macro is not greyed");
        assert_eq!(inner(PanelButton::Stop), STOP_FILL);
        assert_eq!(inner(PanelButton::GoHome), HOME_FILL);
        assert_eq!(inner(PanelButton::Filter(Filter::All)), PRESSED_FILL, "the filter shown is lit");
        let going = PanelState {
            status: ControlStatus { going_home: true, ..ControlStatus::default() },
            macros: MacroRow { edit: true, rec: true, ..full_row() },
            ..PanelState::default()
        };
        panel.draw(&mut out, None, &going);
        let lit = |b| {
            let r = panel.button_rect(b);
            pixel(&out, 1280, r.0 + 6, r.1 + 6)
        };
        assert_eq!(lit(PanelButton::GoHome), PRESSED_FILL, "going home lights GO HOME");
        assert_eq!(lit(PanelButton::MacroEdit), PRESSED_FILL, "edit mode lights Edit");
        assert_eq!(lit(PanelButton::MacroRec), STOP_FILL, "recording lights Rec red");
    }

    #[test]
    fn a_focused_field_shows_its_text_and_a_caret_and_keeps_the_end_of_a_long_line_in_view() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let field = panel.button_rect(PanelButton::Field(Field::Move));
        let notes = panel.button_rect(PanelButton::Field(Field::Notes));
        panel.draw(&mut out, None, &PanelState::default());
        assert_eq!(count_in(&out, 1280, field, FIELD_TEXT), 0, "an empty field unfocused");
        let typed = PanelState { move_text: "F0.6 L45".into(), focus: Some(Field::Move), ..PanelState::default() };
        panel.draw(&mut out, None, &typed);
        let with_text = count_in(&out, 1280, field, FIELD_TEXT);
        assert!(with_text > 100, "{with_text}");
        assert_eq!(pixel(&out, 1280, field.0, field.1), FOCUS_OUTLINE);
        assert_eq!(pixel(&out, 1280, notes.0, notes.1), OUTLINE);
        assert_eq!(count_in(&out, 1280, notes, FIELD_TEXT), 0);
        // The row labels are drawn left of the fields.
        assert!(count_in(&out, 1280, (0, field.1, field.0, field.3), ROW_LABEL) > 50);
        // A line too long for the field: nothing spills onto Go.
        let long = PanelState { move_text: "F0.1 ".repeat(40), focus: Some(Field::Move), ..PanelState::default() };
        panel.draw(&mut out, None, &long);
        let go = panel.button_rect(PanelButton::Go);
        assert_eq!(count_in(&out, 1280, go, FIELD_TEXT), 0);
        assert_eq!(count_in(&out, 1280, (field.0 + field.2, field.1, go.0 - field.0 - field.2, field.3), FIELD_TEXT), 0);
    }

    #[test]
    fn the_writer_text_wraps_and_keeps_its_last_lines_in_view() {
        assert_eq!(wrap("F0.3 L90 F0.3", 8), ["F0.3 L90", "F0.3"]);
        assert_eq!(wrap("abcdefghij", 4), ["abcd", "efgh", "ij"]);
        assert_eq!(wrap("", 4), [""]);
        let panel = Panel::default();
        let mut out = Vec::new();
        let mut state = open(None);
        if let Some(w) = state.writer.as_mut() {
            w.text = "F0.1 ".repeat(100);
        }
        panel.draw(&mut out, None, &state);
        let text = panel.button_rect(PanelButton::Field(Field::Text));
        assert!(count_in(&out, 1280, text, FIELD_TEXT) > 300);
        let below = (text.0, text.1 + text.3, text.2, 4);
        assert_eq!(count_in(&out, 1280, below, FIELD_TEXT), 0, "nothing spills below the box");
    }

    #[test]
    fn the_preview_draws_the_path_or_one_bar_per_note() {
        let panel = Panel::default();
        let mut out = Vec::new();
        panel.draw(&mut out, None, &open(None));
        let preview = panel.preview_rect();
        assert!(count_in(&out, 1280, preview, super::writer::BAR) > 20, "the path");
        let twinkle = parse_notes("C5 C5 G5 G5 A5 A5 G5:2 /normal").unwrap_or_else(|e| unreachable!("{e}"));
        let bars = piano_bars(&twinkle.notes, preview);
        assert_eq!(bars.len(), 7, "one bar a note");
        assert_eq!(bars[0].1, bars[1].1, "the same note on the same row");
        assert!(bars[2].1 < bars[0].1 && bars[4].1 < bars[2].1, "higher notes higher up: {bars:?}");
        assert!(bars[6].2 > bars[5].2 * 3 / 2, "G5:2 is twice as long");
        assert!(bars.windows(2).all(|w| w[0].0 + w[0].2 <= w[1].0), "left to right in time");
        let rest = parse_notes("C5 - C5").unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(piano_bars(&rest.notes, preview).len(), 2, "a rest has no bar");
        let mut state = open(None);
        if let Some(w) = state.writer.as_mut() {
            w.kind = Kind::Sound;
            w.preview = Preview::Notes(twinkle.notes.clone());
        }
        panel.draw(&mut out, None, &state);
        assert!(count_in(&out, 1280, preview, BAR) > 200);
    }

    #[test]
    fn the_path_preview_marks_start_and_end_and_names_its_grid() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let preview = panel.preview_rect();
        let mut state = open(None);
        if let Some(w) = state.writer.as_mut() {
            w.preview = Preview::Path((0..=30).map(|i| (f64::from(i) * 0.01, 0.0)).collect());
        }
        panel.draw(&mut out, None, &state);
        // A 7x7 dot and its letter each.
        assert!(count_in(&out, 1280, preview, super::writer::START) > 49 + 10, "S");
        assert!(count_in(&out, 1280, preview, super::writer::END) > 49 + 10, "E");
        // The title names the grid: wider than "path" alone.
        let title = (preview.0, preview.1, preview.2, 22);
        let title_px = count_in(&out, 1280, title, ROW_LABEL);
        assert!(title_px > 4 * 60, "{title_px}");
    }

    #[test]
    fn the_piano_roll_names_its_pitches_and_length() {
        assert_eq!(super::writer::note_name(72), "C5");
        assert_eq!(super::writer::note_name(66), "F#4");
        assert_eq!(super::writer::note_name(96), "C7");
        let panel = Panel::default();
        let mut out = Vec::new();
        let preview = panel.preview_rect();
        let twinkle = parse_notes("C5 C5 G5 G5 A5 A5 G5:2 /normal").unwrap_or_else(|e| unreachable!("{e}"));
        let mut state = open(None);
        if let Some(w) = state.writer.as_mut() {
            w.kind = Kind::Sound;
            w.preview = Preview::Notes(twinkle.notes);
        }
        panel.draw(&mut out, None, &state);
        // Labels down the left side (A5 and C5) and along the bottom (0 and 2.0 s).
        let left = (preview.0 + 4, preview.1 + 24, 40, preview.3 - 30);
        assert!(count_in(&out, 1280, left, ROW_LABEL) > 60, "pitch labels");
        let bottom = (preview.0 + 44, preview.1 + preview.3 - 22, preview.2 - 50, 18);
        assert!(count_in(&out, 1280, bottom, ROW_LABEL) > 60, "time axis");
        assert_eq!(count_in(&out, 1280, left, BAR), 0, "bars stay right of the labels");
    }

    #[test]
    fn the_camera_is_scaled_to_fit_and_letterboxed() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let green = [0, 200, 0, 255];
        let state = PanelState { camera_age_ms: Some(100), ..PanelState::default() };
        // 4:3 into 832x468: 624x468, centred, with 104 px bars.
        panel.draw(&mut out, Some(&solid(64, 48, green)), &state);
        assert_eq!(pixel(&out, 1280, 416, 234), green);
        assert_eq!(pixel(&out, 1280, 110, 10), green);
        assert_eq!(pixel(&out, 1280, 10, 234), LETTERBOX);
        assert_eq!(pixel(&out, 1280, 822, 234), LETTERBOX);
        assert_eq!(count_in(&out, 1280, panel.camera_rect(), BANNER), 0, "a fresh picture has no banner");
        // A wider-than-16:9 picture gets bars above and below.
        panel.draw(&mut out, Some(&solid(200, 50, green)), &state);
        assert_eq!(pixel(&out, 1280, 416, 234), green);
        assert_eq!(pixel(&out, 1280, 416, 10), LETTERBOX);
    }

    #[test]
    fn a_stale_camera_shows_the_banner_over_the_last_picture() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let state = PanelState { camera_age_ms: Some(CAMERA_LOST_MS + 1), ..PanelState::default() };
        let blue = [0, 0, 220, 255];
        panel.draw(&mut out, Some(&solid(640, 360, blue)), &state);
        assert!(count_in(&out, 1280, panel.camera_rect(), BANNER) > 10_000);
        assert_eq!(pixel(&out, 1280, 416, 20), blue, "the last picture still shows around the banner");
    }

    #[test]
    fn a_broken_frame_draws_as_no_camera() {
        let panel = Panel::default();
        let mut out = Vec::new();
        let broken = CameraFrame { rgba: Arc::new(vec![0; 10]), width: 640, height: 360, captured: Instant::now() };
        panel.draw(&mut out, Some(&broken), &PanelState::default());
        assert_eq!(pixel(&out, 1280, 5, 5), NO_CAMERA);
    }

    #[test]
    fn the_status_line_is_drawn_along_the_bottom() {
        let panel = Panel::default();
        let mut out = Vec::new();
        panel.draw(&mut out, None, &PanelState::default());
        let bottom = (0, STATUS_Y, 1280, 720 - STATUS_Y);
        assert!(count_in(&out, 1280, bottom, STATUS_TEXT) > 500);
        assert_eq!(count_in(&out, 1280, bottom, ERROR_TEXT), 0);
        let state = PanelState {
            status: ControlStatus { last_error: Some("another move is in progress".into()), ..ControlStatus::default() },
            note: Some("hello".into()),
            ..open(Some(false))
        };
        panel.draw(&mut out, None, &state);
        assert!(count_in(&out, 1280, bottom, ERROR_TEXT) > 100);
        assert!(count_in(&out, 1280, bottom, NOTE_TEXT) > 50);
    }

    #[test]
    fn the_status_line_shows_the_time_left_only_with_a_limit() {
        let state = |time_left_s| PanelState { camera_age_ms: Some(40), time_left_s, ..PanelState::default() };
        let line = |s: &PanelState| status_lines(s)[0].clone();
        assert!(line(&state(Some(125))).ends_with("camera 40 ms · 2:05 left"), "{}", line(&state(Some(125))));
        assert!(line(&state(Some(0))).ends_with("· 0:00 left"));
        assert!(!line(&state(None)).contains("left"));
    }

    #[test]
    fn drawing_is_deterministic_and_survives_odd_sizes() {
        let state = PanelState {
            status: ControlStatus { running: Some(4), last_done: Some(3), held: Some(Motion::Forward), ..ControlStatus::default() },
            camera_age_ms: Some(40),
            note: Some("x".repeat(500)),
            sound_playing: None,
            move_text: "F0.6 ".repeat(100),
            focus: Some(Field::Move),
            ..closed()
        };
        let frame = solid(640, 360, [10, 20, 30, 255]);
        let panel = Panel::default();
        let (mut a, mut b) = (Vec::new(), Vec::new());
        for state in [state, open(Some(true))] {
            panel.draw(&mut a, Some(&frame), &state);
            panel.draw(&mut b, Some(&frame), &state);
            assert_eq!(a, b);
            for (w, h) in [(1, 1), (7, 3), (320, 180), (3000, 100)] {
                let p = Panel::new(w, h);
                p.draw(&mut a, Some(&frame), &state);
                assert_eq!(a.len(), (w * h * 4) as usize);
            }
        }
    }
}
