//! The tabs of a droid's panel: the device's, with its macros, and beside it a MIDI controller, a notebook, and
//! what it is told, which it may change for its next session. Each is an app of [`droid_apps`]. What
//! moves the device stays where it is on every tab, and so does STOP. So does the strip over the tabs: what
//! goes on by itself, which a click ends, or why that ended last.
//!
//! The pointer and the keys go to the tab that is open; every app is ticked.

use std::sync::Arc;
use std::time::Duration;

use droid_apps::canvas::{Canvas, Hits, Point, Rect, under};
use droid_apps::font::ADVANCE;
use droid_apps::look::{GREYED_FILL, GREYED_LABEL, HOME_FILL, LABEL, MACRO_FILL, ROW_LABEL, Scale};
use droid_apps::macros::Macros;
use droid_apps::me::{MeApp, ProfileStore, Running, wrap};
use droid_apps::midi::{self, Midi, State};
use droid_apps::notebook::Notebook;
use droid_apps::notes::{Found, NotesApp};
use droid_apps::tabs::Tabs;
use droid_apps::{App, Host, Input};
use droid_moves::ControlStatus;
use droid_sound::Voices;

/// The bar of tabs, in design pixels.
pub const BAR: Rect = (848, 594, 424, 48);

/// The strip over the bar: its line of text, in design pixels.
const STRIP: Rect = (848, 541, 424, 14);
/// The first of its buttons, the widest it can be.
pub const ACTIVE: Rect = (848, 556, 208, 34);
const ACTIVE_GAP: u32 = 8;

/// What goes on by itself, whatever tab is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Active {
    /// The macro that is held.
    Hold,
    /// The pattern, or the pads that are held.
    Music,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tab {
    /// The device, one that turns where it is.
    Camera,
    /// The device, one that drives.
    Drive,
    Midi,
    Notes,
    /// What the droid is told.
    Me,
}

impl Tab {
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Tab::Camera => "Camera",
            Tab::Drive => "Drive",
            Tab::Midi => "MIDI",
            Tab::Notes => "Notes",
            Tab::Me => "Me",
        }
    }

    #[must_use]
    pub fn is_device(self) -> bool {
        matches!(self, Tab::Camera | Tab::Drive)
    }
}

/// What the tabs beside the device's begin with. An app that its owner has turned off has nothing here, and no tab.
pub struct Given {
    pub midi: Option<midi::Found>,
    pub notebook: Option<Found>,
    /// What this session runs with.
    pub running: Running,
    pub store: Arc<dyn ProfileStore>,
}

/// The tabs of a droid with this kind of device and these apps, the device's open.
#[must_use]
pub fn tabs(pan_tilts: bool, midi: bool, notes: bool) -> Tabs<Tab> {
    let device = if pan_tilts { Tab::Camera } else { Tab::Drive };
    let there = [(device, true), (Tab::Midi, midi), (Tab::Notes, notes), (Tab::Me, true)];
    Tabs::new(there.into_iter().filter(|(_, there)| *there).map(|(tab, _)| tab).collect(), device)
}

/// What is under the pointer.
#[derive(Debug, PartialEq, Eq)]
pub enum Under {
    Tab(Tab),
    /// A button of the open tab, by name.
    Button(String),
    /// Something of the strip, which a click ends.
    Active(Active),
}

impl Under {
    /// What it is called in the trace.
    #[must_use]
    pub fn name(&self) -> String {
        match self {
            Under::Tab(tab) => format!("{} tab", tab.label()),
            Under::Button(name) => name.clone(),
            Under::Active(Active::Hold) => "release the hold".to_owned(),
            Under::Active(Active::Music) => "end the music".to_owned(),
        }
    }
}

pub struct Apps {
    scale: Scale,
    host: Host,
    tabs: Tabs<Tab>,
    set: Set,
}

struct Set {
    macros: Macros,
    /// The other tabs, where the program offers them. Without them there is no bar.
    others: Option<Others>,
}

struct Others {
    midi: Option<Midi>,
    notes: Option<NotesApp>,
    me: MeApp,
}

impl Set {
    fn of(&self, tab: Tab) -> &dyn App {
        match (tab, &self.others) {
            (Tab::Midi, Some(Others { midi: Some(midi), .. })) => midi,
            (Tab::Notes, Some(Others { notes: Some(notes), .. })) => notes,
            (Tab::Me, Some(others)) => &others.me,
            _ => &self.macros,
        }
    }

    fn of_mut(&mut self, tab: Tab) -> &mut dyn App {
        match (tab, &mut self.others) {
            (Tab::Midi, Some(Others { midi: Some(midi), .. })) => midi,
            (Tab::Notes, Some(Others { notes: Some(notes), .. })) => notes,
            (Tab::Me, Some(others)) => &mut others.me,
            _ => &mut self.macros,
        }
    }

    /// Every app, the device's last.
    fn all(&mut self) -> Vec<&mut dyn App> {
        let mut all: Vec<&mut dyn App> = Vec::new();
        if let Some(Others { midi, notes, me }) = &mut self.others {
            all.extend(midi.as_mut().map(|app| app as _));
            all.extend(notes.as_mut().map(|app| app as _));
            all.push(me);
        }
        all.push(&mut self.macros);
        all
    }

    fn midi(&self) -> Option<&Midi> {
        self.others.as_ref()?.midi.as_ref()
    }

    fn midi_mut(&mut self) -> Option<&mut Midi> {
        self.others.as_mut()?.midi.as_mut()
    }

    fn notes_mut(&mut self) -> Option<&mut NotesApp> {
        self.others.as_mut()?.notes.as_mut()
    }
}

impl Apps {
    #[must_use]
    pub fn new(scale: Scale, pan_tilts: bool, host: Host, macros: Macros) -> Apps {
        Apps { scale, host, tabs: tabs(pan_tilts, false, false), set: Set { macros, others: None } }
    }

    /// Adds the other tabs. Every app sounds on `sound` from now on.
    pub fn offer(&mut self, sound: Arc<dyn Voices>, given: Given) {
        self.host.sound = sound;
        self.tabs = tabs(self.tabs.open() == Tab::Camera, given.midi.is_some(), given.notebook.is_some());
        self.set.others = Some(Others {
            midi: given.midi.map(|found| Midi::new(self.scale, self.set.macros.shared(), found)),
            notes: given.notebook.map(|found| NotesApp::new(self.scale, found)),
            me: MeApp::new(given.running, given.store),
        });
    }

    /// What the droid is told about its tabs, whatever its owner wrote about the device.
    pub fn guide(&mut self) -> String {
        let intro = "The panel has tabs, bottom right; what moves the device, End session and STOP work on each, and so does \
                     ACTIVE above them: what repeats or plays, until you click it there.";
        let guides: Vec<_> = std::iter::once(intro).chain(self.set.all().into_iter().map(|app| app.guide())).collect();
        guides.join(" ")
    }

    /// The open tab, on a panel that has tabs.
    #[must_use]
    pub fn open(&self) -> Option<Tab> {
        self.set.others.as_ref().map(|_| self.tabs.open())
    }

    /// The open tab when it is not the device's.
    #[must_use]
    pub fn beside(&self) -> Option<Tab> {
        self.open().filter(|tab| !tab.is_device())
    }

    /// Opens `tab`. `true` when another one was open.
    pub fn switch(&mut self, tab: Tab) -> bool {
        let before = self.tabs.open();
        let switched = self.tabs.switch(tab);
        if switched {
            self.set.of_mut(before).input(Input::Close, &self.host);
        }
        self.set.of_mut(tab).input(Input::Open, &self.host);
        switched
    }

    /// What goes on by itself: its name, and whether it is already about to end.
    fn active(&self, status: &ControlStatus) -> Vec<(Active, String, bool)> {
        let held = status.holding.iter().map(|held| (Active::Hold, held.name.clone(), held.releasing));
        held.chain(self.playing().map(|name| (Active::Music, name, false))).collect()
    }

    /// The music that plays by itself.
    #[must_use]
    pub fn playing(&self) -> Option<String> {
        self.set.midi()?.playing()
    }

    /// Ends it.
    pub fn end(&mut self, what: Active) {
        match what {
            Active::Hold => self.host.moves.release(),
            Active::Music => self.end_music(None),
        }
    }

    fn end_music(&mut self, why: Option<&str>) {
        if let Some(midi) = self.set.midi_mut() {
            midi.end(why, &self.host);
        }
    }

    fn draw_strip(&self, canvas: &mut Canvas<'_>, hits: &mut Hits<Under>) {
        let (s, status) = (self.scale, self.host.moves.status());
        let (x, y, w, _) = s.rect(STRIP);
        let active = self.active(&status);
        if active.is_empty() {
            let music = self.set.midi().and_then(Midi::ended);
            let why = [status.hold_ended.as_deref(), music].into_iter().flatten().collect::<Vec<_>>().join(". ");
            let lines = wrap(&why, (w / (ADVANCE * s.small_text())) as usize);
            for ((from, to), at) in lines.into_iter().zip([0, 18, 36]) {
                canvas.text((x, y + s.y(at)), s.small_text(), ROW_LABEL, why[from..to].trim_end());
            }
            return;
        }
        canvas.text((x, y), s.small_text(), ROW_LABEL, "ACTIVE: click one to end it");
        let (left, top, widest, height) = ACTIVE;
        let mut at = left;
        let width = widest.min((STRIP.2 + ACTIVE_GAP) / u32::try_from(active.len()).unwrap_or(1) - ACTIVE_GAP);
        for (what, name, ending) in active {
            let r = s.rect((at, top, width, height));
            // The square says that a click stops it, as on the macro itself.
            let (label, fill, ink) = if ending {
                (format!("{name} ends"), GREYED_FILL, GREYED_LABEL)
            } else {
                (format!("{name} \u{25a0}"), if what == Active::Hold { MACRO_FILL } else { HOME_FILL }, LABEL)
            };
            s.button(canvas, r, &label, (fill, ink));
            hits.push((r, Under::Active(what)));
            at += width + ACTIVE_GAP;
        }
    }

    /// Draws the open tab, the strip and the bar over the panel's picture.
    pub fn draw(&self, canvas: &mut Canvas<'_>) -> Hits<Under> {
        let drawn = self.set.of(self.tabs.open()).draw(canvas);
        let mut hits: Hits<Under> = drawn.into_iter().map(|(r, name)| (r, Under::Button(name))).collect();
        self.draw_strip(canvas, &mut hits);
        if self.set.others.is_some() {
            let bar = self.tabs.draw(canvas, self.scale.rect(BAR), Tab::label);
            hits.extend(bar.into_iter().map(|(r, tab)| (r, Under::Tab(tab))));
        }
        hits
    }

    #[must_use]
    pub fn under(&self, p: Point) -> Option<Under> {
        under(p, |canvas| self.draw(canvas))
    }

    /// Gives `input` to the open tab.
    pub fn input(&mut self, input: Input<'_>) {
        self.set.of_mut(self.tabs.open()).input(input, &self.host);
    }

    pub fn tick(&mut self) {
        for app in self.set.all() {
            app.tick(&self.host);
        }
    }

    /// Lets go of what every tab holds, and ends what it plays; `why` is shown then.
    pub fn stop(&mut self, why: &str) {
        self.end_music(Some(why));
        for app in self.set.all() {
            app.input(Input::Stop, &self.host);
        }
    }

    /// Waits for the last sound of the device's tab to be taken.
    pub fn finish(&mut self, limit: Duration) {
        self.set.macros.finish(limit, &self.host);
    }

    /// Whether typed text goes into a line of the device's tab.
    #[must_use]
    pub fn typing(&self) -> bool {
        self.beside().is_none() && self.set.macros.typing()
    }

    /// Forgets first clicks on the device's tab that wait for a second one.
    pub fn disarm(&mut self) {
        self.set.macros.disarm();
    }

    pub fn play_macro(&mut self, name: &str) {
        self.set.macros.play(name, &self.host);
    }

    /// Runs a move line that `by` asked for.
    ///
    /// # Errors
    /// Why it was refused.
    pub fn run_line(&mut self, text: &str, by: &str) -> Result<(), String> {
        self.set.macros.run_line(text, by, &self.host)
    }

    /// The pads and patterns, if they have changed since the last time.
    pub fn midi_changes(&mut self) -> Option<State> {
        self.set.midi_mut()?.changes()
    }

    /// They were written to the agent's folder, or not. `true` for the first failure in a row.
    pub fn midi_stored(&mut self, ok: bool) -> bool {
        self.set.midi_mut().is_some_and(|midi| midi.stored(ok))
    }

    /// The notebook, if it has changed since the last time.
    pub fn notebook_changes(&mut self) -> Option<Notebook> {
        self.set.notes_mut()?.changes()
    }

    /// The notebook was written to the agent's folder, or not. `true` for the first failure in a row.
    pub fn notebook_stored(&mut self, ok: bool) -> bool {
        self.set.notes_mut().is_some_and(|notes| notes.stored(ok))
    }
}

#[cfg(test)]
mod tests {
    use std::path::PathBuf;
    use std::sync::Mutex;
    use std::time::Duration;

    use droid_apps::bench::{Bench, Drawer};
    use droid_moves::line::Item;

    use super::*;
    use crate::macros::Book;
    use crate::panel::{Panel, PanelState};

    fn apps(pan_tilts: bool) -> Apps {
        let scale = Panel::new(1024, 576).scale();
        let macros = || Macros::new(scale, pan_tilts, Arc::new(Mutex::new(Book::new(Vec::new()))));
        let host = Bench::new(scale, macros()).host;
        let sound = Arc::clone(&host.sound);
        let mut apps = Apps::new(scale, pan_tilts, host, macros());
        assert_eq!(apps.open(), None, "no tabs until they are offered");
        let notebook = (Ok(Notebook::default()), PathBuf::new());
        apps.offer(
            sound,
            Given {
                midi: Some(Ok(State::default())),
                notebook: Some(notebook),
                running: Running::default(),
                store: Arc::new(Drawer::default()),
            },
        );
        apps
    }

    fn click(apps: &mut Apps, name: &str) {
        let hits = apps.draw(&mut Canvas::new(&mut [], 0));
        let ((x, y, w, h), _) = hits.into_iter().find(|(_, b)| *b == Under::Button(name.into())).unwrap();
        apps.input(Input::Down((x + w / 2, y + h - 2)));
        apps.input(Input::Up);
    }

    #[test]
    fn a_droid_is_told_of_each_tab_in_its_own_words() {
        assert_eq!(
            apps(true).guide(),
            "The panel has tabs, bottom right; what moves the device, End session and STOP work on each, \
and so does ACTIVE above them: what repeats or plays, until you click it there. \
MIDI: drums, sounds and moves on pads, keys, and a pattern of 16 steps, which play on while you do something else. For a beat: \
click a pad, then the steps it plays at, then the next pad; PLAY starts and stops it. For a melody: REC while it stands, then \
type A W S E D F T G Y H U J K; each fills the next step. To nod to it: HOLD, then the pad ~nod; click the pad again to let go. \
The encoders have - and +: SOUND puts something else on the pad clicked last, also your macros. It is all kept for next time. \
Notes: your own notebook, kept for your next sessions. Type, Draw, Erase, turn pages; Save picture keeps what the camera shows, \
Insert image puts it on the page. Me: your name, your instructions, how you behave and how hard you think, from your next session on. \
Change something there only when a person clearly asks you to, and then say aloud what you changed. The first tab has the moves, macros and typed notes. \
With Hold on there, a click on a macro repeats it until you click it again."
        );
    }

    #[test]
    fn nothing_of_a_tab_lies_over_a_button_of_the_panel() {
        let panel = Panel::new(1024, 576);
        let meets = |(ax, ay, aw, ah): Rect, (bx, by, bw, bh): Rect| ax < bx + bw && bx < ax + aw && ay < by + bh && by < ay + ah;
        for (pan_tilts, writes) in [(false, false), (true, false), (true, true)] {
            for tab in [tabs(pan_tilts, true, true).open(), Tab::Midi, Tab::Notes, Tab::Me] {
                let mut apps = apps(pan_tilts);
                if writes {
                    click(&mut apps, "New");
                }
                apps.switch(tab);
                let nod = Item::Macro { name: "nod".into(), scale: 1.0 };
                apps.host.moves.hold("nod", vec![nod], Duration::from_secs(2), None).unwrap();
                let hits = apps.draw(&mut Canvas::new(&mut [], 0));
                let status = ControlStatus { pan_tilts, ..ControlStatus::default() };
                let state = PanelState { tab: Some(tab), end: Some(false), status, ..PanelState::default() };
                for b in state.visible() {
                    let over = hits.iter().find(|(r, _)| meets(*r, panel.button_rect(b)));
                    assert_eq!(over, None, "{b:?} on {tab:?}");
                }
                let (strip, _) = hits.iter().find(|(_, b)| *b == Under::Active(Active::Hold)).unwrap();
                assert!(strip.3 >= 27, "{strip:?}");
                assert_eq!(hits.iter().filter(|(r, _)| meets(*r, *strip)).count(), 1, "nothing lies over it on {tab:?}");
                assert!(hits.iter().all(|((x, y, w, h), _)| x + w <= 1024 && y + h <= 576), "{tab:?}");
            }
        }
    }

    #[test]
    fn music_plays_on_beside_the_hold_on_any_tab_and_a_click_ends_it() {
        let mut apps = apps(true);
        apps.switch(Tab::Midi);
        click(&mut apps, "PLAY");
        let nod = Item::Macro { name: "nod".into(), scale: 1.0 };
        apps.host.moves.hold("nod", vec![nod], Duration::from_secs(2), None).unwrap();
        apps.switch(Tab::Camera);
        apps.tick();
        let hits = apps.draw(&mut Canvas::new(&mut [], 0));
        let strip: Vec<_> = hits.iter().filter(|(_, what)| matches!(what, Under::Active(_))).collect();
        assert!(
            matches!(strip[..], [((x, _, w, _), Under::Active(Active::Hold)), ((next, ..), Under::Active(Active::Music))] if x + w < *next)
        );
        apps.end(Active::Music);
        assert_eq!(apps.playing(), None);
        apps.switch(Tab::Midi);
        click(&mut apps, "PLAY");
        apps.stop("a person has taken over");
        assert_eq!(apps.set.midi().unwrap().ended(), Some("Pattern A ended: a person has taken over"));
    }
}
