//! Holding a change composed too early to show a click or a key press (`video_hold_early_changes`).
//!
//! The server moves the pointer onto its target a few milliseconds before it clicks, as a move of
//! its own. Capture draws the pointer into the pictures, so the move's picture is a change: it
//! arrives about a refresh later and, sent, takes the `1/max_fps` slot, and the click's result,
//! a refresh or two after it, waits up to a whole slot for the next one.
//!
//! So, from a click or key press on, a change that cannot show it does not take the slot: one
//! composed before the press, or the pointer's picture when a move came before the press. That is
//! the first change composed at or after the move (with the avatar shown, the first whose reading
//! shows more than the avatar), within [`POINTER_REFRESHES`] refreshes of it (of the learned grid,
//! else of the display mode's refresh), as it comes: when the compositor sampled the cursor, and
//! so which composite drew it (perhaps one after the press), is not known in advance. A move onto
//! where the pointer already is draws nothing and is not noted as one. The pointer's picture is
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
//! A frame that must be an IDR (a new size, a new encoder, a PLI) carries the held picture, so it
//! too can wait up to `hold_steady_ms` for the press's answer.
//!
//! A press inside the window of the one before keeps that window, and a picture that answered one
//! press is never held for the next, so a run of presses keeps the frames coming. The hold is off
//! with `hold_steady_ms` 0; it needs no stable refresh grid. A move that is heard after the press
//! it came before (both noted between two steps) still marks its pointer's picture. The pacer hears
//! a press only when it is injected: a pointer picture that arrived before that, with the slot
//! free, has gone out already. The executor runs one command at a time, so it cannot say at the
//! move that a click follows; in the simulator, hearing the press at the move instead changes the
//! answer's wait by under 0.1 ms.

use super::{CLASSIFY_WAIT_NS, EXPECT_REFRESHES, FramePacer, MAX_REFRESH_NS, MIN_REFRESH_NS};
use crate::clock::MonoTime;

/// The pointer is drawn on a composite at most this many refreshes after the move.
pub(super) const POINTER_REFRESHES: u64 = 2;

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
    /// The composition of that move's picture, once it arrived.
    pointer: Option<MonoTime>,
    /// No picture composed after that move arrived yet.
    awaiting: bool,
    /// How long after that move its pointer's picture may be composed ([`FramePacer::pointer_span`]).
    span: u64,
    /// The display mode's refresh period, if known.
    nominal: Option<u64>,
}

#[derive(Debug, Clone, Copy)]
struct Window {
    /// The press waited for.
    press: MonoTime,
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

    /// A pointer move injected at `at`: its picture is the next change, if within `span`.
    fn moved(&mut self, at: MonoTime, span: u64) {
        if self.last_move.is_none_or(|m| m < at) {
            self.last_move = Some(at);
            self.pointer = None;
            self.awaiting = true;
            self.span = span;
        }
    }

    /// Whether the picture composed at `composed` may yet be the pointer of a move before the
    /// press waited for: no change after that move has come.
    fn maybe_pointer(&self, composed: MonoTime) -> bool {
        let press = self.window.map(|w| w.press);
        self.last_move
            .filter(|&m| self.awaiting && press.is_some_and(|p| m <= p))
            .is_some_and(|m| composed >= m && composed.since(m) <= self.span)
    }

    /// The picture composed at `composed` arrived (`changed`: `None`) or was read. A change is one
    /// that arrived without the avatar, or whose reading shows a changed tile (`Some(true)`) with
    /// it (a picture only the avatar redrew is not). The first change composed after a move is its
    /// pointer's if within the move's span of it, and holds with the press it came before. A later
    /// one, if it comes after the press, can show it and ends the hold.
    pub(super) fn seen(&mut self, composed: MonoTime, changed: Option<bool>, classify: bool) {
        if changed.is_some() {
            self.last_read = self.last_read.max(Some(composed));
        }
        let change = if classify { changed == Some(true) } else { changed.is_none() };
        if !change {
            return;
        }
        if let Some(m) = self.last_move.filter(|&m| self.awaiting && composed >= m) {
            self.awaiting = false;
            if composed.since(m) <= self.span {
                self.pointer = Some(composed);
                if let Some(w) = self.window.as_mut().filter(|w| m <= w.press) {
                    w.before = w.before.max(composed.add_ns(1));
                }
            }
        }
        if self.window.is_some_and(|w| composed >= w.before) {
            self.window = None;
            self.answered = Some(composed);
        }
    }
}
impl FramePacer {
    /// The executor injected a pointer move at `at`: an input step ([`Self::input_step`]) whose
    /// picture, the pointer drawn on a composite soon after, cannot show a click that follows it.
    pub fn input_move(&mut self, at: MonoTime) {
        self.input_step(at);
        self.early.moved(at, self.pointer_span());
    }

    /// The display mode's refresh period (`None`: not known), which bounds the pointer's span
    /// while the refresh grid is not learned.
    pub fn nominal_refresh(&mut self, period_ns: Option<u64>) {
        self.early.nominal = period_ns.filter(|&t| (MIN_REFRESH_NS..=MAX_REFRESH_NS).contains(&t));
    }

    /// How long after a move its pointer's picture may be composed: [`POINTER_REFRESHES`] of the
    /// learned refresh grid, else of the display mode's refresh, else of the slowest refresh.
    pub(super) fn pointer_span(&self) -> u64 {
        let t = if self.refresh.stable() { Some(self.refresh.period) } else { self.early.nominal };
        POINTER_REFRESHES * t.unwrap_or(MAX_REFRESH_NS)
    }

    /// A click or key press injected at `at`: from now on, changes composed too early to show it
    /// are held (see the module docs). Nothing when the rule or the steady hold is off; a press
    /// inside the last one's window keeps that window.
    pub(super) fn hold_early(&mut self, at: MonoTime) {
        let since = *self.early.press_since_sent.get_or_insert(at);
        if !self.early.on || self.hold_steady == 0 || self.early.window.is_some_and(|w| at < w.before) {
            return;
        }
        // Composed before the press, or the pointer of a move before it, if that arrived already.
        let pointer = self.early.pointer.filter(|_| self.early.last_move.is_some_and(|m| m <= at));
        let before = pointer.map_or(at, |p| at.max(p.add_ns(1)));
        // Never longer than a steady frame is held: the hold past the slot after the last frame.
        let steady = self.last_sent.map_or(MonoTime(u64::MAX), |last| last.add_ns(self.base_gap + self.hold_steady));
        let mut until = since.add_ns(self.hold_steady).min(steady);
        if let Some(next) = self.refresh.next_composite(at) {
            until = until.min(next.add_ns(self.refresh.period * EXPECT_REFRESHES));
        }
        self.early.window = Some(Window { press: at, before, until });
    }

    /// Until when the held picture composed at `composed` (arrived at `arrived`) waits for a
    /// press's response, if it does: to the end of the hold if it is too early to show the press,
    /// or with the avatar shown and its reading still (only the avatar changed); for its reading,
    /// up to [`CLASSIFY_WAIT_NS`], if that has not come. An action's first picture that can show
    /// the press skips its reading as always (`after_action_ms`), unless it may be the pointer of
    /// the move before the press, which only its reading tells: it waits for that, then is held if
    /// it is the pointer and goes out if it is not.
    pub(super) fn early_until(&self, composed: MonoTime, arrived: MonoTime) -> Option<MonoTime> {
        let w = self.early.window.filter(|_| self.early.answered.is_none_or(|a| composed > a))?;
        let unread = self.early.last_read.is_none_or(|r| r < composed);
        let action = self.action_picture == Some(composed) && !(unread && self.early.maybe_pointer(composed));
        if composed < w.before {
            Some(w.until)
        } else if !self.classify || action {
            None
        } else if self.early.last_read.is_some_and(|r| r >= composed) {
            Some(w.until)
        } else {
            Some(arrived.add_ns(CLASSIFY_WAIT_NS).min(w.until))
        }
    }
}
