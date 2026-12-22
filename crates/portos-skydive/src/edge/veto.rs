//! Test hook (`test-util` only): a veto on what the real-desktop sink sends, for the owner-run
//! Marketplace demo (wire Task 23, `tests/live_marketplace.rs`). Not product policy: the test
//! harness's read-only guard, enforced before `SendInput`.
//!
//! Off until a test [`install`]s it; then [`VetoSink`], which `deps` puts outside the held-input
//! file's sink, judges every text chunk, key down and character key against the window in front
//! at that moment (the moment `type_text` picks its target): free while the test's own window is
//! in front, else [`Rules`]. A refused call never reaches the held-input file or `SendInput`: it
//! comes back as a [`SinkError`] (the command fails) and the veto is tripped, which the test reads
//! to stop the call. Once tripped, every text and down is refused until it is removed. Ups and
//! releases are never refused, so nothing stays held. When it is not installed it costs one
//! atomic load per sink call.

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock};
use std::time::Duration;

use portos_desktop_contract::keys::Key;
use portos_skydive_input::command::Button;
use portos_skydive_input::coords::ScreenPx;
use portos_skydive_input::sink::{Axis, InputSink, KeyPhase, SinkError};

/// Enter, the one key allowed only right after the allowed text.
const ENTER: u16 = 0x0D;
/// Tab.
const TAB: u16 = 0x09;
/// The navigation keys: Tab, Escape, Page Up/Down, End, Home and the arrows.
pub const NAV_VKS: [u16; 10] = [TAB, 0x1B, 0x21, 0x22, 0x23, 0x24, 0x25, 0x26, 0x27, 0x28];

/// One sink call, as the veto sees it.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Call<'a> {
    /// A chunk of text (the executor sends text in chunks, line breaks as Enter).
    Text(&'a str),
    KeyDown(u16),
    KeyUp,
    /// A character key tapped or put down.
    CharDown(char),
    CharUp,
    ButtonDown,
    ButtonUp,
    Wheel,
    Move,
}

/// The decision table, outside the free window: the allowed text (case-insensitive, surrounding
/// spaces aside) at most `max_texts` times; Enter down only right after it; the navigation keys;
/// button downs, wheels and moves (clicks are not judged). Anything else typed is refused. Ups
/// are never refused.
#[derive(Clone, Debug)]
pub struct Rules {
    text: String,
    max_texts: u32,
    texts: u32,
    after_text: bool,
}

impl Rules {
    #[must_use]
    pub fn new(text: &str, max_texts: u32) -> Self {
        Self { text: text.to_owned(), max_texts, texts: 0, after_text: false }
    }

    /// Judges `call`, `free` when the test's own window is in front: why it is refused, if it is.
    pub fn judge(&mut self, call: Call<'_>, free: bool) -> Result<(), &'static str> {
        let after_text = std::mem::take(&mut self.after_text);
        if matches!(call, Call::KeyUp | Call::CharUp | Call::ButtonUp | Call::Move) {
            self.after_text = after_text;
            return Ok(());
        }
        if free {
            return Ok(());
        }
        match call {
            Call::Text(t) if t.trim().eq_ignore_ascii_case(&self.text) => {
                if self.texts >= self.max_texts {
                    return Err("the search term more often than allowed");
                }
                self.texts += 1;
                self.after_text = true;
                Ok(())
            }
            Call::Text(_) => Err("text other than the search term"),
            Call::KeyDown(ENTER) if after_text => Ok(()),
            Call::KeyDown(ENTER) => Err("Enter, not right after the search term"),
            Call::KeyDown(vk) if NAV_VKS.contains(&vk) => Ok(()),
            Call::KeyDown(_) => Err("a key other than the navigation keys"),
            Call::CharDown(_) => Err("a character"),
            Call::ButtonDown | Call::Wheel | Call::KeyUp | Call::CharUp | Call::ButtonUp | Call::Move => Ok(()),
        }
    }
}

/// Whether the test's own window is in front now.
type FreeInFront = Box<dyn Fn() -> bool + Send + Sync>;

struct State {
    rules: Rules,
    tripped: Option<&'static str>,
    free_text: String,
}

struct Veto {
    free: FreeInFront,
    state: Mutex<State>,
}

impl Veto {
    fn judge(&self, call: Call<'_>) -> Result<(), SinkError> {
        let free = matches!(call, Call::Text(_) | Call::KeyDown(_) | Call::CharDown(_) | Call::ButtonDown) && (self.free)();
        let mut s = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        let down = !matches!(call, Call::KeyUp | Call::CharUp | Call::ButtonUp | Call::Move);
        if down && s.tripped.is_some() {
            return Err(SinkError("refused: the test's read-only veto has tripped".to_owned()));
        }
        if let Err(why) = s.rules.judge(call, free) {
            s.tripped = Some(why);
            return Err(SinkError(format!("refused by the test's read-only veto: {why}")));
        }
        if free {
            match call {
                Call::Text(t) => s.free_text.push_str(t),
                Call::KeyDown(ENTER) => s.free_text.push('\n'),
                Call::KeyDown(TAB) => s.free_text.push('\t'),
                Call::CharDown(c) => s.free_text.push(c),
                _ => {}
            }
        }
        Ok(())
    }
}

static ON: AtomicBool = AtomicBool::new(false);
static VETO: RwLock<Option<Arc<Veto>>> = RwLock::new(None);

/// The installed veto; removed when dropped (a panic included).
pub struct Installed(Arc<Veto>);

/// Starts vetoing with `rules`, `free_in_front` saying whether the test's own window is in front;
/// replaces a veto already installed.
pub fn install(rules: Rules, free_in_front: impl Fn() -> bool + Send + Sync + 'static) -> Installed {
    let veto =
        Arc::new(Veto { free: Box::new(free_in_front), state: Mutex::new(State { rules, tripped: None, free_text: String::new() }) });
    *VETO.write().unwrap_or_else(PoisonError::into_inner) = Some(Arc::clone(&veto));
    ON.store(true, Ordering::Release);
    Installed(veto)
}

/// Stops vetoing.
pub fn remove() {
    ON.store(false, Ordering::Release);
    VETO.write().unwrap_or_else(PoisonError::into_inner).take();
}

impl Installed {
    /// Why the veto refused a call, once it has.
    #[must_use]
    pub fn tripped(&self) -> Option<&'static str> {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner).tripped
    }

    /// What went to the test's own window, as it went (text chunks; Enter as a line break, Tab
    /// as a tab, characters as themselves).
    #[must_use]
    pub fn free_text(&self) -> String {
        self.0.state.lock().unwrap_or_else(PoisonError::into_inner).free_text.clone()
    }
}

impl Drop for Installed {
    fn drop(&mut self) {
        remove();
    }
}

/// Judges `call` with the installed veto, if any.
fn judge(call: Call<'_>) -> Result<(), SinkError> {
    if !ON.load(Ordering::Acquire) {
        return Ok(());
    }
    let veto = VETO.read().unwrap_or_else(PoisonError::into_inner).clone();
    veto.map_or(Ok(()), |v| v.judge(call))
}

/// A sink whose calls the installed veto judges first.
pub struct VetoSink<S> {
    inner: S,
}

impl<S: InputSink> VetoSink<S> {
    pub const fn new(inner: S) -> Self {
        Self { inner }
    }
}

impl<S: InputSink> InputSink for VetoSink<S> {
    fn cursor(&mut self) -> Option<ScreenPx> {
        self.inner.cursor()
    }

    fn move_to(&mut self, p: ScreenPx) -> Result<(), SinkError> {
        judge(Call::Move)?;
        self.inner.move_to(p)
    }

    fn button(&mut self, button: Button, down: bool) -> Result<(), SinkError> {
        judge(if down { Call::ButtonDown } else { Call::ButtonUp })?;
        self.inner.button(button, down)
    }

    fn wheel(&mut self, axis: Axis, delta: i32) -> Result<(), SinkError> {
        judge(Call::Wheel)?;
        super::transport::tap::observe_wheel(axis == Axis::Vertical, delta, || self.inner.wheel(axis, delta))
    }

    fn key(&mut self, key: Key, down: bool) -> Result<(), SinkError> {
        judge(if down { Call::KeyDown(key.vk) } else { Call::KeyUp })?;
        self.inner.key(key, down)
    }

    fn char_key(&mut self, ch: char, phase: KeyPhase) -> Result<(), SinkError> {
        judge(if phase == KeyPhase::Up { Call::CharUp } else { Call::CharDown(ch) })?;
        self.inner.char_key(ch, phase)
    }

    fn text(&mut self, text: &str) -> Result<(), SinkError> {
        judge(Call::Text(text))?;
        self.inner.text(text)
    }

    fn pause(&mut self, d: Duration) {
        self.inner.pause(d);
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::sync::atomic::AtomicBool;

    use portos_skydive_input::fake::{FakeSink, SinkEvent};

    use super::*;

    const TERM: &str = "Echo Show 2";

    fn rules() -> Rules {
        Rules::new(TERM, 2)
    }

    #[test]
    fn the_term_then_enter_goes_through_outside_the_free_window() {
        let mut r = rules();
        assert_eq!(r.judge(Call::Text("echo show 2"), false), Ok(()));
        assert_eq!(r.judge(Call::KeyDown(ENTER), false), Ok(()));
        assert_eq!(r.judge(Call::KeyUp, false), Ok(()));
    }

    #[test]
    fn enter_needs_the_term_just_before_it() {
        let mut r = rules();
        assert_eq!(r.judge(Call::KeyDown(ENTER), false), Err("Enter, not right after the search term"));
        let mut r = rules();
        r.judge(Call::Text(TERM), false).unwrap();
        r.judge(Call::KeyDown(0x28), false).unwrap();
        assert!(r.judge(Call::KeyDown(ENTER), false).is_err(), "a key between the term and Enter");
        let mut r = rules();
        r.judge(Call::Text(TERM), false).unwrap();
        r.judge(Call::KeyDown(ENTER), false).unwrap();
        r.judge(Call::KeyUp, false).unwrap();
        assert!(r.judge(Call::KeyDown(ENTER), false).is_err(), "a second Enter");
    }

    /// The C1 case: the term, then a click (it may land in a seller's message box), then Enter.
    #[test]
    fn enter_after_a_click_that_follows_the_term_is_refused() {
        let mut r = rules();
        r.judge(Call::Text(TERM), false).unwrap();
        r.judge(Call::ButtonDown, false).unwrap();
        r.judge(Call::ButtonUp, false).unwrap();
        assert_eq!(r.judge(Call::KeyDown(ENTER), false), Err("Enter, not right after the search term"));
    }

    #[test]
    fn the_term_goes_out_at_most_twice() {
        let mut r = rules();
        for _ in 0..2 {
            r.judge(Call::Text(TERM), false).unwrap();
            r.judge(Call::KeyDown(ENTER), false).unwrap();
        }
        assert_eq!(r.judge(Call::Text(TERM), false), Err("the search term more often than allowed"));
    }

    #[test]
    fn other_typing_is_refused_outside_the_free_window() {
        let mut r = rules();
        assert_eq!(r.judge(Call::Text("Is this available?"), false), Err("text other than the search term"));
        assert_eq!(r.judge(Call::Text("Echo Show"), false), Err("text other than the search term"));
        assert_eq!(r.judge(Call::CharDown('a'), false), Err("a character"));
        assert_eq!(r.judge(Call::KeyDown(0x11), false), Err("a key other than the navigation keys"), "Ctrl");
        assert_eq!(r.judge(Call::KeyDown(0x2E), false), Err("a key other than the navigation keys"), "Delete");
    }

    #[test]
    fn navigation_pointer_and_ups_go_through() {
        let mut r = rules();
        for vk in NAV_VKS {
            assert_eq!(r.judge(Call::KeyDown(vk), false), Ok(()), "vk {vk:#x}");
        }
        for call in [Call::KeyUp, Call::CharUp, Call::ButtonDown, Call::ButtonUp, Call::Wheel, Call::Move] {
            assert_eq!(r.judge(call, false), Ok(()), "{call:?}");
        }
    }

    #[test]
    fn the_free_window_takes_anything_and_does_not_use_up_the_term() {
        let mut r = rules();
        for call in [Call::Text("a | $1 | b | c"), Call::KeyDown(ENTER), Call::CharDown('x'), Call::KeyDown(0x11), Call::Text(TERM)] {
            assert_eq!(r.judge(call, true), Ok(()), "{call:?}");
        }
        for _ in 0..2 {
            r.judge(Call::Text(TERM), false).unwrap();
        }
    }

    /// One test drives the process-global hook, so no other test sees it installed.
    #[test]
    fn the_sink_refuses_before_the_inner_sink_and_stays_shut() {
        static FREE: AtomicBool = AtomicBool::new(false);
        let (inner, log) = FakeSink::new(ScreenPx { x: 0, y: 0 });
        let mut sink = VetoSink::new(inner);
        sink.key(Key { vk: 0x41, extended: false }, true).unwrap();
        assert_eq!(log.events().len(), 1, "off: everything passes");
        log.clear();

        let veto = install(rules(), || FREE.load(Ordering::Acquire));
        FREE.store(true, Ordering::Release);
        sink.text("line one").unwrap();
        sink.key(Key { vk: ENTER, extended: false }, true).unwrap();
        FREE.store(false, Ordering::Release);
        sink.text(TERM).unwrap();
        assert!(sink.text("hello").is_err());
        assert_eq!(veto.tripped(), Some("text other than the search term"));
        assert!(sink.key(Key { vk: 0x28, extended: false }, true).is_err(), "tripped: downs refused");
        FREE.store(true, Ordering::Release);
        assert!(sink.text("more").is_err(), "tripped: the free window too");
        sink.key(Key { vk: ENTER, extended: false }, false).unwrap();
        assert_eq!(veto.free_text(), "line one\n");
        let texts: Vec<SinkEvent> = log.events().into_iter().filter(|e| matches!(e, SinkEvent::Text(_))).collect();
        assert_eq!(texts, [SinkEvent::Text("line one".into()), SinkEvent::Text(TERM.into())], "refused text never reached it");

        drop(veto);
        assert!(sink.text("after").is_ok(), "removed: off again");
    }
}
