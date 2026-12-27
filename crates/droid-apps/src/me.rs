//! The tab where an agent sees what it is told, and changes it for its next session: its name, its
//! standing instructions, how it behaves, and how hard it thinks. The session that is open keeps what it
//! started with. How the device works and the rule about stopping are shown, and nothing changes them.
//!
//! The page keeps a draft. Save takes two clicks and says at the first one what it changes; the program
//! then stores the draft ([`Me::edit`] answers with it) and tells the page how that went
//! ([`Me::stored`]). A draft that was not stored stays.

mod app;

use serde::{Deserialize, Serialize};

use crate::canvas::{BG, Canvas, Color, Hits, MINT, MUTED, Point, Rect, WHITE, contains};
use crate::{font, small};

pub use self::app::{MeApp, ProfileStore};

/// The most letters of each text.
pub const NAME_MAX: usize = 64;
pub const INSTRUCTIONS_MAX: usize = 8000;
pub const BEHAVIOR_MAX: usize = 4000;

const PAPER: Color = [25, 37, 47, 255];
/// The line the next letter goes into.
const LINE: Color = [38, 58, 70, 255];
const MARGIN: Point = (10, 8);
const LINE_H: u32 = 18;
const LETTER_W: u32 = 2 * font::ADVANCE;
/// A row of buttons, and one with the room under it.
const BUTTON_H: u32 = 36;
const ROW_H: u32 = 42;
/// What is under the text: the row with Save, and the hint.
const FOOT_H: u32 = ROW_H + 24;
const NOT_READ: &str = "What is saved could not be read yet";
const NOT_ALLOWED: &str = "Your owner does not let you change this";
/// The fields, as the agent is told of them.
const NAME: &str = "name";
const INSTRUCTIONS: &str = "instructions";
const BEHAVIOR: &str = "behavior";
const THINKING: &str = "thinking";
const SAVING: &str = "Saving. Wait a moment";

/// How hard the model thinks before each step.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub enum Effort {
    Low,
    Medium,
    High,
    Xhigh,
}

impl Effort {
    pub const ALL: [Effort; 4] = [Effort::Low, Effort::Medium, Effort::High, Effort::Xhigh];

    /// The name the model's service knows it by.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Effort::Low => "low",
            Effort::Medium => "medium",
            Effort::High => "high",
            Effort::Xhigh => "xhigh",
        }
    }

    /// The effort of that name.
    #[must_use]
    pub fn named(name: &str) -> Option<Effort> {
        Effort::ALL.into_iter().find(|e| e.as_str() == name)
    }

    fn label(self) -> &'static str {
        match self {
            Effort::Low => "Low",
            Effort::Medium => "Medium",
            Effort::High => "High",
            Effort::Xhigh => "Extra high",
        }
    }
}

/// What an agent may change about itself.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Profile {
    pub name: String,
    pub instructions: String,
    /// `None` is the built-in text.
    pub behavior: Option<String>,
    /// `None` is the default, the highest.
    pub effort: Option<Effort>,
}

impl Profile {
    /// What a call to the model is told of the name and the standing instructions, to put after the rest.
    #[must_use]
    pub fn told(&self) -> String {
        let mut text = String::new();
        if !self.name.trim().is_empty() {
            text = format!("\n\nYour name is {}.", self.name.trim());
        }
        if !self.instructions.trim().is_empty() {
            text.push_str("\n\nThe owner's standing instructions:\n");
            text.push_str(self.instructions.trim());
        }
        text
    }

    /// The fields in which it differs from `other`.
    fn differs(&self, other: &Profile) -> Vec<&'static str> {
        [
            (NAME, self.name != other.name),
            (INSTRUCTIONS, self.instructions != other.instructions),
            (BEHAVIOR, self.behavior != other.behavior),
            (THINKING, self.effort != other.effort),
        ]
        .into_iter()
        .filter_map(|(field, differs)| differs.then_some(field))
        .collect()
    }
}

/// What the session that is open runs with.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Running {
    pub profile: Profile,
    /// How the device works.
    pub device: String,
    /// The built-in text about how to behave.
    pub behavior: String,
    /// What is added whatever the agent or its owner wrote. One line.
    pub always: String,
}

/// What is saved for the next session.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Stored {
    pub profile: Profile,
    /// Whether the owner lets the agent change it.
    pub allowed: bool,
    /// How many more saves this session may make, where that is limited.
    pub left: Option<u32>,
}

/// Why nothing was read or saved.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Refused {
    NotAllowed,
    /// Somebody changed it since it was read. This is what is saved now.
    Changed(Box<Stored>),
    TooMany,
    TooLong,
    /// Anything else, in words for the agent.
    Failed(String),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum View {
    /// What the next session starts with.
    Next,
    /// What this session runs with.
    Now,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Part {
    Instructions,
    Behavior,
    Device,
}

/// The tab's buttons.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Edit {
    Show(View),
    Name,
    Think(Effort),
    Read(Part),
    BuiltIn,
    Back,
    Forth,
    Save,
    UndoAll,
    DeleteLine,
}

impl Edit {
    /// The words on the button.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Edit::Show(View::Next) => "Next session",
            Edit::Show(View::Now) => "This session",
            Edit::Name => "Name",
            Edit::Think(effort) => effort.label(),
            Edit::Read(Part::Instructions) => "Instructions",
            Edit::Read(Part::Behavior) => "Behavior",
            Edit::Read(Part::Device) => "Device",
            Edit::BuiltIn => "Built-in",
            Edit::Back => "<",
            Edit::Forth => ">",
            Edit::Save => "Save",
            Edit::UndoAll => "Undo all",
            Edit::DeleteLine => "Delete line",
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Focus {
    /// The name; all of it is replaced by what is typed next.
    WholeName,
    Name,
    Text,
}

pub struct Me {
    area: Rect,
    running: Running,
    /// What is saved, as far as this page knows.
    saved: Option<Stored>,
    draft: Profile,
    view: View,
    part: Part,
    focus: Focus,
    /// Where in the text the next letter goes, in bytes.
    caret: usize,
    /// The first line that is shown.
    top: usize,
    confirm: bool,
    /// The save that is under way.
    saving: Option<Profile>,
    /// The saves that nobody answered: one of them may have been taken.
    unknown: Vec<Profile>,
}

impl Me {
    /// A page over `area`, at least 648 x 400. Until [`Me::read`] says what is saved, nothing can be
    /// changed.
    #[must_use]
    pub fn new(area: Rect, running: Running) -> Me {
        Me {
            area,
            draft: running.profile.clone(),
            caret: running.profile.instructions.len(),
            running,
            saved: None,
            view: View::Next,
            part: Part::Instructions,
            focus: Focus::Text,
            top: 0,
            confirm: false,
            saving: None,
            unknown: Vec::new(),
        }
    }

    /// Whether the draft has something that is not saved.
    #[must_use]
    pub fn unsaved(&self) -> bool {
        self.saved.as_ref().is_some_and(|s| self.clean() != s.profile)
    }

    /// Forgets a first click on Save.
    pub fn cancel_confirm(&mut self) {
        self.confirm = false;
    }

    /// The draft as it is saved.
    fn clean(&self) -> Profile {
        let own = self.draft.behavior.as_deref().map(str::trim).filter(|b| !b.is_empty() && *b != self.running.behavior.trim());
        Profile { name: self.draft.name.trim().to_owned(), behavior: own.map(str::to_owned), ..self.draft.clone() }
    }

    /// Takes what was read. What is new in it goes into the draft, also over what the draft had there,
    /// which `message` says then. During a save the answer to that is what counts.
    pub fn read(&mut self, answer: Result<Stored, Refused>, message: &mut String) {
        match answer {
            _ if self.saving.is_some() => {}
            Ok(now) => {
                let News { theirs, lost } = self.take(now);
                if lost {
                    *message = replaced(&theirs);
                } else if message == NOT_READ {
                    message.clear();
                }
            }
            Err(e) => *message = format!("Could not read what is saved: {}", why(&e)),
        }
    }

    /// Takes the answer to a save. After a refusal the draft stays, but for what somebody else changed
    /// meanwhile: that takes its place, so that nobody's change is written over unseen.
    pub fn stored(&mut self, answer: Result<Stored, Refused>, message: &mut String) {
        let asked = self.saving.take();
        let (now, refused) = match answer {
            Ok(now) => (now, false),
            Err(Refused::Changed(now)) => (*now, true),
            Err(e) => {
                if e == Refused::NotAllowed
                    && let Some(saved) = &mut self.saved
                {
                    saved.allowed = false;
                }
                if matches!(e, Refused::Failed(_)) {
                    self.unknown.extend(asked);
                }
                *message = format!("Not saved: {}", why(&e));
                return;
            }
        };
        if !refused {
            self.next_name();
        }
        let News { theirs, lost } = self.take(now);
        let saved = self.saved.as_ref();
        *message = if refused && saved.is_some_and(|s| !s.allowed) {
            format!("Not saved: {}", why(&Refused::NotAllowed))
        } else if refused && lost {
            replaced(&theirs)
        } else if refused && self.unsaved() && theirs.is_empty() {
            "Not saved yet. Save again".into()
        } else if refused && self.unsaved() {
            format!("Not saved: changed meanwhile: {}. Look, then Save again", theirs.join(", "))
        } else {
            let left = saved.and_then(|s| s.left).map_or_else(String::new, |n| format!(". Saves left: {n}"));
            format!("Saved for your next session{left}")
        };
    }

    /// Puts `now` in the place of what was saved, and what is new in it into the draft.
    fn take(&mut self, now: Stored) -> News {
        self.confirm = false;
        let draft = self.clean();
        let shown = self.text().to_owned();
        // What it saved itself, without having heard so, is nobody else's change.
        let own = std::mem::take(&mut self.unknown).into_iter().find(|asked| *asked == now.profile);
        let before = own.unwrap_or_else(|| self.saved.as_ref().map_or_else(|| draft.clone(), |s| s.profile.clone()));
        let theirs = now.profile.differs(&before);
        let (mine, apart) = (draft.differs(&before), draft.differs(&now.profile));
        let lost = theirs.iter().any(|field| mine.contains(field) && apart.contains(field));
        let Profile { name, instructions, behavior, effort } = &now.profile;
        let first = self.saved.is_none();
        let takes = |field| first || theirs.contains(&field);
        if takes(NAME) {
            if self.draft.name != *name {
                self.next_name();
            }
            self.draft.name.clone_from(name);
        }
        if takes(INSTRUCTIONS) {
            self.draft.instructions.clone_from(instructions);
        }
        if takes(BEHAVIOR) {
            self.draft.behavior.clone_from(behavior);
        }
        if takes(THINKING) {
            self.draft.effort = *effort;
        }
        self.saved = Some(now);
        if self.text() == shown {
            self.settle();
        } else {
            // Another text: what is typed next goes to its end, as after opening it.
            self.goes_to(usize::MAX);
            self.follow();
        }
        News { theirs, lost }
    }

    /// Why the draft cannot be changed now, if so.
    fn closed(&self) -> Option<&'static str> {
        match &self.saved {
            _ if self.saving.is_some() => Some(SAVING),
            None => Some(NOT_READ),
            Some(saved) if !saved.allowed => Some(NOT_ALLOWED),
            Some(_) => None,
        }
    }

    /// The text that is shown.
    fn text(&self) -> &str {
        let profile = if self.view == View::Now { &self.running.profile } else { &self.draft };
        match self.part {
            Part::Instructions => &profile.instructions,
            Part::Behavior => profile.behavior.as_deref().unwrap_or(&self.running.behavior),
            Part::Device => &self.running.device,
        }
    }

    /// The text of the draft that is shown, to change it, and how long it may be. The built-in text
    /// becomes the agent's own. `None`, with the reason, for one that nothing changes.
    fn own_text(&mut self, message: &mut String) -> Option<(&mut String, usize)> {
        let why = match (self.view, self.part) {
            (View::Now, _) => Some("This session keeps what it has. Open Next session"),
            (_, Part::Device) => Some("Only your owner changes this text"),
            _ => self.closed(),
        };
        if let Some(why) = why {
            why.clone_into(message);
            return None;
        }
        Some(match self.part {
            Part::Behavior => (self.draft.behavior.get_or_insert_with(|| self.running.behavior.clone()), BEHAVIOR_MAX),
            _ => (&mut self.draft.instructions, INSTRUCTIONS_MAX),
        })
    }

    /// Puts the caret at byte `at` of the text, or before it if that is inside a letter.
    fn goes_to(&mut self, at: usize) {
        self.caret = self.text().floor_char_boundary(at);
    }

    /// The name there is counts as done: what is typed next takes its place.
    fn next_name(&mut self) {
        if self.focus == Focus::Name {
            self.focus = Focus::WholeName;
        }
    }

    /// After the text that is shown has become another one: the caret and the first line are in it.
    fn settle(&mut self) {
        self.goes_to(self.caret);
        self.top = self.top.min(self.lines().0.len() - 1);
    }

    /// Where the text is, without the line under it that says what is always added.
    fn page(&self) -> Rect {
        let (x, y, w, h) = self.area;
        let always = if self.part == Part::Behavior { LINE_H } else { 0 };
        (x, y + 3 * ROW_H, w, h.saturating_sub(3 * ROW_H + FOOT_H + always))
    }

    /// The lines as they are shown, as places in the text, and how many fit.
    fn lines(&self) -> (Vec<(usize, usize)>, usize) {
        let (_, _, w, h) = self.page();
        // One less than fit, for the caret after the last.
        let letters = (w.saturating_sub(2 * MARGIN.0) / LETTER_W).saturating_sub(1).max(1);
        (wrap(self.text(), letters as usize), (h.saturating_sub(2 * MARGIN.1) / LINE_H).max(1) as usize)
    }

    /// Shows the line the caret is in.
    fn follow(&mut self) {
        let (lines, fit) = self.lines();
        let at = line_of(&lines, self.caret);
        self.top = self.top.clamp((at + 1).saturating_sub(fit), at);
    }

    /// Does what a button says and puts what to tell the agent into `message`. Answers with what is to be
    /// saved, at the second click on Save; [`Me::stored`] is to follow.
    pub fn edit(&mut self, edit: Edit, message: &mut String) -> Option<Profile> {
        let confirmed = std::mem::take(&mut self.confirm);
        match edit {
            Edit::Show(view) => {
                self.view = view;
                self.open(self.part);
            }
            Edit::Read(part) => self.open(part),
            Edit::Back | Edit::Forth => {
                let (lines, fit) = self.lines();
                self.top = if edit == Edit::Back { self.top.saturating_sub(fit) } else { (self.top + fit).min(lines.len() - 1) };
            }
            Edit::DeleteLine => self.delete_line(message),
            Edit::Name | Edit::Think(_) | Edit::BuiltIn | Edit::Save | Edit::UndoAll => {
                // What is saved can be shown again also when it cannot be changed.
                let closed = self.closed().filter(|why| !(*why == NOT_ALLOWED && edit == Edit::UndoAll));
                // The name may be clicked before the answer is there that it can be typed.
                if self.view == View::Now && (closed.is_none() || (self.saved.is_none() && edit == Edit::Name)) {
                    self.view = View::Next;
                    self.open(self.part);
                }
                if let Some(why) = closed {
                    why.clone_into(message);
                    if self.saved.is_none() && edit == Edit::Name {
                        self.focus = Focus::WholeName;
                    }
                    return None;
                }
                match edit {
                    Edit::Name => self.focus = Focus::WholeName,
                    Edit::Think(effort) => self.draft.effort = Some(effort),
                    Edit::BuiltIn => {
                        self.draft.behavior = None;
                        self.open(Part::Behavior);
                    }
                    Edit::UndoAll => {
                        if let Some(saved) = &self.saved {
                            self.draft = saved.profile.clone();
                        }
                        self.open(self.part);
                    }
                    _ => return self.save(confirmed, message),
                }
            }
        }
        None
    }

    fn open(&mut self, part: Part) {
        self.part = part;
        self.focus = Focus::Text;
        self.top = 0;
        self.goes_to(usize::MAX);
    }

    fn save(&mut self, confirmed: bool, message: &mut String) -> Option<Profile> {
        let draft = self.clean();
        let changes = self.saved.as_ref().map_or_else(Vec::new, |s| draft.differs(&s.profile));
        if changes.is_empty() {
            *message = "Nothing is changed".into();
        } else if draft.name.is_empty() && self.saved.as_ref().is_some_and(|s| !s.profile.name.is_empty()) {
            *message = "A name is needed".into();
        } else if !confirmed {
            self.confirm = true;
            *message = format!("From the next session: new {}. Save again to do it", changes.join(", "));
        } else {
            self.saving = Some(draft.clone());
            *message = SAVING.into();
            return Some(draft);
        }
        None
    }

    fn delete_line(&mut self, message: &mut String) {
        self.focus = Focus::Text;
        let (lines, _) = self.lines();
        let (mut from, mut to) = lines[line_of(&lines, self.caret)];
        let Some((text, _)) = self.own_text(message) else { return };
        // With one line break, the one after it if there is one.
        if text[to..].starts_with('\n') {
            to += 1;
        } else if to == text.len() && text[..from].ends_with('\n') {
            from -= 1;
        }
        text.replace_range(from..to, "");
        self.goes_to(from);
        self.follow();
    }

    /// The pointer goes down at `p`, not on a button; whether it is on the text. The next letter goes
    /// there.
    pub fn pointer_down(&mut self, p: Point) -> bool {
        let page = self.page();
        if !contains(page, p) {
            return false;
        }
        self.confirm = false;
        self.focus = Focus::Text;
        let (lines, _) = self.lines();
        let row = self.top + (p.1.saturating_sub(page.1 + MARGIN.1) / LINE_H) as usize;
        let column = ((p.0 + LETTER_W / 2).saturating_sub(page.0 + MARGIN.0) / LETTER_W) as usize;
        self.caret = match lines.get(row) {
            None => self.text().len(),
            Some(&(from, to)) => {
                let line = &self.text()[from..to];
                // The end of a line that goes on in the next is the beginning of that one.
                let goes_on = lines.get(row + 1).is_some_and(|(next, _)| *next == to);
                let last = line.char_indices().next_back().map_or(0, |(i, _)| i);
                from + line.char_indices().nth(column).map_or(if goes_on { last } else { line.len() }, |(i, _)| i)
            }
        };
        true
    }

    /// Types `text` where the caret is, or into the name. What is too long is left out, which `message`
    /// says.
    pub fn write(&mut self, text: &str, message: &mut String) {
        self.confirm = false;
        if self.focus != Focus::Text {
            self.write_name(text, message);
            return;
        }
        let caret = self.caret;
        let Some((own, most)) = self.own_text(message) else { return };
        let room = most.saturating_sub(own.chars().count());
        let mut letters = text.chars().filter(|c| *c == '\n' || !c.is_control());
        let fits: String = letters.by_ref().take(room).collect();
        if letters.next().is_some() {
            *message = format!("Full: at most {most} letters");
        }
        own.insert_str(caret, &fits);
        self.goes_to(caret + fits.len());
        self.follow();
    }

    fn write_name(&mut self, text: &str, message: &mut String) {
        if let Some(why) = self.closed() {
            why.clone_into(message);
            return;
        }
        let mut letters = text.chars().filter(|c| !c.is_control()).peekable();
        if letters.peek().is_some() && self.focus == Focus::WholeName {
            self.draft.name.clear();
            self.focus = Focus::Name;
        }
        let room = NAME_MAX.saturating_sub(self.draft.name.chars().count());
        self.draft.name.extend(letters.by_ref().take(room));
        if letters.next().is_some() {
            *message = format!("Full: at most {NAME_MAX} letters");
        }
    }

    /// Takes the letter before the caret away, or the last one of the name.
    pub fn backspace(&mut self, message: &mut String) {
        self.confirm = false;
        if self.focus != Focus::Text {
            if let Some(why) = self.closed() {
                why.clone_into(message);
            } else if self.focus == Focus::WholeName {
                self.draft.name.clear();
                self.focus = Focus::Name;
            } else {
                self.draft.name.pop();
            }
            return;
        }
        let caret = self.caret;
        let Some((own, _)) = self.own_text(message) else { return };
        let Some((at, _)) = own[..caret].char_indices().next_back() else { return };
        own.remove(at);
        self.goes_to(at);
        self.follow();
    }

    /// Draws the page and its buttons. `message` takes the place of the hint.
    pub fn draw(&self, canvas: &mut Canvas<'_>, message: &str) -> Hits<Edit> {
        let mut bar = Bar { canvas, hits: Hits::new() };
        let (x, y, w, h) = self.area;
        self.draw_top(&mut bar);
        self.draw_text(bar.canvas);
        let foot = y + h.saturating_sub(FOOT_H) + 4;
        bar.button((x, foot, 100, BUTTON_H), Edit::Save, self.unsaved());
        bar.button((x + 108, foot, 116, BUTTON_H), Edit::UndoAll, false);
        bar.button((x + 232, foot, 148, BUTTON_H), Edit::DeleteLine, false);
        let (lines, fit) = self.lines();
        let shown = format!("Lines {}-{} of {}", self.top + 1, (self.top + fit).min(lines.len()), lines.len());
        bar.canvas.text((x + 392, foot + 11), 2, MUTED, &shown);
        let hint = if message.is_empty() { self.hint() } else { message };
        bar.canvas.text((x, foot + ROW_H + 2), if font::text_width(hint, 2) > w { 1 } else { 2 }, MUTED, hint);
        bar.hits
    }

    fn draw_top(&self, bar: &mut Bar<'_, '_>) {
        let (x, y, w, _) = self.area;
        let now = self.view == View::Now;
        let profile = if now { &self.running.profile } else { &self.draft };
        bar.button((x, y, 164, BUTTON_H), Edit::Show(View::Next), !now);
        bar.button((x + 172, y, 164, BUTTON_H), Edit::Show(View::Now), now);
        let name = (x + 344, y, w.saturating_sub(344), BUTTON_H);
        let focus = if now { Focus::Text } else { self.focus };
        let (paper, ink) = if focus == Focus::WholeName { (MINT, BG) } else { (PAPER, WHITE) };
        bar.canvas.fill(name, paper);
        bar.hits.push((name, Edit::Name));
        let shown = format!("Name: {}{}", profile.name, if focus == Focus::Name { "_" } else { "" });
        let scale = if font::text_width(&shown, 2) > name.2.saturating_sub(16) { 1 } else { 2 };
        // The end of one that is too long, where it is typed.
        let room = (name.2.saturating_sub(16) / (scale * font::ADVANCE)) as usize;
        let from = shown.char_indices().rev().nth(room.saturating_sub(1)).map_or(0, |(i, _)| i);
        bar.canvas.text((name.0 + 8, y + 11), scale, ink, &shown[from..]);

        let y = y + ROW_H;
        bar.canvas.text((x, y + 11), 2, MUTED, "Thinking");
        for (i, effort) in Effort::ALL.into_iter().enumerate() {
            let lit = profile.effort.unwrap_or(Effort::Xhigh) == effort;
            bar.button((x + 104 + small(i) * 136, y, 132, BUTTON_H), Edit::Think(effort), lit);
        }

        let y = y + ROW_H;
        for (left, width, part) in [(0, 160, Part::Instructions), (168, 116, Part::Behavior), (292, 96, Part::Device)] {
            bar.button((x + left, y, width, BUTTON_H), Edit::Read(part), self.part == part);
        }
        if self.part == Part::Behavior && !now {
            bar.button((x + 396, y, 116, BUTTON_H), Edit::BuiltIn, self.draft.behavior.is_none());
        }
        bar.button((x + w.saturating_sub(92), y, 42, BUTTON_H), Edit::Back, false);
        bar.button((x + w.saturating_sub(42), y, 42, BUTTON_H), Edit::Forth, false);
    }

    fn draw_text(&self, canvas: &mut Canvas<'_>) {
        let (x, y, w, h) = self.page();
        canvas.fill((x, y, w, h), PAPER);
        let (lines, fit) = self.lines();
        let typed = self.view == View::Next && self.part != Part::Device && self.focus == Focus::Text && self.closed().is_none();
        let at = line_of(&lines, self.caret);
        for (i, &(from, to)) in lines.iter().enumerate().skip(self.top).take(fit) {
            let top = y + MARGIN.1 + small(i - self.top) * LINE_H;
            if typed && i == at {
                canvas.fill((x, top - 2, w, LINE_H), LINE);
                let before = small(self.text()[from..self.caret.clamp(from, to)].chars().count());
                canvas.fill((x + MARGIN.0 + before * LETTER_W - 2, top - 2, 2, LINE_H), MINT);
            }
            canvas.text((x + MARGIN.0, top), 2, WHITE, &self.text()[from..to]);
        }
        if self.part == Part::Behavior {
            canvas.text((x, y + h + 6), 1, MUTED, &format!("Always added: {}", self.running.always));
        }
    }

    fn hint(&self) -> &str {
        match self.view {
            View::Now => "What this session was started with",
            View::Next => match self.closed() {
                Some(why) => why,
                None if self.unsaved() => "Not saved yet",
                None if self.focus != Focus::Text => "Type the new name, then Save",
                None if self.part == Part::Device => "How your device works. Nothing to change here",
                None => "Click where to type, type, then Save",
            },
        }
    }
}

/// What somebody else changed since the last look.
struct News {
    theirs: Vec<&'static str>,
    /// Whether the draft had changed one of them too, in another way.
    lost: bool,
}

fn replaced(fields: &[&str]) -> String {
    format!("Not saved: {} changed meanwhile. That is shown now: put yours in again", fields.join(", "))
}

fn why(e: &Refused) -> &str {
    match e {
        Refused::NotAllowed => "your owner does not let you change this",
        Refused::Changed(_) => "it was changed meanwhile",
        Refused::TooMany => "no saves left in this session. Go on in the next",
        Refused::TooLong => "the texts are too long together. Shorten one",
        Refused::Failed(why) => why,
    }
}

/// Buttons, collected with what they do.
struct Bar<'c, 'p> {
    canvas: &'c mut Canvas<'p>,
    hits: Hits<Edit>,
}

impl Bar<'_, '_> {
    fn button(&mut self, r: Rect, edit: Edit, lit: bool) {
        self.canvas.button(r, edit.label(), lit.then_some(MINT));
        self.hits.push((r, edit));
    }
}

/// Breaks `text` into lines of at most `letters`, after a space where there is one. Places in bytes, without
/// the line breaks; never none.
#[must_use]
pub fn wrap(text: &str, letters: usize) -> Vec<(usize, usize)> {
    let mut lines = Vec::new();
    let mut start = 0;
    for line in text.split('\n') {
        let end = start + line.len();
        while let Some((cut, _)) = text[start..end].char_indices().nth(letters) {
            let to = start + text[start..start + cut].rfind(' ').map_or(cut, |space| space + 1);
            lines.push((start, to));
            start = to;
        }
        lines.push((start, end));
        start = end + 1;
    }
    lines
}

/// The line that byte `at` is in.
fn line_of(lines: &[(usize, usize)], at: usize) -> usize {
    lines.iter().rposition(|(from, _)| *from <= at).unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    const AREA: Rect = (8, 8, 648, 516);

    fn rover() -> Profile {
        Profile { name: "Rover".into(), instructions: "Be kind to the cat.\nHum.".into(), behavior: None, effort: None }
    }

    fn stored(profile: Profile) -> Stored {
        Stored { profile, allowed: true, left: Some(19) }
    }

    struct Desk {
        me: Me,
        said: String,
    }

    impl Desk {
        /// A page that knows what is saved.
        fn new() -> Desk {
            let running = Running {
                profile: rover(),
                device: "Two wheels.".into(),
                behavior: "Answer people.".into(),
                always: "Stop is stop.".into(),
            };
            let mut desk = Desk { me: Me::new(AREA, running), said: String::new() };
            desk.me.read(Ok(stored(rover())), &mut desk.said);
            assert_eq!(desk.said, "", "reading is nothing to tell");
            desk
        }
        fn draw(&self) -> Hits<Edit> {
            let mut px = vec![0; 1024 * 576 * 4];
            self.me.draw(&mut Canvas::new(&mut px, 1024), &self.said)
        }
        /// Clicks a button that is there to be seen.
        fn click(&mut self, edit: Edit) -> Option<Profile> {
            assert!(self.draw().iter().any(|(_, e)| *e == edit), "{edit:?} is not drawn");
            self.said.clear();
            self.me.edit(edit, &mut self.said)
        }
        /// Clicks on letter `column` of line `row`.
        fn point(&mut self, row: u32, column: u32) {
            let (x, y, _, _) = self.me.page();
            assert!(self.me.pointer_down((x + MARGIN.0 + column * LETTER_W, y + MARGIN.1 + row * LINE_H + 5)));
        }
        fn types(&mut self, text: &str) {
            self.said.clear();
            self.me.write(text, &mut self.said);
        }
        fn takes_back(&mut self, letters: usize) {
            for _ in 0..letters {
                self.me.backspace(&mut self.said);
            }
        }
        fn saves(&mut self) -> Profile {
            assert_eq!(self.click(Edit::Save), None, "the first click only asks");
            self.click(Edit::Save).unwrap()
        }
    }

    #[test]
    fn a_letter_goes_where_the_click_was() {
        let mut d = Desk::new();
        d.point(0, 2);
        d.types(" very");
        d.point(1, 40);
        d.types(" Always.\nDance.");
        assert_eq!(d.me.text(), "Be very kind to the cat.\nHum. Always.\nDance.");
        d.takes_back(2);
        d.point(1, 0);
        d.click(Edit::DeleteLine);
        assert_eq!(d.me.text(), "Be very kind to the cat.\nDanc");
        d.point(9, 0);
        d.click(Edit::DeleteLine);
        assert_eq!(d.me.text(), "Be very kind to the cat.", "under the last line is the last one");
        assert!(!d.me.pointer_down((700, 300)));
        d.click(Edit::UndoAll);
        assert_eq!(d.me.text(), rover().instructions);
        assert!(!d.me.unsaved());
    }

    #[test]
    fn save_says_what_it_changes_and_asks_for_a_second_click() {
        let mut d = Desk::new();
        assert_eq!(d.click(Edit::Save), None);
        assert_eq!(d.said, "Nothing is changed");
        d.click(Edit::Name);
        d.types("Rex\n");
        d.click(Edit::Think(Effort::Low));
        d.click(Edit::Read(Part::Behavior));
        d.types(" Be brief.");
        assert_eq!(d.click(Edit::Save), None);
        assert_eq!(d.said, "From the next session: new name, behavior, thinking. Save again to do it");
        d.types("!");
        let asked = d.saves();
        assert_eq!(
            asked,
            Profile { name: "Rex".into(), behavior: Some("Answer people. Be brief.!".into()), effort: Some(Effort::Low), ..rover() }
        );
        d.types("too late");
        assert_eq!((d.said.as_str(), d.me.clean()), (SAVING, asked.clone()), "nothing is lost between the save and its answer");
        d.me.stored(Ok(stored(asked)), &mut d.said);
        assert_eq!(d.said, "Saved for your next session. Saves left: 19");
        assert!(!d.me.unsaved());
        d.click(Edit::BuiltIn);
        assert_eq!(d.saves().behavior, None);
    }

    #[test]
    fn a_draft_stays_when_it_is_not_saved() {
        let mut d = Desk::new();
        d.click(Edit::Name);
        d.types("Rex");
        let failures = [Refused::NotAllowed, Refused::TooMany, Refused::TooLong, Refused::Failed("no connection".into())];
        for refused in failures.into_iter().rev() {
            let draft = d.saves();
            d.me.stored(Err(refused.clone()), &mut d.said);
            assert_eq!(d.said, format!("Not saved: {}", why(&refused)));
            assert!(d.me.unsaved() && d.me.clean() == draft);
        }
        assert_eq!(d.click(Edit::Save), None);
        assert_eq!(d.said, NOT_ALLOWED);
    }

    #[test]
    fn what_the_owner_changed_meanwhile_is_not_lost() {
        let mut d = Desk::new();
        d.click(Edit::Name);
        d.types("Rex");
        d.saves();
        let theirs = Profile { instructions: "Sing.".into(), ..rover() };
        d.me.stored(Err(Refused::Changed(Box::new(stored(theirs)))), &mut d.said);
        assert_eq!(d.said, "Not saved: changed meanwhile: instructions. Look, then Save again");
        let again = d.saves();
        assert_eq!(again, Profile { name: "Rex".into(), instructions: "Sing.".into(), ..rover() });
        // The answer to the save before was lost, and it had been taken.
        d.me.stored(Err(Refused::Changed(Box::new(stored(again)))), &mut d.said);
        assert!(d.said.starts_with("Saved for your next session") && !d.me.unsaved(), "{}", d.said);
    }

    #[test]
    fn a_draft_is_never_saved_over_what_somebody_else_wrote() {
        let theirs = Profile { instructions: "Never go into the nursery.".into(), ..rover() };
        for refused in [false, true] {
            let mut d = Desk::new();
            d.types(" Sing.");
            d.click(Edit::Think(Effort::Low));
            d.click(Edit::Save);
            // Read again as the tab is opened, or in the answer to the save.
            if refused {
                d.click(Edit::Save);
                d.me.stored(Err(Refused::Changed(Box::new(stored(theirs.clone())))), &mut d.said);
            } else {
                d.me.read(Ok(stored(theirs.clone())), &mut d.said);
            }
            assert_eq!(d.said, "Not saved: instructions changed meanwhile. That is shown now: put yours in again");
            assert_eq!(d.me.text(), "Never go into the nursery.");
            assert_eq!(d.click(Edit::Save), None, "the click before does not count any more");
            assert_eq!(d.said, "From the next session: new thinking. Save again to do it");
            assert_eq!(d.click(Edit::Save), Some(Profile { effort: Some(Effort::Low), ..theirs.clone() }));
        }
    }

    #[test]
    fn what_is_typed_after_somebody_elses_change_goes_to_its_end() {
        let theirs = Profile { instructions: format!("{} Never go into the nursery.", rover().instructions), ..rover() };
        for (typed, refused) in [("", false), (" Sing.", false), (" Sing.", true)] {
            let mut d = Desk::new();
            d.types(typed);
            if refused {
                d.saves();
                d.me.stored(Err(Refused::Changed(Box::new(stored(theirs.clone())))), &mut d.said);
            } else {
                d.me.read(Ok(stored(theirs.clone())), &mut d.said);
            }
            d.types(" Sing.");
            assert_eq!(d.me.text(), format!("{} Sing.", theirs.instructions));
        }
        // A text that nobody changed keeps the place.
        let mut d = Desk::new();
        d.point(0, 2);
        d.me.read(Ok(stored(Profile { name: "Pip".into(), ..rover() })), &mut d.said);
        d.types(" very");
        assert!(d.me.text().starts_with("Be very kind"));
    }

    #[test]
    fn a_new_name_takes_the_place_of_the_one_before() {
        let named = |name: &str| Profile { name: name.into(), ..rover() };
        for clicks in [false, true] {
            // It took one already in this session.
            let mut d = Desk::new();
            d.click(Edit::Name);
            d.types("Re");
            d.types("x");
            let saved = d.saves();
            assert_eq!(saved.name, "Rex");
            d.me.stored(Ok(stored(saved)), &mut d.said);
            d.me.read(Ok(stored(named("Rex"))), &mut d.said);
            if clicks {
                d.click(Edit::Name);
                d.click(Edit::Think(Effort::High));
                d.click(Edit::Name);
            }
            d.types("Max");
            assert_eq!(d.me.draft.name, "Max");
            // The owner gave it another one meanwhile.
            d.saves();
            d.me.stored(Err(Refused::Changed(Box::new(stored(named("Pip"))))), &mut d.said);
            assert_eq!(d.me.draft.name, "Pip");
            if clicks {
                d.click(Edit::Name);
                d.click(Edit::Think(Effort::High));
                d.click(Edit::Name);
            }
            d.types("Max");
            assert_eq!(d.me.draft.name, "Max");
        }
        // A click while it is typed starts over.
        let mut d = Desk::new();
        d.click(Edit::Name);
        d.types("Re");
        d.click(Edit::Name);
        d.types("Max");
        assert_eq!(d.me.draft.name, "Max");
    }

    #[test]
    fn its_own_save_that_was_not_answered_is_not_somebody_elses_change() {
        for refused in [false, true] {
            let mut d = Desk::new();
            d.types(" Sing.");
            let first = d.saves();
            d.me.stored(Err(Refused::Failed("no answer".into())), &mut d.said);
            d.types(" Dance.");
            // Neither was the next one, which never arrived.
            d.saves();
            d.me.stored(Err(Refused::Failed("no answer".into())), &mut d.said);
            if refused {
                d.saves();
                d.me.stored(Err(Refused::Changed(Box::new(stored(first)))), &mut d.said);
                assert_eq!(d.said, "Not saved yet. Save again");
            } else {
                d.me.read(Ok(stored(first)), &mut d.said);
            }
            assert_eq!(d.saves().instructions, "Be kind to the cat.\nHum. Sing. Dance.");
        }
    }

    #[test]
    fn a_change_from_this_sessions_view_goes_on_at_the_end_of_the_next_ones_text() {
        let mut d = Desk::new();
        let longer = Profile { instructions: format!("{} Never go into the nursery.", rover().instructions), ..rover() };
        d.me.read(Ok(stored(longer.clone())), &mut d.said);
        d.click(Edit::Show(View::Now));
        d.click(Edit::Think(Effort::Low));
        d.types(" Sing.");
        assert_eq!(d.me.text(), format!("{} Sing.", longer.instructions));
        // What it cannot save any more, it can still put away.
        d.me.read(Ok(Stored { allowed: false, ..stored(longer.clone()) }), &mut d.said);
        d.click(Edit::UndoAll);
        assert_eq!((d.me.text(), d.me.unsaved()), (longer.instructions.as_str(), false));
    }

    #[test]
    fn an_emptied_text_stays_empty_while_what_is_saved_is_read() {
        let mut d = Desk::new();
        d.click(Edit::Read(Part::Behavior));
        d.takes_back("Answer people.".len());
        d.me.read(Ok(stored(rover())), &mut d.said);
        d.types("Sing.");
        assert_eq!(d.me.text(), "Sing.");
    }

    #[test]
    fn a_button_of_the_next_session_can_be_clicked_while_this_one_is_shown() {
        for edit in [Edit::Name, Edit::Think(Effort::Low), Edit::Save, Edit::BuiltIn, Edit::UndoAll] {
            let mut d = Desk::new();
            d.click(Edit::DeleteLine);
            d.click(Edit::DeleteLine);
            d.types("\u{1f989}\u{1f989}");
            d.click(Edit::Show(View::Now));
            // The button for the built-in text is not drawn there.
            d.me.edit(edit, &mut d.said);
            d.draw();
            d.types("x");
            d.takes_back(2);
            d.click(Edit::DeleteLine);
            d.draw();
        }
    }

    #[test]
    fn a_name_can_be_clicked_before_what_is_saved_is_known() {
        let running = Running::default();
        let mut d = Desk { me: Me::new(AREA, running), said: String::new() };
        d.click(Edit::Name);
        assert_eq!(d.said, NOT_READ);
        d.me.read(Ok(stored(Profile { name: "Droid".into(), ..Profile::default() })), &mut d.said);
        assert_eq!(d.said, "");
        d.types("Rover");
        assert_eq!(d.saves(), Profile { name: "Rover".into(), ..Profile::default() });
        // Or it is clicked once more, for the first click was refused.
        d = Desk { me: Me::new(AREA, Running::default()), said: String::new() };
        d.click(Edit::Name);
        d.me.read(Ok(stored(Profile { name: "Droid".into(), ..Profile::default() })), &mut d.said);
        d.click(Edit::Name);
        d.types("Rover");
        assert_eq!(d.me.draft.name, "Rover");
        // On the desktop there may be no name at all.
        d = Desk { me: Me::new(AREA, Running::default()), said: String::new() };
        d.me.read(Ok(stored(Profile::default())), &mut d.said);
        d.types("Hum.");
        assert_eq!(d.saves().instructions, "Hum.");
    }

    #[test]
    fn nothing_is_changed_that_must_not_be() {
        let mut d = Desk::new();
        d.click(Edit::Read(Part::Device));
        d.types("x");
        assert_eq!((d.said.as_str(), d.me.text()), ("Only your owner changes this text", "Two wheels."));
        d.click(Edit::Read(Part::Instructions));
        d.click(Edit::Show(View::Now));
        for change in ["type", "delete"] {
            if change == "type" {
                d.types("x");
            } else {
                d.click(Edit::DeleteLine);
            }
            assert!(d.said.starts_with("This session keeps"), "{}", d.said);
        }
        let mut closed = stored(rover());
        closed.allowed = false;
        for (known, why) in [(None, NOT_READ), (Some(closed), NOT_ALLOWED)] {
            d = Desk::new();
            d.me.saved = known;
            d.types("x");
            assert_eq!(d.said, why);
            for edit in [Edit::Name, Edit::Think(Effort::Low), Edit::Save, Edit::DeleteLine] {
                assert_eq!(d.click(edit), None);
                assert_eq!(d.said, why, "{edit:?}");
            }
            assert_eq!(d.me.draft, rover());
        }
    }

    #[test]
    fn texts_and_the_name_end_at_their_limits() {
        let mut d = Desk::new();
        d.click(Edit::Name);
        d.types(&"\u{e9}".repeat(80));
        assert_eq!((d.me.draft.name.chars().count(), d.said.as_str()), (NAME_MAX, "Full: at most 64 letters"));
        d.click(Edit::UndoAll);
        d.click(Edit::Name);
        d.takes_back(1);
        assert_eq!(d.click(Edit::Save), None);
        assert_eq!(d.said, "A name is needed");
        for (part, most) in [(Part::Instructions, INSTRUCTIONS_MAX), (Part::Behavior, BEHAVIOR_MAX)] {
            d.click(Edit::Read(part));
            d.types(&"\u{e9}t\u{e9} ".repeat(3000));
            assert_eq!(d.me.text().chars().count(), most);
            assert_eq!(d.said, format!("Full: at most {most} letters"));
        }
    }

    #[test]
    fn a_long_text_is_turned_and_shown_where_it_is_typed() {
        let mut d = Desk::new();
        d.types(&"\nnext".repeat(60));
        let (lines, fit) = d.me.lines();
        assert_eq!((lines.len(), d.me.top), (62, 62 - fit));
        d.click(Edit::Back);
        assert_eq!(d.me.top, 62 - 2 * fit);
        d.point(0, 0);
        d.types("here ");
        assert_eq!(d.me.top, 62 - 2 * fit);
        assert_eq!(d.me.text().lines().nth(62 - 2 * fit), Some("here next"));
        for _ in 0..9 {
            d.click(Edit::Forth);
        }
        assert_eq!(d.me.top, 61);
        d.draw();
    }

    #[test]
    fn lines_break_after_a_space_and_lose_no_letter() {
        assert_eq!(wrap("", 5), [(0, 0)]);
        assert_eq!(wrap("one two\n\nthreefour", 5), [(0, 4), (4, 7), (8, 8), (9, 14), (14, 18)]);
        assert_eq!(wrap("\u{e9}\u{e9}\u{e9}", 2), [(0, 4), (4, 6)]);
        let mut d = Desk::new();
        d.click(Edit::UndoAll);
        d.types(&" word".repeat(30));
        // The end of a line that goes on is the beginning of the next, so it is not where the caret goes.
        d.point(1, 51);
        assert_eq!(line_of(&d.me.lines().0, d.me.caret), 1);
    }

    #[test]
    fn buttons_lie_apart_from_each_other_and_from_the_text() {
        let mut d = Desk::new();
        d.click(Edit::Read(Part::Behavior));
        let hits = d.draw();
        assert_eq!(hits.len(), 16);
        for (i, ((x, y, w, h), _)) in hits.iter().enumerate() {
            for corner in [(*x, *y), (x + w - 1, y + h - 1)] {
                assert!(contains(AREA, corner) && !contains(d.me.page(), corner));
                assert_eq!(hits.iter().position(|(r, _)| contains(*r, corner)), Some(i));
            }
        }
    }

    #[test]
    fn a_model_is_told_its_name_and_its_instructions() {
        assert_eq!(rover().told(), "\n\nYour name is Rover.\n\nThe owner's standing instructions:\nBe kind to the cat.\nHum.");
        assert_eq!(Profile::default().told(), "");
        let kept: Profile = serde_json::from_str(r#"{"name":"Rex","effort":"XHIGH"}"#).unwrap();
        assert_eq!(kept, Profile { name: "Rex".into(), effort: Some(Effort::Xhigh), ..Profile::default() });
    }
}
