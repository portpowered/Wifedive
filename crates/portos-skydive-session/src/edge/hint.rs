//! Tells the frame pacer when the executor injects input. A click or a key press (a button down, a
//! key down, a character key or typed text) is noted for prediction, so a steady frame can wait for
//! the composite that should first show it (`video_predict_refreshes`). Every input step, those
//! and moves, ups and wheel notches, holds the steady slot so the change finds it free
//! (`video_hold_steady_ms`), and lets the first picture after it go out without waiting for its
//! change reading (`video_after_action_ms`). A move is noted as one: the pointer it draws cannot
//! show the click that follows (`video_hold_early_changes`). A move onto where the pointer already
//! is draws nothing, and is noted as a step.

use std::sync::Arc;
use std::time::Duration;

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::ScreenPx;
use portos_skydive_input::sink::{Axis, InputSink, KeyPhase, SinkError};
use portos_skydive_media::pace::InputHint;

/// `inner`, noting the time of each input expected to change the screen just before it is sent.
pub struct HintSink<S> {
    inner: S,
    hint: Arc<InputHint>,
}

impl<S> HintSink<S> {
    pub fn new(inner: S, hint: Arc<InputHint>) -> Self {
        Self { inner, hint }
    }

    fn note(&self) {
        self.hint.note(crate::clock::now());
    }

    fn note_step(&self) {
        self.hint.note_step(crate::clock::now());
    }

    fn note_move(&self) {
        self.hint.note_move(crate::clock::now());
    }
}

impl<S: InputSink> InputSink for HintSink<S> {
    fn cursor(&mut self) -> Option<ScreenPx> {
        self.inner.cursor()
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        // A move onto where the pointer already is draws nothing: a step, not a move.
        if self.inner.cursor() == Some(p) {
            self.note_step();
        } else {
            self.note_move();
        }
        self.inner.move_to(p)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        if down {
            self.note();
        } else {
            self.note_step();
        }
        self.inner.button(button, down)
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        self.note_step();
        self.inner.wheel(axis, delta)
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        if down {
            self.note();
        } else {
            self.note_step();
        }
        self.inner.key(key, down)
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        if phase == KeyPhase::Up {
            self.note_step();
        } else {
            self.note();
        }
        self.inner.char_key(ch, phase)
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        self.note();
        self.inner.text(text)
    }

    fn pause(&mut self, d: Duration) {
        self.inner.pause(d);
    }

    fn step_timer(&self) -> Option<portos_skydive_input::sink::StepTimer> {
        self.inner.step_timer()
    }

    fn take_ledger_time(&mut self) -> Duration {
        self.inner.take_ledger_time()
    }
}

#[cfg(test)]
mod tests {
    use portos_skydive_input::fake::FakeSink;

    use super::*;

    #[test]
    fn only_inputs_that_change_the_screen_are_noted() {
        let hint = Arc::new(InputHint::default());
        let (fake, _log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
        let mut sink = HintSink::new(fake, Arc::clone(&hint));
        sink.move_to(ScreenPx { x: 1, y: 1 }).unwrap();
        sink.button(Button::Left, false).unwrap();
        sink.wheel(Axis::Vertical, 1).unwrap();
        sink.char_key('a', KeyPhase::Up).unwrap();
        assert_eq!(hint.take(), None);
        // Each still opens the after-action window; the move is noted as one.
        assert!(hint.take_move().is_some());
        assert_eq!(hint.take_move(), None, "taken once");
        assert!(hint.take_step().is_some());
        assert_eq!(hint.take_step(), None, "taken once");
        sink.wheel(Axis::Vertical, 1).unwrap();
        assert!(hint.take_step().is_some(), "a wheel notch");
        let before = crate::clock::now();
        sink.button(Button::Left, true).unwrap();
        assert!(hint.take().is_some_and(|at| at >= before));
        assert_eq!(hint.take(), None, "taken once");
        sink.char_key('a', KeyPhase::Tap).unwrap();
        assert!(hint.take().is_some());
        sink.text("hi").unwrap();
        assert!(hint.take().is_some());
        assert_eq!(hint.take_step(), None, "a press is not also a step");
        // The pointer is at (1, 1) already: no move, but still a step.
        sink.move_to(ScreenPx { x: 1, y: 1 }).unwrap();
        assert_eq!(hint.take_move(), None, "a move that draws nothing");
        assert!(hint.take_step().is_some());
    }
}
