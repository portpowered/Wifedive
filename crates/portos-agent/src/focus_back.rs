//! Which window gets the keyboard back, and when, after the droid's window
//! takes it (`portos-avatar --wifedive`). With wifedive the droid never
//! keeps the keyboard: the app the user (or the model) is working in, such
//! as a piano page in the browser, must still get the keys after a click on
//! Talk, the ×, the menu, a grip or the strip.
//!
//! The window is told each time another window comes to the front, and
//! remembers the last one that is not this app's ([`FocusBack`]). Whenever
//! the droid's window is activated, it hands the keyboard back to that one
//! once no mouse button is down, so the click or drag that activated it
//! ends first ([`Handback`]). The one time it keeps the keyboard is while
//! the user types in the input line (`assets/inputline.js`): from a press
//! in its field until Enter (or Escape, or leaving the field), when it gives
//! the keyboard back the same way. These are the decisions only;
//! `portos-avatar` watches the foreground window and focuses
//! (`portos_windows_desktop`).

use std::time::Duration;

/// The window in front now.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Front {
    /// No window is in front.
    Nothing,
    /// One of this app's windows (the droid's, or its webview's): the
    /// keyboard is ours.
    Ours,
    /// Another app's window (its top-level handle's value).
    Other(isize),
}

/// The last other app's window in front.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct FocusBack {
    last: Option<isize>,
}

impl FocusBack {
    /// A window came to the front: remembered when it is another app's.
    pub fn saw(&mut self, front: Front) {
        if let Front::Other(w) = front {
            self.last = Some(w);
        }
    }

    /// The window to give the keyboard back to, with `front` in front now:
    /// the last other app's window, when ours has the keyboard (or nothing
    /// has). `None` when another app already has it, or there never was one.
    #[must_use]
    pub fn target(&mut self, front: Front) -> Option<isize> {
        if let Front::Other(_) = front {
            self.saw(front);
            return None;
        }
        self.last
    }

    /// The window has closed: forget it, so focus never goes to a handle
    /// that may be reused.
    pub fn gone(&mut self, window: isize) {
        if self.last == Some(window) {
            self.last = None;
        }
    }
}

/// How soon to ask again while a mouse button is down.
pub const RETRY: Duration = Duration::from_millis(50);

/// What the window is to do after an event ([`Handback`]). Each step is a
/// plain fact for `portos-avatar` to carry out, in this order.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
#[allow(clippy::struct_excessive_bools)]
pub struct Steps {
    /// Let the window take the keyboard (`true`, for typing) or not.
    pub focusable: Option<bool>,
    /// Take the keyboard now (the window, then its webview), then tell
    /// [`Handback::took`] whether it did.
    pub take: bool,
    /// The page's typing is over: blur the input line's field. Its
    /// `line:done` after that changes nothing.
    pub blur_field: bool,
    /// Give the keyboard back now, to the last other app's window.
    pub give_back: bool,
    /// Come back to [`Handback::turn`] after this long (zero: on the next
    /// turn of the event loop).
    pub again: Option<Duration>,
}

/// The input line's typing, as far as the window is concerned.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
enum Typing {
    #[default]
    Off,
    /// A press in the field asked for the keyboard; whether the window got
    /// it is not known yet ([`Handback::took`]).
    Asking,
    /// The window has the keyboard, and keeps it while the user types.
    On,
}

/// The droid's window and the keyboard (`portos-avatar --wifedive`), from
/// the events the window sees, in whatever order they come: its
/// activation (tao's `Focused`, and the foreground window changing: tao
/// does not report every activation of a window whose webview has the
/// keyboard, so both are told, and a repeat changes nothing), the input
/// line's `line:type` and `line:done`, and later turns of its event loop.
///
/// - Activated with no typing, it gives the keyboard back on a later turn
///   with no mouse button down (the click or drag that activated it ends
///   first), unless it loses activation meanwhile.
/// - A press in the field makes the window focusable and takes the
///   keyboard; it keeps it while the user types. Done typing (Enter,
///   Escape, leaving the field), it is not focusable again and gives the
///   keyboard back as after an activation.
/// - Any loss of activation, or Windows refusing the keyboard, ends the
///   typing: the window is not focusable, the field is blurred, and
///   nothing is left to give back.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Handback {
    /// The window is activated (the last `Focused`).
    active: bool,
    /// The keyboard is to go back on a later turn.
    pending: bool,
    typing: Typing,
}

impl Handback {
    /// The window was activated (`true`) or lost activation.
    pub fn focused(&mut self, active: bool) -> Steps {
        self.active = active;
        if !active {
            self.pending = false;
            return self.end_typing();
        }
        match self.typing {
            Typing::Asking => {
                self.typing = Typing::On;
                Steps::default()
            }
            Typing::On => Steps::default(),
            Typing::Off => {
                self.pending = true;
                Steps { again: Some(Duration::ZERO), ..Steps::default() }
            }
        }
    }

    /// The user pressed in the input line's field (`true`: the window is to
    /// take and keep the keyboard), or is done typing (`false`).
    pub fn typing(&mut self, on: bool) -> Steps {
        match (on, self.typing) {
            (true, Typing::Off) => {
                self.pending = false;
                self.typing = if self.active { Typing::On } else { Typing::Asking };
                Steps { focusable: Some(true), take: true, ..Steps::default() }
            }
            // Pressed again while typing, or done when it already ended.
            (true, _) | (false, Typing::Off) => Steps::default(),
            (false, _) => {
                self.typing = Typing::Off;
                self.pending = self.active;
                Steps { focusable: Some(false), again: self.active.then_some(Duration::ZERO), ..Steps::default() }
            }
        }
    }

    /// After [`Steps::take`]: whether the window has the keyboard now (is
    /// the foreground window). It is then active, whether or not an
    /// activation event follows.
    pub fn took(&mut self, ok: bool) -> Steps {
        if self.typing == Typing::Off {
            return Steps::default();
        }
        if !ok {
            return self.end_typing();
        }
        self.active = true;
        self.typing = Typing::On;
        Steps::default()
    }

    /// A later turn of the event loop, `button_down` whether a mouse button
    /// is down.
    pub fn turn(&mut self, button_down: bool) -> Steps {
        if self.typing != Typing::Off {
            return Steps::default();
        }
        match (self.pending, button_down) {
            (false, _) => Steps::default(),
            (true, true) => Steps { again: Some(RETRY), ..Steps::default() },
            (true, false) => {
                self.pending = false;
                Steps { give_back: true, ..Steps::default() }
            }
        }
    }

    /// Whether the user is typing in the input line (or the window is
    /// still asking for the keyboard for it).
    #[must_use]
    pub fn is_typing(&self) -> bool {
        self.typing != Typing::Off
    }

    /// The typing is over without a `line:done`: the window takes no
    /// keyboard and the field lets go of it.
    fn end_typing(&mut self) -> Steps {
        let was = std::mem::take(&mut self.typing);
        Steps { focusable: Some(false), blur_field: was != Typing::Off, ..Steps::default() }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PIANO: isize = 0x20;
    const EDITOR: isize = 0x30;

    #[test]
    fn gives_the_keyboard_back_to_the_last_other_window() {
        let mut f = FocusBack::default();
        assert_eq!(f.target(Front::Ours), None, "never saw another window");
        f.saw(Front::Other(EDITOR));
        f.saw(Front::Other(PIANO));
        f.saw(Front::Ours);
        f.saw(Front::Nothing);
        assert_eq!(f.target(Front::Ours), Some(PIANO), "the click took it: the piano gets it back");
        assert_eq!(f.target(Front::Nothing), Some(PIANO), "nothing in front: the piano gets it back");
    }

    #[test]
    fn leaves_another_window_in_front_alone() {
        let mut f = FocusBack::default();
        f.saw(Front::Other(PIANO));
        assert_eq!(f.target(Front::Other(EDITOR)), None, "the click never took the keyboard");
        assert_eq!(f.target(Front::Ours), Some(EDITOR), "and that window is now the one to go back to");
    }

    #[test]
    fn a_closed_window_is_forgotten() {
        let mut f = FocusBack::default();
        f.saw(Front::Other(PIANO));
        f.gone(EDITOR);
        assert_eq!(f.target(Front::Ours), Some(PIANO));
        f.gone(PIANO);
        assert_eq!(f.target(Front::Ours), None);
    }

    /// A step that only comes back on the next turn.
    const NEXT_TURN: Steps = Steps { focusable: None, take: false, blur_field: false, give_back: false, again: Some(Duration::ZERO) };
    const NOTHING: Steps = Steps { focusable: None, take: false, blur_field: false, give_back: false, again: None };
    const GIVE_BACK: Steps = Steps { give_back: true, ..NOTHING };
    const LATER: Steps = Steps { again: Some(RETRY), ..NOTHING };
    const TAKE: Steps = Steps { focusable: Some(true), take: true, ..NOTHING };
    /// Typing is over without `line:done`: no keyboard, field blurred, nothing to give back.
    const ENDED: Steps = Steps { focusable: Some(false), blur_field: true, ..NOTHING };
    const DONE: Steps = Steps { focusable: Some(false), ..NEXT_TURN };

    #[test]
    fn an_activation_gives_the_keyboard_back_on_a_later_turn_once() {
        let mut h = Handback::default();
        assert_eq!(h.turn(false), NOTHING, "never activated");
        assert_eq!(h.focused(true), NEXT_TURN);
        assert_eq!(h.focused(true), NEXT_TURN, "told twice (tao and the foreground watch)");
        assert_eq!(h.turn(false), GIVE_BACK);
        assert_eq!(h.turn(false), NOTHING, "once");
    }

    #[test]
    fn a_click_or_drag_ends_before_the_keyboard_goes_back() {
        let mut h = Handback::default();
        h.focused(true);
        assert_eq!(h.turn(true), LATER, "the button is down: the click is not over");
        assert_eq!(h.turn(true), LATER, "a drag of the strip");
        assert_eq!(h.turn(false), GIVE_BACK);
    }

    #[test]
    fn losing_activation_first_leaves_the_keyboard_where_it_went() {
        let mut h = Handback::default();
        h.focused(true);
        assert_eq!(h.focused(false), Steps { focusable: Some(false), ..NOTHING }, "the user clicked elsewhere meanwhile");
        assert_eq!(h.turn(false), NOTHING);
    }

    /// Typing, then Enter: the keyboard is kept, then given back once
    /// Enter's key or click is over.
    fn type_then_enter(h: &mut Handback) {
        assert!(h.is_typing());
        assert_eq!(h.turn(false), NOTHING, "typing: the keyboard stays");
        assert_eq!(h.typing(false), DONE, "Enter");
        assert!(!h.is_typing());
        assert_eq!(h.turn(true), LATER);
        assert_eq!(h.turn(false), GIVE_BACK);
        assert_eq!(h.turn(false), NOTHING, "once");
    }

    #[test]
    fn a_press_in_the_field_then_the_activation() {
        let mut h = Handback::default();
        assert_eq!(h.typing(true), TAKE);
        assert_eq!(h.took(true), NOTHING);
        assert_eq!(h.focused(true), NOTHING, "activated to type: nothing to give back");
        type_then_enter(&mut h);
    }

    #[test]
    fn a_press_in_the_field_and_no_activation_event_at_all() {
        let mut h = Handback::default();
        h.typing(true);
        assert_eq!(h.took(true), NOTHING, "in front: that is the activation");
        type_then_enter(&mut h);
    }

    #[test]
    fn the_activation_then_a_press_in_the_field() {
        let mut h = Handback::default();
        assert_eq!(h.focused(true), NEXT_TURN, "a click activated the window first");
        assert_eq!(h.typing(true), TAKE);
        assert_eq!(h.took(true), NOTHING);
        assert_eq!(h.turn(false), NOTHING, "the activation's hand-back is gone: typing");
        type_then_enter(&mut h);
    }

    #[test]
    fn the_activation_arrives_after_the_press_was_taken() {
        let mut h = Handback::default();
        h.typing(true);
        h.took(true);
        assert_eq!(h.focused(true), NOTHING, "a late activation event while typing");
        assert_eq!(h.focused(true), NOTHING, "and its repeat");
        type_then_enter(&mut h);
    }

    #[test]
    fn windows_refusing_the_keyboard_ends_the_typing() {
        let mut h = Handback::default();
        h.typing(true);
        assert_eq!(h.took(false), ENDED, "set_focus failed");
        assert!(!h.is_typing());
        assert_eq!(h.typing(false), NOTHING, "the field's line:done after the blur");
        assert_eq!(h.turn(false), NOTHING, "nothing to give back");
        // The next click on the droid is as before.
        assert_eq!(h.focused(true), NEXT_TURN);
        assert_eq!(h.turn(false), GIVE_BACK);
    }

    #[test]
    fn losing_activation_before_the_keyboard_was_taken_ends_the_typing() {
        let mut h = Handback::default();
        h.typing(true);
        assert_eq!(h.focused(false), ENDED, "a stale or real loss while asking");
        assert_eq!(h.took(true), NOTHING, "too late: the typing is over");
        assert!(!h.is_typing());
    }

    #[test]
    fn alt_tab_away_while_typing_ends_it_and_a_click_back_keeps_no_keyboard() {
        let mut h = Handback::default();
        h.typing(true);
        h.took(true);
        assert_eq!(h.focused(false), ENDED, "Alt+Tab to another app");
        assert!(!h.is_typing());
        assert_eq!(h.typing(false), NOTHING, "the page's line:done after it");
        assert_eq!(h.turn(false), NOTHING, "the keyboard stays where it went");
        assert_eq!(h.focused(true), NEXT_TURN, "a click on the droid later");
        assert_eq!(h.turn(true), LATER);
        assert_eq!(h.turn(false), GIVE_BACK, "not kept: no typing");
    }

    #[test]
    fn a_strip_drag_while_typing() {
        let mut h = Handback::default();
        h.typing(true);
        h.took(true);
        // The field keeps focus during the drag: typing goes on.
        assert_eq!(h.turn(true), NOTHING);
        assert!(h.is_typing());
        // The press on the strip blurs the field: done typing, mid-drag.
        assert_eq!(h.typing(false), DONE);
        assert_eq!(h.turn(true), LATER, "the drag is not over");
        assert_eq!(h.turn(false), GIVE_BACK);
    }

    #[test]
    fn a_stale_done_or_a_second_press_changes_nothing() {
        let mut h = Handback::default();
        assert_eq!(h.typing(false), NOTHING, "done with no typing");
        h.typing(true);
        assert_eq!(h.typing(true), NOTHING, "a second press while asking");
        h.took(true);
        assert_eq!(h.typing(true), NOTHING, "a second press while typing");
        assert!(h.is_typing());
        assert_eq!(h.took(true), NOTHING, "a second answer");
    }
}
