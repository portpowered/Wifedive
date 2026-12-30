//! A model that does what the test types.

use std::collections::VecDeque;
use std::io;
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use droid_model::{Button, CallSetup, CallState, Effort, EndKind, Ended, Key, Model, ModelCall, ModelError};

use super::lock;

/// The file its memory is, in the folder it is given.
const MEMORY: &str = "memory.txt";

/// Something that does not come back until the test lets it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Stuck {
    /// Making a call.
    Start,
    /// Making a call, after the model has done what it does at once.
    Opening,
    /// Asking an open call how it is.
    State,
    /// Reading its memory.
    Export,
    /// Taking up what it remembered in the run before.
    Import,
}

#[derive(Default)]
struct Script {
    errors: VecDeque<ModelError>,
    unavailable: bool,
    /// What each call was told: its instructions first.
    calls: Vec<Vec<String>>,
    /// What each call found in its memory folder.
    remembered: Vec<Option<String>>,
    /// The open call.
    open: Option<Call>,
    unreadable: bool,
    /// What is stuck until it is let go again.
    stuck: Option<Stuck>,
    hangs: bool,
    /// What the next call types as it opens, and in which field.
    at_once: Option<((u32, u32), String)>,
}

struct Call {
    setup: CallSetup,
    state: CallState,
}

/// A model with no mind of its own. Clones share it.
#[derive(Clone, Default)]
pub struct ScriptedModel(Arc<Mutex<Script>>);

impl ScriptedModel {
    #[must_use]
    pub fn new() -> ScriptedModel {
        ScriptedModel::default()
    }

    /// The next call fails with `e`. Several queue up.
    pub fn fail_call(&self, e: ModelError) {
        lock(&self.0).errors.push_back(e);
    }

    /// Whether every call fails, after those queued.
    pub fn unavailable(&self, on: bool) {
        lock(&self.0).unavailable = on;
    }

    /// Makes `what` hang, or lets it go.
    pub fn stick(&self, what: Option<Stuck>) {
        lock(&self.0).stuck = what;
    }

    /// Whether something hangs now.
    #[must_use]
    pub fn hangs(&self) -> bool {
        lock(&self.0).hangs
    }

    fn wait_while_stuck(&self, on: Stuck) {
        loop {
            let mut script = lock(&self.0);
            script.hangs = script.stuck == Some(on);
            if !script.hangs {
                return;
            }
            drop(script);
            std::thread::sleep(Duration::from_millis(2)); // what is being simulated
        }
    }

    /// Saved memory is refused, as by a newer version of the model.
    pub fn refuse_memory(&self) {
        lock(&self.0).unreadable = true;
    }

    /// The open call's connection drops.
    pub fn drop_call(&self, reason: &str) {
        self.end_call(EndKind::Lost, reason);
    }

    /// Ends the open call from the model's side.
    pub fn end_call(&self, why: EndKind, reason: &str) {
        if let Some(call) = &mut lock(&self.0).open {
            call.state.ended = Some(Ended { why, reason: reason.into() });
        }
    }

    pub fn thinking(&self, on: bool) {
        if let Some(call) = &mut lock(&self.0).open {
            call.state.thinking = on;
        }
    }

    /// How many calls were opened.
    #[must_use]
    pub fn calls(&self) -> usize {
        lock(&self.0).calls.len()
    }

    /// Whether a call is open and has not been dropped.
    #[must_use]
    pub fn in_call(&self) -> bool {
        lock(&self.0).open.as_ref().is_some_and(|c| c.state.ended.is_none())
    }

    /// What the last call was told, its instructions first.
    #[must_use]
    pub fn told(&self) -> Vec<String> {
        lock(&self.0).calls.last().cloned().unwrap_or_default()
    }

    /// The loudest sample that the open call has heard since this was last asked.
    #[must_use]
    pub fn heard(&self) -> u16 {
        let mut pcm = Vec::new();
        if let Some(hears) = lock(&self.0).open.as_mut().and_then(|c| c.setup.hears.as_mut()) {
            hears.read(&mut pcm);
        }
        pcm.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0)
    }

    /// Whether the open call was given something to hear.
    #[must_use]
    pub fn hears(&self) -> bool {
        lock(&self.0).open.as_ref().is_some_and(|c| c.setup.hears.is_some())
    }

    /// The effort the open call was asked for.
    #[must_use]
    pub fn effort(&self) -> Option<Effort> {
        lock(&self.0).open.as_ref().and_then(|c| c.setup.effort)
    }

    /// What the last call found in its memory folder.
    #[must_use]
    pub fn remembered(&self) -> Option<String> {
        lock(&self.0).remembered.last().cloned().flatten()
    }

    /// Remembers `text`: writes it to the open call's memory folder.
    pub fn remember(&self, text: &str) {
        let script = lock(&self.0);
        let memory = script.open.as_ref().and_then(|c| c.setup.memory.as_deref()).expect("an open call with a memory folder");
        std::fs::write(memory.join(MEMORY), text).unwrap();
    }

    /// The next call does [`ScriptedModel::enter`] as it opens, before the runner knows it has.
    pub fn enter_at_once(&self, field: (u32, u32), line: &str) {
        lock(&self.0).at_once = Some((field, line.to_owned()));
    }

    /// Presses `key` or lets it go; whether there was a call to do it.
    #[must_use]
    pub fn key(&self, key: Key, down: bool) -> bool {
        self.act(|call| {
            let _ = call.setup.input.key(key, down);
        })
    }

    /// Clicks at `at` on the panel; whether there was a call to do it.
    #[must_use]
    pub fn click(&self, at: (u32, u32)) -> bool {
        self.act(|call| {
            let input = &mut call.setup.input;
            let _ = input.pointer(at.0, at.1);
            let _ = input.button(Button::Left, true);
            let _ = input.button(Button::Left, false);
        })
    }

    /// Presses the button at the first of `path`, and keeps it down along the rest; whether there was a
    /// call to do it.
    #[must_use]
    pub fn hold(&self, path: &[(u32, u32)]) -> bool {
        self.act(|call| {
            let input = &mut call.setup.input;
            for (i, &(x, y)) in path.iter().enumerate() {
                let _ = input.pointer(x, y);
                if i == 0 {
                    let _ = input.button(Button::Left, true);
                }
            }
        })
    }

    /// Lets the button go; whether there was a call to do it.
    #[must_use]
    pub fn let_go(&self) -> bool {
        self.act(|call| {
            let _ = call.setup.input.button(Button::Left, false);
        })
    }

    /// Types `text` where the focus is; whether there was a call to do it.
    #[must_use]
    pub fn text(&self, text: &str) -> bool {
        self.act(|call| {
            let _ = call.setup.input.text(text);
        })
    }

    /// Clicks the field at `field` and types `text`; whether there was a call to do it.
    #[must_use]
    pub fn type_in(&self, field: (u32, u32), text: &str) -> bool {
        self.click(field) && self.text(text)
    }

    /// Clicks the field at `field`, types `line` and presses Enter.
    #[must_use]
    pub fn enter(&self, field: (u32, u32), line: &str) -> bool {
        self.click(field)
            && self.act(|call| {
                let input = &mut call.setup.input;
                let _ = input.text(line);
                let _ = input.key(Key::ENTER, true);
                let _ = input.key(Key::ENTER, false);
            })
    }

    /// Writes `text` on the picture with its text tool; whether there was a call to do it.
    #[must_use]
    pub fn write(&self, text: &str) -> bool {
        // Not with the script locked: whoever is told may ask the model something.
        let Some(mut writes) = lock(&self.0).open.as_mut().filter(|c| c.state.ended.is_none()).and_then(|c| c.setup.writes.take()) else {
            return false;
        };
        writes(text);
        if let Some(call) = &mut lock(&self.0).open {
            call.setup.writes = Some(writes);
        }
        true
    }

    fn act(&self, act: impl FnOnce(&mut Call)) -> bool {
        let mut script = lock(&self.0);
        let Some(call) = script.open.as_mut().filter(|c| c.state.ended.is_none()) else { return false };
        act(call);
        call.state.actions += 1;
        true
    }
}

impl Model for ScriptedModel {
    fn runtime(&self) -> &'static str {
        "SCRIPTED"
    }

    fn start(&self, setup: CallSetup) -> Result<Box<dyn ModelCall>, ModelError> {
        self.wait_while_stuck(Stuck::Start);
        let mut script = lock(&self.0);
        if let Some(e) = script.errors.pop_front() {
            return Err(e);
        }
        if script.unavailable {
            return Err(ModelError::Unavailable("scripted".into()));
        }
        script.calls.push(vec![setup.instructions.clone()]);
        let remembered = setup.memory.as_deref().and_then(|m| std::fs::read_to_string(m.join(MEMORY)).ok());
        script.remembered.push(remembered);
        script.open = Some(Call { setup, state: CallState::default() });
        let at_once = script.at_once.take();
        drop(script);
        if let Some((field, line)) = at_once {
            let _ = self.enter(field, &line);
        }
        self.wait_while_stuck(Stuck::Opening);
        Ok(Box::new(ScriptedCall(self.clone())))
    }

    fn export(&self, memory: &Path) -> io::Result<Option<Vec<u8>>> {
        self.wait_while_stuck(Stuck::Export);
        match std::fs::read(memory.join(MEMORY)) {
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
            read => read.map(Some),
        }
    }

    fn import(&self, memory: &Path, saved: &[u8]) -> io::Result<()> {
        self.wait_while_stuck(Stuck::Import);
        if lock(&self.0).unreadable {
            return Err(io::Error::new(io::ErrorKind::InvalidData, "scripted"));
        }
        std::fs::write(memory.join(MEMORY), saved)
    }
}

struct ScriptedCall(ScriptedModel);

impl ModelCall for ScriptedCall {
    fn say(&self, text: &str) -> Result<(), ModelError> {
        let mut script = lock(&self.0.0);
        if script.open.as_ref().is_none_or(|c| c.state.ended.is_some()) {
            return Err(ModelError::Ended);
        }
        if let Some(call) = script.calls.last_mut() {
            call.push(text.to_owned());
        }
        Ok(())
    }

    fn state(&self) -> CallState {
        self.0.wait_while_stuck(Stuck::State);
        lock(&self.0.0).open.as_ref().map_or_default(|c| c.state.clone())
    }

    fn end(self: Box<Self>) {
        lock(&self.0.0).open = None;
    }
}
