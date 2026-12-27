use super::{Control as C, Lane, Panel, Rect, Step, book};
use crate::apps::panel::{BG, CARD, Color, Command, MINT, MUTED, RED, WHITE, small};
use droid_apps::look::{
    FIELD_FILL, GREYED_FILL, HOME_FILL, MACRO_FILL, MOVE_FILL, PRESSED_FILL, ROW_BUTTON_FILL, SOUND_FILL, STOP_FILL, Scale,
};
use droid_apps::macros::{Button as B, Field, writer::piano_bars};
use skydive_roborock::{
    Motion, Panel as Frame, PanelButton as F, font,
    macros::{Filter, PAGE_SIZE},
};
const PANEL: Scale = Scale { width: 960, height: 510 };
fn below((x, y, w, h): Rect) -> Rect {
    (x, 62 + y, w, h)
}
fn rect(button: B) -> Rect {
    below(button.rect(PANEL))
}
/// This panel has Delete where a droid's has Hold, and no strip under its macros: these buttons are wider.
fn design(r: Rect) -> Rect {
    below(PANEL.rect(r))
}
fn frame(button: F) -> Rect {
    below(Frame::new(PANEL.width, PANEL.height).button_rect(button))
}
const FILTERS: [&str; 4] = ["All", "Moves", "Sound", "Combo"];
// Resolve references for filtering without rendering PCM on the drawing thread.
fn kind(m: &crate::apps::Memory, text: &str) -> usize {
    fn classify(m: &crate::apps::Memory, text: &str, budget: &mut usize) -> usize {
        let (moves, mut flags) = text.split_once('|').map_or((text, 0), |(line, _)| (line, 2));
        for s in moves.split([',', ' ']).filter(|s| !s.is_empty()) {
            if *budget == 0 {
                break;
            }
            *budget -= 1;
            let key = s.trim_start_matches('@');
            if let Some(body) = book::lookup(m, key) {
                flags |= classify(m, body, budget);
            } else if s != "pause" && !s.starts_with(['w', 'W']) {
                flags |= 1;
            }
        }
        flags
    }
    classify(m, text, &mut 64).max(1)
}
impl Panel {
    fn cell(&mut self, r: Rect, text: &str, control: C, color: Color, lit: bool) {
        let (x, y, w, h) = r;
        self.hits.push((r, Command::Ring(control)));
        self.rect(r, if lit { PRESSED_FILL } else { [174, 182, 198, 255] });
        self.rect((x + 2, y + 2, w - 4, h - 4), if lit { PRESSED_FILL } else { color });
        let scale = if font::text_width(text, 2) + 6 > w { 1 } else { 2 };
        self.text(
            x + w.saturating_sub(font::text_width(text, scale)) / 2,
            y + (h - scale * 7) / 2,
            scale,
            if lit { BG } else { WHITE },
            text,
        );
    }
    fn field(&mut self, i: usize, r: Rect) {
        let d = &self.studio.draft;
        let on = i == d.focus;
        let (x, y, w, h) = r;
        let mut line = d.fields[i].clone();
        if line.is_empty() {
            line.push_str(["L0.3 W0.2 HOME", "droid curious 0.8", "name", "0", "100"][i]);
        }
        let ink = if d.fields[i].is_empty() { MUTED } else { WHITE };
        let max = (w as usize - 10) / 12;
        let start = line.len().saturating_sub(max - 1);
        let mut label = line[start..].to_string();
        if on {
            label.push('_');
        }
        self.hits.push((r, Command::Ring(C::Field(i))));
        self.rect(r, if on { PRESSED_FILL } else { GREYED_FILL });
        self.rect((x + 2, y + 2, w - 4, h - 4), FIELD_FILL);
        self.text(x + 6, y + (h - 14) / 2, 2, ink, &label);
    }
    pub(in crate::apps::panel) fn console(&mut self) {
        for (i, label) in ["Up", "Down", "Left", "Right"].into_iter().enumerate() {
            let r = frame(F::Move(Motion::ALL[i]));
            let lit = self.studio.press.as_ref().is_some_and(|p| p.direction == i);
            self.cell(
                r,
                label,
                C::Mode,
                if self.head.controls.iter().any(|directions| directions[i]) { MOVE_FILL } else { GREYED_FILL },
                lit,
            );
            self.hits.pop();
            self.hits.push((r, Command::Drive(i)));
        }
        let r = frame(F::Move(Motion::TurnAround));
        self.cell(r, ["Auto", "Step", "Hold"][self.studio.mode], C::Mode, ROW_BUTTON_FILL, self.studio.mode != 0);
        self.cell((798, r.1, r.2, r.3), "Set origin", C::Origin, ROW_BUTTON_FILL, false);
        self.cell(frame(F::Stop), "STOP", C::Stop, STOP_FILL, false);
        self.cell(frame(F::GoHome), "Home", C::Home, HOME_FILL, self.head.label == "home");
        self.library();
        self.cues();
        if self.studio.draft.kind == 0 {
            for (i, (f, label)) in [(Field::Move, "MOVE"), (Field::Notes, "NOTES")].into_iter().enumerate() {
                let r = rect(B::Field(f));
                self.text(4, r.1 + 8, 2, WHITE, label);
                self.field(i, r);
                self.cell(rect([B::Go, B::Play][i]), ["Go", "Play"][i], C::Run(i), [MOVE_FILL, SOUND_FILL][i], false);
            }
            for (i, x, label) in [(2, 6, "Sweep L 2s"), (3, 170, "Sweep R 2s")] {
                self.cell(
                    (x, 475, 156, 32),
                    label,
                    C::Sweep(i),
                    if self.head.controls[1][i] { MOVE_FILL } else { GREYED_FILL },
                    self.head.active() && self.head.label == crate::apps::ring::DIRECTIONS[i],
                );
            }
            self.text(338, 485, 2, MUTED, if self.studio.draft.focus == 0 { "L0.3 R1 W0.5 HOME" } else { "happy sad curious" });
            let [tilt, left] = self.head.offset;
            let status = if self.head.uncertain { "Set origin".into() } else { format!("Pan {:+.1}  Tilt {tilt:+.1} est", -left) };
            let state = if self.head.stopping() {
                "Waiting for STOP".into()
            } else if self.head.active() {
                format!("Run {}", self.head.label)
            } else {
                "Idle".to_owned()
            };
            self.text(7, 513, 2, MINT, &format!("{status}  {}", state.chars().take(20).collect::<String>()));
        } else {
            self.editor();
        }
    }
    fn library(&mut self) {
        let s = &self.studio;
        let edit = s.manage == Some(C::Edit);
        let remove = s.manage == Some(C::Remove);
        let rec = s.capture.is_some();
        let [new, edit_button, rec_button] = [960, 1066, 1172].map(|x| design((x, 214, 100, 36)));
        let (_, y, _, h) = new;
        self.cell((636, y, 80, h), if remove { "Done" } else { "Delete" }, C::Remove, STOP_FILL, remove);
        self.cell(new, "New", C::New, ROW_BUTTON_FILL, false);
        self.cell(edit_button, "Edit", C::Edit, ROW_BUTTON_FILL, edit);
        self.cell(rec_button, if rec { "Done" } else { "Rec" }, C::Record, if rec { STOP_FILL } else { ROW_BUTTON_FILL }, false);
        for (i, f) in Filter::ALL.into_iter().enumerate() {
            self.cell(rect(B::Filter(f)), FILTERS[i], C::Filter(i), ROW_BUTTON_FILL, self.studio.filter == i);
        }
        let names: Vec<_> = book::visible_names(&self.memory)
            .into_iter()
            .filter(|k| {
                self.studio.filter == 0 || book::lookup(&self.memory, k).is_some_and(|b| kind(&self.memory, b) == self.studio.filter)
            })
            .collect();
        let pages = names.len().div_ceil(PAGE_SIZE).max(1);
        self.studio.page = self.studio.page.min(pages - 1);
        self.studio.visible = names.iter().skip(self.studio.page * PAGE_SIZE).take(PAGE_SIZE).cloned().collect();
        for i in 0..PAGE_SIZE {
            let r = rect(B::Macro(i));
            let Some(name) = self.studio.visible.get(i) else {
                self.rect(r, CARD);
                continue;
            };
            let k = kind(&self.memory, book::lookup(&self.memory, name).unwrap_or_default());
            let mark = ["", "~", "♪", "+"][k];
            let pin = if book::pinned(&self.memory, name) { "*" } else { "" };
            let label = format!("{pin}{mark}{name}");
            let color = [CARD, MACRO_FILL, SOUND_FILL, HOME_FILL][k];
            let confirm = self.studio.removing.as_ref() == Some(name);
            self.cell(
                r,
                &label,
                C::Slot(i),
                if confirm { STOP_FILL } else { color },
                !remove && self.head.active() && self.head.label == *name,
            );
        }
        self.cell(design((848, 504, 80, 38)), "<", C::Page(false), ROW_BUTTON_FILL, false);
        self.cell(design((1192, 504, 80, 38)), ">", C::Page(true), ROW_BUTTON_FILL, false);
        if self.memory.board.hidden_presets.is_empty() {
            let label = format!("Macros {}/{} ({})", self.studio.page + 1, pages, names.len());
            let scale = if font::text_width(&label, 2) > 190 { 1 } else { 2 };
            self.text(795 - font::text_width(&label, scale) / 2, 425, scale, WHITE, &label);
        } else {
            self.text(706, 425, 2, WHITE, &format!("{}/{}", self.studio.page + 1, pages));
            self.cell((784, 414, 103, 31), "Restore", C::Restore, ROW_BUTTON_FILL, false);
        }
    }
    fn cues(&mut self) {
        let (ink, text) = match self.device {
            crate::apps::Device::TestHead(_) => (MUTED, "Simulated speaker"),
            _ if Lane::ready(&self.device) => (MINT, "Ring speaker ready"),
            _ => (RED, "Ring speaker unavailable"),
        };
        self.text(637, 454, 2, ink, text);
        for (i, label) in ["Init", "End"].into_iter().enumerate() {
            let y = 476 + small(i) * 33;
            let lib = &self.memory.library;
            let mute = lib.muted[i];
            let name = format!("{label} {}", lib.cue(i));
            self.cell((636, y, 168, 29), &name, C::Assign(i), CARD, self.studio.assign == Some(i));
            self.cell((809, y, 72, 29), "Local", C::Listen(i), ROW_BUTTON_FILL, false);
            self.cell((886, y, 68, 29), if mute { "Off" } else { "On" }, C::Mute(i), if mute { GREYED_FILL } else { SOUND_FILL }, false);
        }
    }
    fn editor(&mut self) {
        let kind = self.studio.draft.kind;
        for (i, label) in FILTERS.iter().enumerate().skip(1) {
            self.cell((4 + small(i - 1) * 73, 398, 70, 31), label, C::Kind(i), ROW_BUTTON_FILL, kind == i);
        }
        self.field(2, (225, 398, 212, 31));
        self.cell((442, 398, 63, 31), "*Pin", C::Pin, ROW_BUTTON_FILL, self.studio.draft.pin);
        self.cell((510, 398, 111, 31), if self.studio.draft.device { "Device" } else { "Session" }, C::Scope, HOME_FILL, false);
        self.rect((455, 433, 166, 70), [6, 9, 14, 255]);
        if kind != 2 {
            self.text(4, 443, 2, WHITE, "MOVE");
            self.field(0, (69, 434, 380, 31));
        }
        if kind == 1 {
            self.text(4, 478, 2, MUTED, "UP  R0.3  W0.5  @nod  HOME  STOP");
        } else {
            let y = if kind == 3 { 470 } else { 434 };
            self.text(4, y + 9, 2, WHITE, "SOUND");
            self.field(1, (69, y, 380, 31));
            if kind == 3 {
                self.text(458, 474, 1, WHITE, "MS");
                self.field(3, (475, 470, 82, 31));
                self.text(561, 474, 1, WHITE, "%");
                self.field(4, (568, 470, 53, 31));
            } else {
                self.text(4, 479, 2, MUTED, "Delay ms");
                self.field(3, (108, 470, 100, 31));
                self.text(231, 479, 2, MUTED, "Gain %");
                self.field(4, (313, 470, 92, 31));
            }
        }
        self.preview(kind);
        for (i, (label, c)) in
            [("Preview", C::Preview), ("Try Ring", C::Try), ("Save", C::Save), ("Cancel", C::Cancel), ("Delete", C::Delete)]
                .into_iter()
                .enumerate()
        {
            if c == C::Delete && self.studio.draft.original.is_none() {
                continue;
            }
            self.cell(
                (4 + small(i) * 124, 506, 119, 31),
                label,
                c,
                [ROW_BUTTON_FILL, MOVE_FILL, SOUND_FILL, ROW_BUTTON_FILL, STOP_FILL][i],
                self.studio.draft.confirm == Some(c),
            );
        }
    }
    fn preview(&mut self, kind: usize) {
        let Some(program) = &self.studio.draft.preview else {
            self.text(465, 446, 1, MUTED, "Preview to check draft");
            return;
        };
        if kind == 2 {
            let line = &self.studio.draft.fields[1];
            if let Ok(line) = skydive_roborock::sounds::parse_saved_notes(line) {
                for bar in piano_bars(&line.notes, (459, 437, 157, 63)) {
                    self.rect(bar, MINT);
                }
            } else {
                self.text(465, 459, 2, MINT, &format!("{} ms", book::duration(program)));
            }
            return;
        }
        let mut bars = vec![];
        let total = book::timeline(program, |at, a| bars.push((at, a.ms() - a.delay))).max(1);
        let mut points = vec![(536, 451)];
        let (mut x, mut y) = (536i32, 451i32);
        for step in program {
            if let Step::Turn(i, t) = step {
                let delta = i32::try_from(t.unwrap_or(450) / 55).unwrap_or(1).max(1);
                x = (x + [0, 0, -1, 1][*i] * delta).clamp(459, 615);
                y = (y + [-1, 1, 0, 0][*i] * delta).clamp(435, if kind == 3 { 464 } else { 495 });
            } else if matches!(step, Step::Home) {
                x = 536;
                y = 451;
            }
            points.push((u32::try_from(x).unwrap_or_default(), u32::try_from(y).unwrap_or_default()));
        }
        for (at, length) in bars {
            self.rect((459 + at * 155 / total, if kind == 3 { 465 } else { 496 }, (length * 155 / total).max(2), 3), MINT);
        }
        for pair in points.windows(2) {
            let [(x, y), (a, b)] = [pair[0], pair[1]];
            self.rect((x.min(a), y.min(b), x.abs_diff(a) + 2, y.abs_diff(b) + 2), MINT);
        }
        self.rect((535, 450, 4, 4), WHITE);
        if let Some(&(a, b)) = points.last() {
            self.rect((a, b, 4, 4), PRESSED_FILL);
        }
    }
    pub(in crate::apps::panel) fn piano_controls(&mut self) {
        self.text(65, 86, 2, MUTED, "Output");
        let camera = if matches!(self.device, crate::apps::Device::Robot(_)) { "Roborock" } else { "Ring" };
        for (i, label) in ["Local", camera, "Both"].into_iter().enumerate() {
            self.cell(
                (170 + small(i) * 125, 75, 116, 37),
                label,
                C::Route(i),
                if i == 0 || self.device.camera().is_some() && Lane::ready(&self.device) { CARD } else { GREYED_FILL },
                self.piano_route() == i,
            );
        }
        self.cell((627, 75, 172, 37), "Stop audio", C::Stop, STOP_FILL, false);
        let rec = self.piano.recording();
        self.cell(
            (64, 492, 260, 40),
            if rec { "End performance" } else { "Record performance" },
            C::Performance,
            if rec { STOP_FILL } else { CARD },
            false,
        );
        self.cell((336, 492, 165, 40), "Replay", C::Replay, CARD, false);
        self.cell((514, 492, 260, 40), "Save as macro", C::Export, CARD, false);
        self.text(786, 505, 2, MUTED, &format!("{} keys", self.piano.len()));
    }
}
