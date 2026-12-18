//! What class of real input a low-level hook event is (core spec §5.2, the reference's rule; wire
//! Task 17). Plain Rust, so it is tested on every system; the monitor feeds it on the hook thread.
//!
//! | Scope | Hook events | Kind |
//! |---|---|---|
//! | `Pointer` | mouse movement with no button held | `Motion` |
//! | `Keyboard` | key down and key up, modifier keys included | `Down`, `Up` |
//! | `All` | mouse button down and up (left, right, middle, X buttons) | `Down`, `Up` |
//! | `All` | movement while a button is held (a drag), the wheel, gestures | `Motion` |
//!
//! `Down` and `Up` are edges: the core counts them to know what the user holds, so the classifier
//! reports a key or button going down once and coming up once. A key's auto-repeat is not an edge
//! and is not reported (the key is already held, so its scope stays pending); a button pressed
//! again without an up the hook saw is reported as `All` `Motion`, and an up for something the
//! classifier never saw go down is not an edge either. Every one of them still bumps the epoch.
//! So a key held down reports one `Down` and nothing more until its `Up`: the core's `latest` for
//! `Keyboard` does not advance while the key auto-repeats (to compare with O-S8 at M3).
//!
//! The hooks can miss an event: Windows removes a hook that answers too slowly, and input on the
//! secure desktop never reaches it. So the classifier is reconciled with the OS's own key state
//! ([`KeyState`]): seeded from it when the hooks are installed (a drag already under way is
//! `All`), and asked about every held key and button on a timer, so a missed up is released
//! ([`Classifier::seed`], [`Classifier::reconcile`]).

use crate::edge::{Kind, Scope};

/// One event as a low-level hook sees it, before it is classed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HookEvent {
    /// `WM_MOUSEMOVE`.
    MouseMove,
    /// A mouse button went down: [`Button`] 0 left, 1 right, 2 middle, 3 X1, 4 X2.
    ButtonDown(Button),
    ButtonUp(Button),
    /// `WM_MOUSEWHEEL`, `WM_MOUSEHWHEEL`, or any other mouse event (a gesture).
    Wheel,
    /// `WM_KEYDOWN`, `WM_SYSKEYDOWN`, with the virtual-key code.
    KeyDown(u8),
    /// `WM_KEYUP`, `WM_SYSKEYUP`.
    KeyUp(u8),
}

/// A mouse button by its place: 0 left, 1 right, 2 middle, 3 X1, 4 X2.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Button(pub u8);

/// Whether the OS holds a key or button down now (`GetAsyncKeyState`; a test's fake).
pub trait KeyState {
    fn key_down(&self, vk: u8) -> bool;
    fn button_down(&self, b: Button) -> bool;
}

/// The mouse buttons there are: left, right, middle, X1, X2.
const BUTTONS: u8 = 5;
/// Bits in one word of the key set.
const WORD_BITS: u8 = 64;
/// Words in the key set: 256 virtual-key codes.
const KEY_WORDS: usize = 4;

/// Virtual-key codes the seed skips: the mouse buttons (seeded as [`Button`]s) and the
/// either-side modifiers `VK_SHIFT`, `VK_CONTROL`, `VK_MENU` (the hook reports the left and right
/// keys, which are seeded on their own).
const fn seeds_key(vk: u8) -> bool {
    !matches!(vk, 0 | 0x01 | 0x02 | 0x04 | 0x05 | 0x06 | 0x10 | 0x11 | 0x12 | 0xFF)
}

/// Generic Shift/Ctrl/Alt and both sides of each modifier, including Windows.
pub(crate) fn modifier_down(down: impl Fn(u8) -> bool) -> bool {
    (0x10..=0x12).any(&down) || crate::chord::SHORTCUT_MODIFIERS.into_iter().any(|(_, sides)| sides.into_iter().any(&down))
}

/// What the user holds down, as far as the hooks have seen. Lives on the hook thread.
#[derive(Debug, Clone, Default)]
pub struct Classifier {
    /// One bit per [`Button`].
    buttons: u8,
    /// One bit per virtual-key code.
    keys: [u64; KEY_WORDS],
    /// A session control stays outside the guard through repeats and its matching up.
    control: Option<u8>,
}

impl Classifier {
    #[must_use]
    pub const fn new() -> Self {
        Self { buttons: 0, keys: [0; KEY_WORDS], control: None }
    }

    /// Offer a fresh, unmodified physical down to the session before bumping the epoch.
    /// Returning true skips only the guard's report. Windows still receives the event.
    pub fn session_control(&mut self, event: HookEvent, accept: impl FnOnce(u8) -> bool) -> bool {
        match event {
            HookEvent::KeyUp(vk) if self.control == Some(vk) => {
                self.control = None;
                true
            }
            HookEvent::KeyDown(vk) if self.control == Some(vk) => true,
            HookEvent::KeyDown(vk) if !self.holds_key(vk) && !modifier_down(|key| self.holds_key(key)) && accept(vk) => {
                self.control = Some(vk);
                true
            }
            _ => false,
        }
    }

    /// Classes `e` and records what it holds; `None` for an event that is no edge and no motion
    /// (a key's auto-repeat, an up the classifier never saw go down).
    pub fn class(&mut self, e: HookEvent) -> Option<(Scope, Kind)> {
        match e {
            HookEvent::MouseMove if self.buttons != 0 => Some((Scope::All, Kind::Motion)),
            HookEvent::MouseMove => Some((Scope::Pointer, Kind::Motion)),
            HookEvent::Wheel => Some((Scope::All, Kind::Motion)),
            HookEvent::ButtonDown(b) => Some((Scope::All, if self.set_button(b, true) { Kind::Down } else { Kind::Motion })),
            HookEvent::ButtonUp(b) => Some((Scope::All, if self.set_button(b, false) { Kind::Up } else { Kind::Motion })),
            HookEvent::KeyDown(vk) => self.set_key(vk, true).then_some((Scope::Keyboard, Kind::Down)),
            HookEvent::KeyUp(vk) => self.set_key(vk, false).then_some((Scope::Keyboard, Kind::Up)),
        }
    }

    /// The edge `e` made could not be reported: forget it, so the core and the classifier still
    /// agree on what is held (a lost down is never followed by an up; a lost up leaves the key
    /// held until its next up is reported).
    pub fn undo(&mut self, e: HookEvent) {
        match e {
            HookEvent::ButtonDown(b) => {
                self.set_button(b, false);
            }
            HookEvent::ButtonUp(b) => {
                self.set_button(b, true);
            }
            HookEvent::KeyDown(vk) => {
                self.set_key(vk, false);
            }
            HookEvent::KeyUp(vk) => {
                self.set_key(vk, true);
            }
            HookEvent::MouseMove | HookEvent::Wheel => {}
        }
    }

    /// Holds what `os` holds now, and reports each as a `Down` edge through `send` (true if it
    /// was delivered; a down that was not is forgotten, as [`Classifier::undo`] does). Called once,
    /// when the hooks are installed.
    pub fn seed(&mut self, os: &dyn KeyState, mut send: impl FnMut(Scope, Kind) -> bool) {
        for b in (0..BUTTONS).map(Button) {
            if os.button_down(b) && self.set_button(b, true) && !send(Scope::All, Kind::Down) {
                self.set_button(b, false);
            }
        }
        for vk in (0..=u8::MAX).filter(|&vk| seeds_key(vk)) {
            if os.key_down(vk) && self.set_key(vk, true) && !send(Scope::Keyboard, Kind::Down) {
                self.set_key(vk, false);
            }
        }
    }

    /// Releases what the classifier holds and `os` says is up (an up the hooks missed), each
    /// reported as an `Up` edge through `send`. One that was not delivered stays held, for the
    /// next call. Returns how many were released.
    pub fn reconcile(&mut self, os: &dyn KeyState, mut send: impl FnMut(Scope, Kind) -> bool) -> u64 {
        self.control = self.control.filter(|&vk| os.key_down(vk));
        let mut released = 0;
        for b in (0..BUTTONS).map(Button) {
            if self.holds_button(b) && !os.button_down(b) && send(Scope::All, Kind::Up) {
                self.set_button(b, false);
                released += 1;
            }
        }
        for vk in 0..=u8::MAX {
            if self.holds_key(vk) && !os.key_down(vk) && send(Scope::Keyboard, Kind::Up) {
                self.set_key(vk, false);
                released += 1;
            }
        }
        released
    }

    const fn holds_button(&self, b: Button) -> bool {
        b.0 < BUTTONS && self.buttons & (1 << b.0) != 0
    }

    const fn holds_key(&self, vk: u8) -> bool {
        self.keys[(vk / WORD_BITS) as usize] & (1 << (vk % WORD_BITS)) != 0
    }

    /// Whether a physical key or button has already been reported down.
    #[must_use]
    pub fn holding(&self) -> bool {
        self.buttons != 0 || self.keys.iter().any(|&word| word != 0)
    }

    /// Whether any button is held.
    #[must_use]
    pub const fn dragging(&self) -> bool {
        self.buttons != 0
    }

    /// Sets the button's bit; true if that changed it (an edge).
    fn set_button(&mut self, b: Button, down: bool) -> bool {
        let Some(bit) = 1u8.checked_shl(u32::from(b.0)) else { return false };
        let was = self.buttons & bit != 0;
        self.buttons = if down { self.buttons | bit } else { self.buttons & !bit };
        was != down
    }

    /// Sets the key's bit; true if that changed it (an edge).
    fn set_key(&mut self, vk: u8, down: bool) -> bool {
        let Some(word) = self.keys.get_mut(usize::from(vk / WORD_BITS)) else { return false };
        let bit = 1u64 << (vk % WORD_BITS);
        let was = *word & bit != 0;
        *word = if down { *word | bit } else { *word & !bit };
        was != down
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const LEFT: Button = Button(0);
    const RIGHT: Button = Button(1);
    const SHIFT: u8 = 0xA0;
    const A: u8 = 0x41;

    /// The OS's key state, as a test sets it.
    #[derive(Default)]
    struct Os {
        buttons: u8,
        keys: Vec<u8>,
    }

    impl KeyState for Os {
        fn key_down(&self, vk: u8) -> bool {
            self.keys.contains(&vk)
        }

        fn button_down(&self, b: Button) -> bool {
            self.buttons & (1 << b.0) != 0
        }
    }

    /// A `send` that records what it was given and delivers while `room` lasts.
    fn sender(sent: &mut Vec<(Scope, Kind)>, mut room: usize) -> impl FnMut(Scope, Kind) -> bool + '_ {
        move |scope, kind| {
            let ok = room > 0;
            if ok {
                room -= 1;
                sent.push((scope, kind));
            }
            ok
        }
    }

    #[test]
    fn a_missed_control_release_never_sends_a_guard_up_or_masks_the_next_press() {
        let mut classifier = Classifier::new();
        assert!(classifier.session_control(HookEvent::KeyDown(A), |_| true));
        assert_eq!(classifier.reconcile(&Os { keys: vec![A], ..Os::default() }, |_, _| unreachable!()), 0);
        assert!(classifier.session_control(HookEvent::KeyDown(A), |_| false));
        assert_eq!(classifier.reconcile(&Os::default(), |_, _| unreachable!()), 0);
        assert!(!classifier.session_control(HookEvent::KeyDown(A), |_| false));
        assert_eq!(classifier.class(HookEvent::KeyDown(A)), Some((Scope::Keyboard, Kind::Down)));
    }

    #[test]
    fn the_table() {
        let mut c = Classifier::new();
        assert_eq!(c.class(HookEvent::MouseMove), Some((Scope::Pointer, Kind::Motion)));
        assert_eq!(c.class(HookEvent::Wheel), Some((Scope::All, Kind::Motion)));
        assert_eq!(c.class(HookEvent::KeyDown(SHIFT)), Some((Scope::Keyboard, Kind::Down)), "a modifier is a key");
        assert_eq!(c.class(HookEvent::KeyUp(SHIFT)), Some((Scope::Keyboard, Kind::Up)));
        assert_eq!(c.class(HookEvent::ButtonDown(LEFT)), Some((Scope::All, Kind::Down)));
        assert!(c.dragging());
        assert_eq!(c.class(HookEvent::MouseMove), Some((Scope::All, Kind::Motion)), "a drag");
        assert_eq!(c.class(HookEvent::ButtonUp(LEFT)), Some((Scope::All, Kind::Up)));
        assert_eq!(c.class(HookEvent::MouseMove), Some((Scope::Pointer, Kind::Motion)));
        for b in 2..5 {
            assert_eq!(c.class(HookEvent::ButtonDown(Button(b))), Some((Scope::All, Kind::Down)), "middle and X buttons");
            assert_eq!(c.class(HookEvent::ButtonUp(Button(b))), Some((Scope::All, Kind::Up)));
        }
    }

    #[test]
    fn edges_are_reported_once() {
        let mut c = Classifier::new();
        assert_eq!(c.class(HookEvent::KeyDown(0x41)), Some((Scope::Keyboard, Kind::Down)));
        assert_eq!(c.class(HookEvent::KeyDown(0x41)), None, "auto-repeat is no edge");
        assert_eq!(c.class(HookEvent::KeyUp(0x41)), Some((Scope::Keyboard, Kind::Up)));
        assert_eq!(c.class(HookEvent::KeyUp(0x41)), None, "an up never seen down");
        assert_eq!(c.class(HookEvent::KeyUp(0xFF)), None);
        assert_eq!(c.class(HookEvent::ButtonUp(RIGHT)), Some((Scope::All, Kind::Motion)), "a button up never seen down");
        assert_eq!(c.class(HookEvent::ButtonDown(RIGHT)), Some((Scope::All, Kind::Down)));
        assert_eq!(c.class(HookEvent::ButtonDown(RIGHT)), Some((Scope::All, Kind::Motion)), "a missed up");
        assert_eq!(c.class(HookEvent::ButtonUp(RIGHT)), Some((Scope::All, Kind::Up)));
        assert_eq!(c.class(HookEvent::ButtonDown(Button(9))), Some((Scope::All, Kind::Motion)), "no such button");
    }

    #[test]
    fn an_edge_that_was_not_reported_is_forgotten() {
        let mut c = Classifier::new();
        c.class(HookEvent::ButtonDown(LEFT));
        c.undo(HookEvent::ButtonDown(LEFT));
        assert!(!c.dragging());
        assert_eq!(c.class(HookEvent::ButtonUp(LEFT)), Some((Scope::All, Kind::Motion)), "no up for a lost down");
        c.class(HookEvent::KeyDown(SHIFT));
        c.class(HookEvent::KeyUp(SHIFT));
        c.undo(HookEvent::KeyUp(SHIFT));
        assert_eq!(c.class(HookEvent::KeyDown(SHIFT)), None, "still held after a lost up");
        assert_eq!(c.class(HookEvent::KeyUp(SHIFT)), Some((Scope::Keyboard, Kind::Up)));
    }

    #[test]
    fn a_drag_under_way_at_install_is_all() {
        let os = Os { buttons: 1, keys: vec![SHIFT, 0x10] };
        let mut c = Classifier::new();
        let mut sent = Vec::new();
        c.seed(&os, sender(&mut sent, usize::MAX));
        assert_eq!(sent, [(Scope::All, Kind::Down), (Scope::Keyboard, Kind::Down)], "one down each; VK_SHIFT is not seeded");
        assert_eq!(c.class(HookEvent::MouseMove), Some((Scope::All, Kind::Motion)), "the drag goes on");
        assert_eq!(c.class(HookEvent::KeyDown(SHIFT)), None, "already held");
        assert_eq!(c.class(HookEvent::ButtonUp(LEFT)), Some((Scope::All, Kind::Up)));
        assert_eq!(c.class(HookEvent::MouseMove), Some((Scope::Pointer, Kind::Motion)));
        let mut lost = Classifier::new();
        lost.seed(&os, sender(&mut Vec::new(), 0));
        assert!(!lost.dragging(), "a seed that was not delivered is forgotten");
    }

    #[test]
    fn a_missed_up_is_released_at_the_next_tick() {
        let mut c = Classifier::new();
        c.class(HookEvent::ButtonDown(RIGHT));
        c.class(HookEvent::KeyDown(A));
        c.class(HookEvent::KeyDown(SHIFT));
        let os = Os { buttons: 0, keys: vec![SHIFT] };
        let mut sent = Vec::new();
        assert_eq!(c.reconcile(&os, sender(&mut sent, 1)), 1, "room for one");
        assert_eq!(sent, [(Scope::All, Kind::Up)]);
        assert!(!c.dragging());
        sent.clear();
        assert_eq!(c.reconcile(&os, sender(&mut sent, usize::MAX)), 1, "the one that did not fit, at the next tick");
        assert_eq!(sent, [(Scope::Keyboard, Kind::Up)]);
        assert_eq!(c.class(HookEvent::KeyUp(A)), None, "released already");
        assert_eq!(c.class(HookEvent::KeyDown(SHIFT)), None, "the OS still holds shift");
        assert_eq!(c.reconcile(&os, sender(&mut Vec::new(), usize::MAX)), 0);
    }
}
