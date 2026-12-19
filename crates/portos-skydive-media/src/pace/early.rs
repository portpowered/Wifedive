//! Holding a change composed too early to show a click or a key press (`video_hold_early_changes`).
//!
//! The server moves the pointer onto its target a few milliseconds before it clicks, as a move of
//! its own. Capture draws the pointer into the pictures, so the move's picture is a change: it
//! arrives about a refresh later and, sent, takes the `1/max_fps` slot, and the click's result,
//! a refresh or two after it, waits up to a whole slot for the next one.
//!
//! So, from a click or key press on, a change that cannot show it does not take the slot: one
//! composed before the press, or, when a pointer move came before the press, before half a
//! refresh past the composite that first drew the pointer (it may come after the press). It is
//! held, the newest held picture replacing older ones as always, and goes out:
//!
//! - when a picture that can show the press arrives (with the avatar shown, once a reading shows a
//!   changed tile in one: a picture that only the avatar redrew is not the response): that picture
//!   then goes out the moment it arrives once `1/max_fps` has passed, with the slot free;
//! - `hold_steady_ms` after the first press since the last frame went out, whatever came, and never
//!   later than `hold_steady_ms` past the steady slot after that frame: a click with no visible
//!   effect holds the pointer's picture no longer than it holds a steady frame;
//! - when the press's prediction would expire ([`EXPECT_REFRESHES`] past the composite).
//!
//! A press inside the window of the one before keeps that window, and a picture that answered one
//! press is never held for the next, so a run of presses keeps the frames coming. The hold is off
//! with `hold_steady_ms` 0, and while the refresh grid is not known (variable refresh, or the first
//! pictures of a call). The pacer hears a press only when it is injected: a pointer picture that
//! arrived before that, with the slot free, has gone out already. The executor runs one command
//! at a time, so it cannot say at the move that a click follows; in the simulator, hearing the
//! press at the move instead changes the answer's wait by under 0.1 ms.
use super::{CLASSIFY_WAIT_NS, EXPECT_REFRESHES, FramePacer};
use crate::clock::MonoTime;

/// The hold's state: whether it is on, and the press it waits for.
#[derive(Debug, Clone, Copy, Default)]
pub(super) struct Early {
    on: bool,
    /// The press being waited for, if one is.
    window: Option<Window>,
    /// The first click or key press since the last sent frame.
    press_since_sent: Option<MonoTime>,
    /// The newest picture whose change reading came.
    last_read: Option<MonoTime>,
    /// The latest picture that ended a hold as a press's answer: it, and anything older, is never
    /// held for a later press (a run of presses would hold every answer for the next one).
    answered: Option<MonoTime>,
    /// The latest pointer move the executor injected.
    last_move: Option<MonoTime>,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    /// Pictures composed before this cannot show the press.
    before: MonoTime,
    /// The hold ends here whatever comes.
    until: MonoTime,
}

impl Early {
    pub(super) fn new(on: bool) -> Self {
        Self { on, ..Self::default() }
    }

    /// A frame went out.
    pub(super) fn sent(&mut self) {
        self.press_since_sent = None;
    }

    /// The hold is over at `now`.
    pub(super) fn expire(&mut self, now: MonoTime) {
        if self.window.is_some_and(|w| now >= w.until) {
            self.window = None;
        }
    }

    /// A picture composed at `composed` that can show the press, if it arrives after it, ends the
    /// hold: on arrival (`changed`: `None`) without the avatar, once its reading shows a changed
    /// tile (`Some(true)`) with it.
    pub(super) fn seen(&mut self, composed: MonoTime, changed: Option<bool>, classify: bool) {
        if changed.is_some() {
            self.last_read = self.last_read.max(Some(composed));
        }
        let response = if classify { changed == Some(true) } else { changed.is_none() };
        if response && self.window.is_some_and(|w| composed >= w.before) {
            self.window = None;
            self.answered = Some(composed);
        }
    }
}

impl FramePacer {
    /// The executor injected a pointer move at `at`: an input step ([`Self::input_step`]) whose
    /// picture, the pointer drawn on the next composite, cannot show a click that follows it.
    pub fn input_move(&mut self, at: MonoTime) {
        self.input_step(at);
        self.early.last_move = self.early.last_move.max(Some(at));
    }

    /// A click or key press injected at `at`: from now on, changes composed too early to show it
    /// are held (see the module docs). Nothing when the rule or the steady hold is off, or the
    /// refresh grid is unknown; a press inside the last one's window keeps that window.
    pub(super) fn hold_early(&mut self, at: MonoTime) {
        let since = *self.early.press_since_sent.get_or_insert(at);
        if !self.early.on || self.hold_steady == 0 || self.early.window.is_some_and(|w| at < w.before) {
            return;
        }
        let Some(next) = self.refresh.next_composite(at) else { return };
        let t = self.refresh.period;
        // Composed before the press, or the pointer of a move before it (on the first composite
        // after the move, maybe after the press too): half a refresh past it, for the stamps' jitter.
        let pointer = self.early.last_move.filter(|&m| m <= at).and_then(|m| self.refresh.next_composite(m));
        let before = pointer.map_or(at, |p| at.max(p.add_ns(t / 2)));
        // Never longer than a steady frame is held: the hold past the slot after the last frame.
        let steady = self.last_sent.map_or(MonoTime(u64::MAX), |last| last.add_ns(self.base_gap + self.hold_steady));
        let until = since.add_ns(self.hold_steady).min(steady).min(next.add_ns(t * EXPECT_REFRESHES));
        self.early.window = Some(Window { before, until });
    }
    /// Until when the held picture composed at `composed` (arrived at `arrived`) waits for a
    /// press's response, if it does: to the end of the hold if it is too early to show the press,
    /// or with the avatar shown and its reading still (only the avatar changed); for its reading,
    /// up to [`CLASSIFY_WAIT_NS`], if that has not come.
    pub(super) fn early_until(&self, composed: MonoTime, arrived: MonoTime) -> Option<MonoTime> {
        let w = self.early.window.filter(|_| self.early.answered.is_none_or(|a| composed > a))?;
        if composed < w.before || (self.classify && self.early.last_read.is_some_and(|r| r >= composed)) {
            Some(w.until)
        } else if self.classify {
            Some(arrived.add_ns(CLASSIFY_WAIT_NS).min(w.until))
        } else {
            None
        }
    }
}
