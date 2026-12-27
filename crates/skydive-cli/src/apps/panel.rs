//! Controls and hit regions are emitted together for the local and remote views.
mod console;
mod midi;
use super::{Action, Device, Failure, H, Memory, Point, Tab, W, io_failure};
use console::{Control, Studio};
use droid_apps::Input;
use droid_apps::canvas::{BG, CARD, Canvas, Color, MINT, MUTED, RED, Rect, WHITE, contains};
use droid_apps::me::{self, Me, Refused, Stored};
use droid_apps::notes::{Edit, Layout, Notes};
use droid_apps::tabs::Tabs;
use midi::{Music, Players};
use skydive::Key;
use skydive_roborock::font;
use std::sync::Arc;
use std::time::{Duration, Instant};
/// Why the music ends when the speaker of the camera fails.
pub const BROKE_OFF: &str = "the camera's speaker broke off";
const LIGHTS: [&str; 6] = ["On", "Off", "25%", "50%", "75%", "100%"];
#[derive(Clone, Copy, PartialEq)]
enum Command {
    Tab(Tab),
    Snap,
    Record,
    Drive(usize),
    Ring(Control),
    Light(usize),
    Midi,
    Count(i64),
    Notes(Edit),
    Me(me::Edit),
}
pub struct Panel {
    pub memory: Memory,
    pub head: super::ring::Head,
    pub tabs: Tabs<Tab>,
    pub device: Device,
    pub pixels: Vec<u8>,
    pub moves: u64,
    pub pictures: u64,
    hits: Vec<(Rect, Command)>,
    pointer: Point,
    cursors: [Point; 2],
    owner: Option<bool>,
    arrow: Option<(Key, bool)>,
    pub agent_status: &'static str,
    notes: Notes,
    me: Me,
    music: Music,
    /// What sounds on this computer.
    players: Arc<Players>,
    studio: Studio,
    light: Option<usize>,
    pub message: String,
    last_frame: Option<Instant>,
}
const NOTES_LAYOUT: Layout = Layout {
    page: (24, 80, 912, 386),
    tools: (24, 480),
    pictures: (458, 480),
    pages: (24, 531),
    hint: ((542, 542), 394),
    no_pictures: "Use Save image in any tab",
};

/// Where the page of the Me tab is.
const ME: Rect = (24, 76, 912, 496);

/// What the Me tab shows as saved. Nobody else changes it, and every save is allowed.
fn stored(memory: &Memory) -> Stored {
    Stored { profile: memory.profile.clone(), allowed: true, left: None }
}

impl Panel {
    pub fn new(memory: Memory, device: Device, tab: Tab) -> Self {
        let mut me = Me::new(ME, memory.running.clone());
        me.read(Ok(stored(&memory)), &mut String::new());
        let players = Arc::new(Players::default());
        let mut panel = Self {
            music: Music::new(&memory, Arc::clone(&players)),
            players,
            memory,
            head: super::ring::Head::simulation(),
            device,
            tabs: Tabs::new(vec![Tab::Midi, Tab::Clicker, Tab::Notes, Tab::Me], tab),
            pixels: vec![0; (W * H * 4) as usize],
            hits: vec![],
            pointer: (0, 0),
            cursors: [(0, 0); 2],
            owner: None,
            arrow: None,
            agent_status: "",
            notes: Notes::new(NOTES_LAYOUT),
            me,
            studio: Studio::default(),
            light: None,
            moves: 0,
            pictures: 0,
            last_frame: None,
            message: String::new(),
        };
        if tab == Tab::Midi {
            panel.open_midi();
        }
        panel
    }
    pub fn tab(&self) -> Tab {
        self.tabs.open()
    }
    fn rect(&mut self, r: Rect, c: Color) {
        Canvas::new(&mut self.pixels, W).fill(r, c);
    }
    fn text(&mut self, x: u32, y: u32, scale: u32, color: Color, text: &str) {
        font::draw_text(&mut self.pixels, W, x, y, scale, color, text);
    }
    fn button(&mut self, r: Rect, label: &str, cmd: Command, active: bool) {
        self.hits.push((r, cmd));
        let accent = if cmd == Command::Record { RED } else { MINT };
        Canvas::new(&mut self.pixels, W).button(r, label, active.then_some(accent));
    }
    pub fn draw(&mut self) {
        self.players.reap();
        self.hits.clear();
        let frame = self.observe();
        self.rect((0, 0, W, H), BG);
        self.text(24, 24, 3, MINT, "Wifedive");
        self.text(208, 28, 2, MUTED, self.tab().label());
        if matches!(self.device, Device::Sim(_) | Device::TestHead(_))
            || (self.tab() == Tab::Lights && matches!(self.device, Device::Local))
        {
            self.text(410, 28, 2, RED, "SIMULATION");
        } else if matches!(self.device, Device::Ring(_) | Device::Robot(_)) {
            self.text(410, 28, 2, RED, if self.memory.voice.is_some() { "CAM + VOICE REC" } else { "CAM + AUDIO" });
        }
        let recording = self.memory.clip.is_some();
        self.button((620, 14, 144, 44), "Save image", Command::Snap, false);
        self.button((776, 14, 160, 44), if recording { "Stop rec" } else { "Record" }, Command::Record, recording);
        match self.tab() {
            Tab::Notes => self.draw_notes(),
            Tab::Me => {
                let buttons = self.me.draw(&mut Canvas::new(&mut self.pixels, W), &self.message);
                self.hits.extend(buttons.into_iter().map(|(r, edit)| (r, Command::Me(edit))));
            }
            Tab::RingCamera => {
                self.video(frame.as_ref(), (0, 62, 624, 331));
                self.console();
            }
            Tab::Roborock => self.camera(frame.as_ref()),
            Tab::Midi => self.draw_midi(),
            Tab::Lights => {
                self.text(86, 190, 3, WHITE, "Power and brightness");
                for (i, label) in LIGHTS.iter().enumerate() {
                    self.button((86 + small(i) * 132, 270, 120, 80), label, Command::Light(i), self.light == Some(i));
                }
            }
            Tab::Clicker => {
                let number = self.memory.board.count.to_string();
                self.text(W.saturating_sub(font::text_width(&number, 10)) / 2, 160, 10, MINT, &number);
                self.button((180, 310, 155, 88), "-1", Command::Count(-1), false);
                self.button((350, 310, 260, 88), "+1", Command::Count(1), true);
                self.button((625, 310, 155, 88), "Reset", Command::Count(0), false);
            }
        }
        if self.tab() == Tab::RingCamera && !self.agent_status.is_empty() {
            self.text(410, 48, 1, MINT, self.agent_status);
        }
        let hint = if self.tab() == Tab::RingCamera && self.message.is_empty() {
            "Tap to step. Hold a direction or arrow key to pan. Release to stop."
        } else {
            &self.message
        };
        if !matches!(self.tab(), Tab::Midi | Tab::Notes | Tab::Me) {
            font::draw_text(&mut self.pixels, W, 24, 548, 2, MUTED, hint);
        }
        let bar = self.tabs.draw(&mut Canvas::new(&mut self.pixels, W), (24, 582, W - 48, 46), Tab::label);
        self.hits.extend(bar.into_iter().map(|(r, tab)| (r, Command::Tab(tab))));
    }
    pub fn snapshot(&mut self, tab: Tab) -> Result<(), Failure> {
        let active = self.tab();
        if active == tab {
            return self.memory.snap(&self.pixels).map_err(io_failure);
        }
        self.tabs.switch(tab);
        self.draw();
        self.memory.snap(&self.pixels).map_err(io_failure)?;
        self.tabs.switch(active);
        self.draw();
        Ok(())
    }
    pub fn lost_video(&self, elapsed: Duration) -> bool {
        matches!(self.device, Device::Ring(_) | Device::Robot(_))
            && self.last_frame.map_or(elapsed, |t| t.elapsed()) > Duration::from_secs(20)
    }
    fn observe(&mut self) -> Option<skydive_roborock::CameraFrame> {
        let f = self.device.frame().filter(skydive_roborock::CameraFrame::is_complete)?;
        if self.last_frame != Some(f.captured) {
            self.pictures += 1;
            self.last_frame = Some(f.captured);
        }
        Some(f)
    }
    fn video(&mut self, frame: Option<&skydive_roborock::CameraFrame>, r: Rect) {
        let (x, y, width, height) = r;
        self.rect(r, [0, 0, 0, 255]);
        if let Some(frame) = frame {
            let w = width.min(height * frame.width / frame.height);
            let h = w * frame.height / frame.width;
            let at = (x + (width - w) / 2, y + (height - h) / 2, w, h);
            Canvas::new(&mut self.pixels, W).picture(at, &frame.rgba, (frame.width, frame.height));
            if frame.captured.elapsed() > Duration::from_secs(2) {
                self.text(44, 94, 3, RED, "STALE");
            }
        } else {
            self.text(135, 220, 3, MUTED, "Waiting for video");
        }
    }
    fn camera(&mut self, frame: Option<&skydive_roborock::CameraFrame>) {
        self.video(frame, (24, 76, 720, 450));
        for (i, label) in ["Forward", "Back", "Left", "Right", "Stop"].into_iter().enumerate() {
            self.button((764, 100 + small(i) * 82, 172, 64), label, Command::Drive(i), label == "Stop");
        }
    }
    fn draw_notes(&mut self) {
        let mut canvas = Canvas::new(&mut self.pixels, W);
        let buttons = self.notes.draw(&mut canvas, &self.memory.board.notebook, &self.memory.album, &self.message);
        self.hits.extend(buttons.into_iter().map(|(r, edit)| (r, Command::Notes(edit))));
    }
    pub fn recover_controller(&mut self, err: &Failure) {
        self.owner = None;
        self.release(true);
        self.head.emergency();
        if err.0.code == portos_jsonrpc::error_codes::OUTCOME_UNKNOWN {
            self.head.uncertain = true;
            self.head.blocked = true;
            self.message = "Move unconfirmed. Check view, then Set origin. No retry.".into();
        } else {
            self.message = format!("Stopped: {}", err.message().chars().take(64).collect::<String>());
        }
        eprintln!("Controller: {}", self.message);
    }
    /// One turn: what sounds next, and what moves next once the panel is `ready` for that.
    pub fn turn(&mut self, ready: bool) -> Result<(), Failure> {
        self.midi_tick();
        // A turn that begins during the startup cue must not lose most of
        // its hold while the speaker drains. Keep scripted macros serialized.
        if ready || self.pictures > 0 && (self.pressed_direction().is_some() || self.head.holding()) {
            self.gesture_tick();
            self.head.tick(&mut self.device, &self.memory)?;
        }
        Ok(())
    }
    pub fn frame_age_ms(&self) -> Option<u128> {
        self.last_frame.map(|t| t.elapsed().as_millis())
    }

    fn arrow_action(&mut self, action: &Action, local: bool) -> bool {
        let (Action::Key(k) | Action::Release(k)) = *action else { return false };
        let Some(i) = [Key::ARROW_UP, Key::ARROW_DOWN, Key::ARROW_LEFT, Key::ARROW_RIGHT].iter().position(|key| *key == k) else {
            return false;
        };
        if matches!(action, Action::Release(_)) {
            if self.arrow == Some((k, local)) {
                self.release(false);
            }
        } else if self.arrow.is_none() && self.owner.is_none() {
            self.moves += 1;
            self.press(i);
            if self.pressed_direction().is_some() {
                self.arrow = Some((k, local));
                self.gesture_tick();
            }
        }
        true
    }

    #[allow(clippy::too_many_lines)]
    pub fn action(&mut self, action: Action) -> Result<(), Failure> {
        #[cfg(feature = "viewer")]
        let (local, action) = if let Action::Local(a) = action { (true, *a) } else { (false, action) };
        #[cfg(not(feature = "viewer"))]
        let local = false;
        if self.tab() == Tab::RingCamera && self.arrow_action(&action, local) {
            return Ok(());
        }
        if !matches!(action, Action::Pointer(_)) {
            self.acted();
        }
        if self.tab() == Tab::Midi {
            if local && matches!(action, Action::Text(_)) {
                return Ok(());
            }
            if let Action::Key(k) | Action::Release(k) = action
                && let Some(letter) = char::from_u32(u32::from(k.vk())).filter(char::is_ascii_uppercase)
            {
                self.midi(Input::Key(letter, matches!(action, Action::Key(_))));
                return Ok(());
            }
        } else if local && matches!(action, Action::Key(_)) {
            return Ok(());
        }
        let cursor = &mut self.cursors[usize::from(local)];
        if let Action::Pointer(p) = action {
            *cursor = p;
        }
        if matches!(action, Action::Button(true))
            && self.hits.iter().any(|(r, c)| *c == Command::Ring(Control::Stop) && contains(*r, *cursor))
        {
            self.owner = None;
            self.notes.pointer_up();
            self.command(Command::Ring(Control::Stop))?;
            self.draw();
            return Ok(());
        }
        if self.arrow.is_some() && matches!(action, Action::Pointer(_) | Action::Button(_)) {
            return Ok(());
        }
        if matches!(action, Action::Pointer(_) | Action::Button(_)) && self.owner.is_some_and(|owner| owner != local) {
            return Ok(());
        }
        if let Action::Button(down) = action {
            if down && self.owner.is_some() {
                return Ok(());
            }
            self.pointer = *cursor;
            self.owner = down.then_some(local);
        }
        if matches!(action, Action::Cancel) {
            self.owner = None;
        }
        match action {
            #[cfg(feature = "viewer")]
            Action::Local(_) => {}
            Action::Release(_) => {}
            Action::Cancel => {
                self.stop_music("the input was interrupted");
                self.release(true);
                self.players.stop();
                self.notes.pointer_up();
                self.notes.cancel_confirm();
                self.me.cancel_confirm();
                self.studio.cancel_confirm();
            }
            Action::Button(true) => {
                if let Some(&(_, command)) = self.hits.iter().rev().find(|(r, _)| contains(*r, self.pointer)) {
                    self.command(command)?;
                    self.draw();
                } else if self.tab() == Tab::Me {
                    self.moves += u64::from(self.me.pointer_down(self.pointer));
                } else if self.tab() == Tab::Notes {
                    let m = &mut self.memory;
                    let changed = self.notes.pointer_down(self.pointer, &mut m.board.notebook, &mut m.album, &mut self.message);
                    if changed.map_err(io_failure)? {
                        self.moves += 1;
                        m.save().map_err(io_failure)?;
                    }
                }
            }
            Action::Button(false) => {
                self.release(false);
                self.midi(Input::Up);
                if self.notes.pointer_up() {
                    self.moves += 1;
                    self.memory.save().map_err(io_failure)?;
                }
            }
            Action::Pointer(p) => {
                self.pointer = p;
                self.leave_button(p);
                self.notes.pointer_move(p, &mut self.memory.board.notebook, &self.memory.album);
            }
            Action::Key(Key::TAB) => {
                self.command(Command::Tab(self.tabs.next()))?;
                self.draw();
            }
            Action::Key(Key::BACKSPACE) if self.tab() == Tab::RingCamera => {
                self.studio.backspace();
            }
            Action::Key(Key::BACKSPACE) if self.tab() == Tab::Notes => {
                self.notes.backspace(&mut self.memory.board.notebook);
                self.moves += 1;
                self.memory.save().map_err(io_failure)?;
            }
            Action::Key(Key::BACKSPACE) if self.tab() == Tab::Me => {
                self.moves += 1;
                self.message.clear();
                self.me.backspace(&mut self.message);
            }
            Action::Key(Key::ENTER) => self.type_text("\n")?,
            Action::Key(k) => {
                // Virtual keys such as End (0x23) and arrows are not printable ASCII.
                if let Some(ch) = char::from_u32(u32::from(k.vk())).filter(|c| c.is_ascii_alphanumeric() || *c == ' ') {
                    self.type_text(&ch.to_string())?;
                }
            }
            Action::Text(t) => self.type_text(&t)?,
        }
        Ok(())
    }
    fn type_text(&mut self, t: &str) -> Result<(), Failure> {
        if self.tab() == Tab::Notes {
            self.moves += 1;
            self.message.clear();
            self.notes.write(t, &mut self.memory.board.notebook, &mut self.memory.album, &mut self.message).map_err(io_failure)?;
            self.memory.save().map_err(io_failure)?;
        } else if self.tab() == Tab::Me {
            self.moves += 1;
            self.message.clear();
            self.me.write(t, &mut self.message);
        } else if self.tab() == Tab::RingCamera {
            self.enter(t);
        } else if self.tab() == Tab::Midi {
            self.midi(Input::Text(t));
        }
        Ok(())
    }
    fn command(&mut self, cmd: Command) -> Result<(), Failure> {
        self.moves += 1;
        self.message.clear();
        if !matches!(cmd, Command::Notes(_)) {
            self.notes.cancel_confirm();
        }
        if !matches!(cmd, Command::Me(_)) {
            self.me.cancel_confirm();
        }
        if !matches!(cmd, Command::Ring(_)) {
            self.studio.cancel_confirm();
        }
        let tab = self.tab();
        let m = &mut self.memory;
        match cmd {
            Command::Tab(tab) => {
                self.midi(Input::Close);
                self.notes.pointer_up();
                if self.tab() != tab {
                    self.stop_music("another tab was opened");
                    self.release(true);
                    self.head.stop();
                    self.players.stop();
                    self.tabs.switch(tab);
                    if tab == Tab::Midi {
                        self.open_midi();
                    }
                }
                return Ok(());
            }
            Command::Snap => {
                m.snap(&self.pixels).map_err(io_failure)?;
                self.message = format!("Image {} saved. Open Notes to insert it.", m.board.notebook.pictures.len());
            }
            Command::Record => {
                m.record().map_err(io_failure)?;
                self.message = if m.clip.is_some() { "Recording" } else { "Clip saved" }.into();
            }
            Command::Count(n) => {
                m.board.count = if n == 0 { 0 } else { m.board.count.saturating_add(n) };
            }
            Command::Ring(control) => {
                self.control(control);
                return Ok(());
            }
            Command::Drive(i) if tab == Tab::RingCamera => {
                self.press(i);
                return Ok(());
            }
            Command::Drive(i) => {
                self.device.drive(i, self.moves)?;
                self.message = "Command accepted".into();
            }
            Command::Light(i) => {
                self.device.light(i)?;
                self.light = Some(i);
                self.message = format!("Requested {}", LIGHTS[i]);
            }
            Command::Midi => {
                self.midi_down(self.pointer);
                return Ok(());
            }
            Command::Me(edit) => {
                if let Some(profile) = self.me.edit(edit, &mut self.message) {
                    let answer = m.save_profile(profile).map(|()| stored(m)).map_err(|e| Refused::Failed(e.message().to_owned()));
                    self.me.stored(answer, &mut self.message);
                }
                return Ok(());
            }
            Command::Notes(edit) => {
                if !self.notes.edit(edit, &mut m.board.notebook, &mut m.album, &mut self.message).map_err(io_failure)? {
                    return Ok(());
                }
            }
        }
        m.save().map_err(io_failure)
    }
}

fn small(i: usize) -> u32 {
    u32::try_from(i).unwrap_or_default()
}
