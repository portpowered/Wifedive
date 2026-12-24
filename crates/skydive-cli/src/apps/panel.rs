//! Controls and hit regions are emitted together for the local and remote views.
mod console;
mod notes;
use super::{Action, Device, Failure, H, Memory, Point, Tab, W, io_failure};
use console::{Control, Studio};
use notes::{Edit, Editor};
use skydive::Key;
use skydive_roborock::font;
use std::io;
use std::time::{Duration, Instant};
type Color = [u8; 4];
type Rect = (u32, u32, u32, u32);
const BG: Color = [16, 23, 32, 255];
const CARD: Color = [34, 46, 60, 255];
const WHITE: Color = [235, 242, 245, 255];
const MUTED: Color = [151, 176, 194, 255];
const MINT: Color = [114, 235, 191, 255];
const RED: Color = [255, 122, 114, 255];
pub(super) const NOTES: [&str; 13] = ["C4", "C#4", "D4", "D#4", "E4", "F4", "F#4", "G4", "G#4", "A4", "A#4", "B4", "C5"];
const PIANO_KEYS: &str = "awsedftgyhujk";
const LIGHTS: [&str; 6] = ["On", "Off", "25%", "50%", "75%", "100%"];
const IMAGE: (u32, u32) = (240, 160);
fn contains((x, y, w, h): Rect, (a, b): Point) -> bool {
    a >= x && a < x.saturating_add(w) && b >= y && b < y.saturating_add(h)
}

#[derive(Clone, Copy, PartialEq)]
enum Command {
    Tab(Tab),
    Snap,
    Record,
    Drive(usize),
    Ring(Control),
    Light(usize),
    Note(usize),
    Count(i64),
    Prev,
    Next,
    Notes(Edit),
}
pub struct Panel {
    pub memory: Memory,
    pub head: super::ring::Head,
    pub tab: Tab,
    pub device: Device,
    pub pixels: Vec<u8>,
    pub moves: u64,
    pub pictures: u64,
    tabs: Vec<Tab>,
    hits: Vec<(Rect, Command)>,
    pointer: Point,
    cursors: [Point; 2],
    owner: Option<bool>,
    arrow: Option<(Key, bool)>,
    pub agent_status: &'static str,
    drag: Option<Drag>,
    editor: Editor,
    voices: Voices,
    studio: Studio,
    light: Option<usize>,
    pub message: String,
    last_frame: Option<Instant>,
}
enum Drag {
    Pin(usize, Point),
    Ink,
}

impl Panel {
    pub fn new(memory: Memory, device: Device, tab: Tab) -> Self {
        let mut tabs = vec![Tab::Piano, Tab::Clicker, Tab::Notes];
        if !tabs.contains(&tab) {
            tabs.insert(0, tab);
        }
        Self {
            memory,
            head: super::ring::Head::simulation(),
            device,
            tab,
            tabs,
            pixels: vec![0; (W * H * 4) as usize],
            hits: vec![],
            pointer: (0, 0),
            cursors: [(0, 0); 2],
            owner: None,
            arrow: None,
            agent_status: "",
            drag: None,
            editor: Editor::default(),
            voices: Voices::default(),
            studio: Studio::default(),
            light: None,
            moves: 0,
            pictures: 0,
            last_frame: None,
            message: String::new(),
        }
    }
    fn rect(&mut self, (x, y, w, h): Rect, c: Color) {
        let right = W.min(x.saturating_add(w));
        if x >= right {
            return;
        }
        for row in y..H.min(y.saturating_add(h)) {
            let span = &mut self.pixels[((row * W + x) * 4) as usize..((row * W + right) * 4) as usize];
            for p in span.as_chunks_mut::<4>().0 {
                p.copy_from_slice(&c);
            }
        }
    }
    fn text(&mut self, x: u32, y: u32, scale: u32, color: Color, text: &str) {
        font::draw_text(&mut self.pixels, W, x, y, scale, color, text);
    }
    fn button(&mut self, r: Rect, label: &str, cmd: Command, active: bool) {
        self.hits.push((r, cmd));
        let (x, y, w, h) = r;
        let accent = if matches!(cmd, Command::Record | Command::Notes(Edit::Clear | Edit::DeletePage)) { RED } else { MINT };
        self.rect(r, if active { accent } else { CARD });
        self.text(x + w.saturating_sub(font::text_width(label, 2)) / 2, y + (h - 14) / 2, 2, if active { BG } else { WHITE }, label);
    }
    pub fn draw(&mut self) {
        #[cfg(all(target_os = "macos", not(test)))]
        self.voices.reap();
        self.hits.clear();
        let frame = self.observe();
        self.rect((0, 0, W, H), BG);
        self.text(24, 24, 3, MINT, "Wifedive");
        self.text(208, 28, 2, MUTED, self.tab.label());
        if matches!(self.device, Device::Sim(_) | Device::TestHead(_)) || (self.tab == Tab::Lights && matches!(self.device, Device::Local))
        {
            self.text(410, 28, 2, RED, "SIMULATION");
        } else if matches!(self.device, Device::Ring(_) | Device::Robot(_)) {
            self.text(410, 28, 2, RED, if self.memory.voice.is_some() { "CAM + VOICE REC" } else { "CAM + AUDIO" });
        }
        let recording = self.memory.clip.is_some();
        self.button((620, 14, 144, 44), "Save image", Command::Snap, false);
        self.button((776, 14, 160, 44), if recording { "Stop rec" } else { "Record" }, Command::Record, recording);
        match self.tab {
            Tab::Notes => self.notes(),
            Tab::RingCamera => {
                self.video(frame.as_ref(), (0, 62, 624, 331));
                self.console();
            }
            Tab::Roborock => self.camera(frame.as_ref()),
            Tab::Piano => self.piano(),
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
        if self.tab == Tab::RingCamera && !self.agent_status.is_empty() {
            self.text(410, 48, 1, MINT, self.agent_status);
        }
        let hint = if self.tab == Tab::RingCamera && self.message.is_empty() {
            "Tap to step. Hold a direction or arrow key to pan. Release to stop."
        } else {
            &self.message
        };
        if self.tab == Tab::Notes {
            self.notes_toolbar();
        } else {
            font::draw_text(&mut self.pixels, W, 24, 548, 2, MUTED, hint);
        }
        let width = (W - 40) / small(self.tabs.len());
        for i in 0..self.tabs.len() {
            let tab = self.tabs[i];
            self.button((24 + small(i) * width, 582, width - 8, 46), tab.label(), Command::Tab(tab), tab == self.tab);
        }
    }
    pub fn snapshot(&mut self, tab: Tab) -> Result<(), Failure> {
        let active = self.tab;
        if active == tab {
            return self.memory.snap(&self.pixels).map_err(io_failure);
        }
        self.tab = tab;
        self.draw();
        self.memory.snap(&self.pixels).map_err(io_failure)?;
        self.tab = active;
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
            blit(&mut self.pixels, (x + (width - w) / 2, y + (height - h) / 2, w, h), &frame.rgba, frame.width, frame.height);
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
    fn piano(&mut self) {
        self.piano_controls();
        self.text(65, 130, 2, MUTED, "Play with the mouse or A W S E D F T G Y H U J K");
        for (i, n) in [0, 2, 4, 5, 7, 9, 11, 12].into_iter().enumerate() {
            self.piano_key(n, (64 + 104 * small(i), 170, 100, 310), WHITE, BG);
        }
        for (i, n) in [(1, 1), (2, 3), (4, 6), (5, 8), (6, 10)] {
            self.piano_key(n, (32 + 104 * i, 170, 60, 175), CARD, WHITE);
        }
    }
    fn piano_key(&mut self, n: usize, r: Rect, bg: Color, fg: Color) {
        self.hits.push((r, Command::Note(n)));
        self.rect(r, if self.voices.tone.is_some_and(|(id, t)| id == n && t.elapsed() < Duration::from_millis(450)) { MINT } else { bg });
        self.text(r.0 + (r.2 - font::text_width(NOTES[n], 2)) / 2, r.1 + r.3 - 36, 2, fg, NOTES[n]);
    }
    fn notes(&mut self) {
        self.rect((24, 80, 912, 386), [25, 37, 47, 255]);
        for y in (96..460).step_by(24) {
            for x in (40..926).step_by(24) {
                self.rect((x, y, 2, 2), [47, 64, 77, 255]);
            }
        }
        for (i, label) in self.memory.board.page.text.lines().take(20).enumerate() {
            font::draw_text(&mut self.pixels, W, 40, 92 + small(i) * 18, 2, WHITE, label);
        }
        for &(id, (x, y)) in &self.memory.board.page.pins {
            if let Some(image) = self.memory.thumbnails.get(&id) {
                blit(&mut self.pixels, (x, y, IMAGE.0, IMAGE.1), image, W, H);
            }
        }
        for stroke in &self.memory.board.page.lines {
            let mut prev = None;
            for &(x, y) in stroke {
                let (a, b) = prev.unwrap_or((x, y));
                let steps = x.abs_diff(a).max(y.abs_diff(b)).clamp(1, W);
                for t in 0..=steps {
                    let fx = (x.min(W) * t + a.min(W) * (steps - t)) / steps;
                    let fy = (y.min(H) * t + b.min(H) * (steps - t)) / steps;
                    if fx < W - 1 && fy < H {
                        let off = ((fy * W + fx) * 4) as usize;
                        self.pixels[off..off + 8].copy_from_slice(&[114, 235, 191, 255, 114, 235, 191, 255]);
                    }
                }
                prev = Some((x, y));
            }
        }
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
        if self.tab == Tab::RingCamera && self.arrow_action(&action, local) {
            return Ok(());
        }
        if self.tab == Tab::Piano {
            if local && matches!(action, Action::Text(_)) {
                return Ok(());
            }
            if let Action::Key(k) | Action::Release(k) = action
                && let Some(n) = char::from_u32(u32::from(k.vk())).and_then(|c| PIANO_KEYS.find(c.to_ascii_lowercase()))
            {
                if matches!(action, Action::Release(_)) {
                    self.key_up(n);
                } else if let Err(e) = self.key(n, true) {
                    self.message = e.0.message;
                }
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
            self.drag = None;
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
                self.keys_up();
                self.release(true);
                self.voices.stop();
                self.drag = None;
                self.editor.confirm = None;
                self.studio.cancel_confirm();
            }
            Action::Button(true) => {
                if let Some(&(_, command)) = self.hits.iter().rev().find(|(r, _)| contains(*r, self.pointer)) {
                    self.command(command)?;
                    self.draw();
                } else if self.tab == Tab::Notes && contains((24, 80, 912, 386), self.pointer) {
                    self.touch_page()?;
                }
            }
            Action::Button(false) => {
                self.release(false);
                if let Some(n) = self.studio.mouse_note.take() {
                    self.key_up(n);
                }
                if self.drag.take().is_some() {
                    self.moves += 1;
                    self.memory.save().map_err(io_failure)?;
                }
            }
            Action::Pointer(p) => {
                self.pointer = p;
                self.leave_button(p);
                match self.drag {
                    Some(Drag::Pin(i, (dx, dy))) => {
                        if let Some(pin) = self.memory.board.page.pins.get_mut(i) {
                            pin.1 = (p.0.saturating_sub(dx).clamp(24, 696), p.1.saturating_sub(dy).clamp(80, 306));
                        }
                    }
                    Some(Drag::Ink) => {
                        if let Some(line) = self.memory.board.page.lines.last_mut() {
                            line.push((p.0.clamp(24, 934), p.1.clamp(80, 465)));
                        }
                    }
                    None => {}
                }
            }
            Action::Key(Key::TAB) => {
                let i = self.tabs.iter().position(|t| *t == self.tab).unwrap_or_default();
                self.command(Command::Tab(self.tabs[(i + 1) % self.tabs.len()]))?;
                self.draw();
            }
            Action::Key(Key::BACKSPACE) if self.tab == Tab::RingCamera => {
                self.studio.backspace();
            }
            Action::Key(Key::BACKSPACE) if self.tab == Tab::Notes => {
                self.editor.typing(&self.memory.board.page);
                self.memory.board.page.text.pop();
                self.moves += 1;
                self.memory.save().map_err(io_failure)?;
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
        if self.tab == Tab::Notes {
            self.moves += 1;
            self.write_notes(t)?;
            self.memory.save().map_err(io_failure)?;
        } else if self.tab == Tab::RingCamera {
            self.enter(t);
        } else if self.tab == Tab::Piano {
            for c in t.chars().take(24) {
                if let Some(n) = PIANO_KEYS.find(c.to_ascii_lowercase())
                    && let Err(e) = self.key(n, false)
                {
                    self.message = e.0.message;
                }
            }
        }
        Ok(())
    }
    fn command(&mut self, cmd: Command) -> Result<(), Failure> {
        self.moves += 1;
        self.message.clear();
        if !matches!(cmd, Command::Notes(_)) {
            self.editor.confirm = None;
        }
        if !matches!(cmd, Command::Ring(_)) {
            self.studio.cancel_confirm();
        }
        let m = &mut self.memory;
        match cmd {
            Command::Tab(tab) => {
                self.keys_up();
                self.drag = None;
                if self.tab != tab {
                    self.release(true);
                    self.head.stop();
                    self.voices.stop();
                    self.tab = tab;
                }
                return Ok(());
            }
            Command::Snap => {
                m.snap(&self.pixels).map_err(io_failure)?;
                self.message = format!("Image {} saved. Open Notes to insert it.", m.board.pictures.len());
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
            Command::Drive(i) if self.tab == Tab::RingCamera => {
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
            Command::Note(n) => {
                self.studio.mouse_note = Some(n);
                if let Err(e) = self.key(n, true) {
                    self.message = e.0.message;
                }
                return Ok(());
            }
            Command::Prev => {
                m.selected = m.selected.saturating_sub(1);
                m.load_images().map_err(io_failure)?;
            }
            Command::Next => {
                m.selected = (m.selected + 1).min(m.board.pictures.len().saturating_sub(1));
                m.load_images().map_err(io_failure)?;
            }
            Command::Notes(edit) => return self.edit_page(edit),
        }
        m.save().map_err(io_failure)
    }
}

fn small(i: usize) -> u32 {
    u32::try_from(i).unwrap_or_default()
}

fn blit(out: &mut [u8], (x, y, w, h): Rect, source: &[u8], sw: u32, sh: u32) {
    for j in 0..h.min(H.saturating_sub(y)) {
        for i in 0..w.min(W.saturating_sub(x)) {
            let dst = (((y + j) * W + x + i) * 4) as usize;
            let src = ((j * sh / h * sw + i * sw / w) * 4) as usize;
            out[dst..dst + 4].copy_from_slice(&source[src..src + 4]);
        }
    }
}

// A chord has at most eight simultaneous voices. Reap the players on shutdown.
#[derive(Default)]
struct Voices {
    tone: Option<(usize, Instant)>,
    #[cfg(all(target_os = "macos", not(test)))]
    players: Vec<(String, std::process::Child, Instant, bool)>,
}

impl Voices {
    #[cfg(all(target_os = "macos", not(test)))]
    fn reap(&mut self) {
        self.players.retain_mut(|(_, c, start, released)| {
            if *released && start.elapsed() >= Duration::from_millis(140) {
                let _ = c.kill();
                let _ = c.wait();
                false
            } else {
                matches!(c.try_wait(), Ok(None))
            }
        });
    }
    fn stop(&mut self) {
        self.tone = None;
        #[cfg(all(target_os = "macos", not(test)))]
        for (_, mut player, _, _) in self.players.drain(..) {
            let _ = player.kill();
            let _ = player.wait();
        }
    }
    #[cfg_attr(any(not(target_os = "macos"), test), allow(clippy::unused_self))]
    fn local(&mut self, samples: &[i16], memory: &Memory, name: &str) -> io::Result<()> {
        let path = memory.dir.join(format!("{name}.wav"));
        super::memory::write(&path, &skydive_roborock::portos::wav(samples))?;
        #[cfg(all(target_os = "macos", not(test)))]
        {
            self.reap();
            if self.players.len() < 8 {
                self.players.push((
                    name.to_owned(),
                    std::process::Command::new("/usr/bin/afplay").arg(path).spawn()?,
                    Instant::now(),
                    false,
                ));
            }
        }
        Ok(())
    }
}

#[cfg(all(target_os = "macos", not(test)))]
impl Drop for Voices {
    fn drop(&mut self) {
        self.stop();
    }
}
