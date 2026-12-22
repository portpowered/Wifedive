//! A recording [`InputSink`] for tests (the `FakeDesktop` of windows plan §8.2, at the `SendInput`
//! level). It never touches the machine.

use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use portos_desktop_contract::keys::Key;

use crate::command::Button;
use crate::coords::ScreenPx;
use crate::sink::{Axis, InputSink, KeyPhase, SinkError};

/// One thing the executor asked the system to do.
#[derive(Debug, Clone, PartialEq)]
pub enum SinkEvent {
    Move(ScreenPx),
    Button(Button, bool),
    Wheel(Axis, i32),
    Key(Key, bool),
    Char(char, KeyPhase),
    Text(String),
    Pause(Duration),
}

/// The shared log of a [`FakeSink`], readable while the executor thread owns the sink.
#[derive(Debug, Clone)]
pub struct SinkLog {
    events: Arc<Mutex<Vec<SinkEvent>>>,
    cursor: Arc<Mutex<ScreenPx>>,
}

impl SinkLog {
    fn lock(&self) -> MutexGuard<'_, Vec<SinkEvent>> {
        self.events.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Everything recorded so far.
    #[must_use]
    pub fn events(&self) -> Vec<SinkEvent> {
        self.lock().clone()
    }

    /// Everything recorded except pauses.
    #[must_use]
    pub fn input_events(&self) -> Vec<SinkEvent> {
        self.lock().iter().filter(|e| !matches!(e, SinkEvent::Pause(_))).cloned().collect()
    }

    /// Moves the fake pointer as a person would, without an event being recorded.
    pub fn set_cursor(&self, p: ScreenPx) {
        *self.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = p;
    }

    fn cursor(&self) -> ScreenPx {
        *self.cursor.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn clear(&self) {
        self.lock().clear();
    }
}

type Hook = Box<dyn FnMut(usize, &SinkEvent) + Send>;

/// Records every call. `on_event` runs after the Nth recorded input event (pauses do not count),
/// which is how tests bump the input epoch at an exact step. `fail_from` makes every input call
/// from the Nth on fail, as Windows does on a secure desktop.
pub struct FakeSink {
    log: SinkLog,
    count: usize,
    hook: Option<Hook>,
    fail_from: Option<usize>,
    fail_at: Option<usize>,
}

impl FakeSink {
    #[must_use]
    pub fn new(cursor: ScreenPx) -> (Self, SinkLog) {
        let log = SinkLog { events: Arc::default(), cursor: Arc::new(Mutex::new(cursor)) };
        (Self { log: log.clone(), count: 0, hook: None, fail_from: None, fail_at: None }, log)
    }

    /// Runs `f(n, event)` after the `n`th input event (1-based) has been recorded.
    #[must_use]
    pub fn on_event(mut self, f: impl FnMut(usize, &SinkEvent) + Send + 'static) -> Self {
        self.hook = Some(Box::new(f));
        self
    }

    /// Fails the `n`th input call (1-based) and every one after it.
    #[must_use]
    pub fn fail_from(mut self, n: usize) -> Self {
        self.fail_from = Some(n);
        self
    }

    /// Fails only the `n`th input call (1-based); the ones after it work, so a test can see the
    /// executor clean up.
    #[must_use]
    pub fn fail_at(mut self, n: usize) -> Self {
        self.fail_at = Some(n);
        self
    }

    fn record(&mut self, e: &SinkEvent) -> Result<(), SinkError> {
        self.count += 1;
        if self.fail_from.is_some_and(|n| self.count >= n) || self.fail_at == Some(self.count) {
            return Err(SinkError("Windows blocked the input".to_owned()));
        }
        self.log.lock().push(e.clone());
        if let Some(h) = self.hook.as_mut() {
            h(self.count, e);
        }
        Ok(())
    }
}

impl InputSink for FakeSink {
    fn cursor(&mut self) -> Option<ScreenPx> {
        Some(self.log.cursor())
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        self.record(&SinkEvent::Move(p))?;
        self.log.set_cursor(p);
        Ok(())
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        self.record(&SinkEvent::Button(button, down))
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        self.record(&SinkEvent::Wheel(axis, delta))
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        self.record(&SinkEvent::Key(key, down))
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        self.record(&SinkEvent::Char(ch, phase))
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        self.record(&SinkEvent::Text(text.to_owned()))
    }

    fn pause(&mut self, d: Duration) {
        self.log.lock().push(SinkEvent::Pause(d));
    }
}
