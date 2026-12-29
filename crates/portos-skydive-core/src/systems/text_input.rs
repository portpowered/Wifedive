//! Text input (C15): text the user typed or spoke goes out as `input.text.append`; the server's
//! `input.accepted` receipts are matched to it (spec 5.9).
//!
//! The submission id is the message's event id, which phase C assigns: the schedule tells Text
//! Input through [`TextInput::submitted`] after it encodes each `input.text.append`.

use crate::bounded::{ArenaRef, TextRef};
use crate::check::Violation;
use crate::effects::{Effect, Outbox};
use crate::ids::{Epoch, EventId, IdStr, compact_event_id};
use crate::input::bus::{CloseLane, CloseReason};
use crate::input::views::{Phase, Views};
use crate::time::{MonoTime, NS_PER_S, Now};
use crate::wire::types::{Delivery, Out, SubmissionKey, SubmissionTask, TEXT_SUBMISSIONS, TaskChanges, TaskQuery, TextSource};
use core::num::NonZeroU32;

/// The longest text one `input.text.append` carries, in UTF-8 bytes, the display sentence included.
pub const TEXT_MAX: usize = skydive_protocol::webrtc::DATA_CHANNEL_TEXT_MAX_BYTES;
/// Submissions waiting for their receipt; the oldest is forgotten when a fifth goes out.
pub const PENDING_CAP: usize = TEXT_SUBMISSIONS;
/// Stop showing Thinking even if the server never sends a command or task update.
pub const THINKING_TIMEOUT_NS: u64 = 30 * NS_PER_S;
/// What we add to the model's context after the display changed (our own wording): earlier actions
/// may already have landed, so check before repeating one, use the new picture's coordinates, and
/// carry on without remarking on the change.
pub const DISPLAY_CHANGED: &str = "The screen you see has changed to a different display. Some earlier actions may already have \
     happened: check the new picture before repeating any of them, and use only its coordinates. Carry on with the open tasks \
     without commenting on the change.";
/// What joins the user's text and [`DISPLAY_CHANGED`]. The reference appends the sentence to the
/// submission's context; the joiner is our reading, not a recorded byte.
pub const NOTICE_JOIN: &str = "\n\n";

/// Where a user text is when Text Input sees it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum UserBody {
    /// Still held raw: routing has not copied it (only seen outside `Schedule::tick`).
    Held(TextRef),
    /// Copied into this tick's outbox arena.
    Text(ArenaRef),
    /// Empty, longer than [`TEXT_MAX`], or no room in the outbox arena: dropped and counted.
    Empty,
    TooLong,
    NoRoom,
}

/// What Text input owns in phase A.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextInputInput {
    /// `notice`: the text ends with [`DISPLAY_CHANGED`], for the display at that epoch.
    User {
        text: UserBody,
        source: TextSource,
        notice: Option<Epoch>,
    },
    Accepted {
        delivery: Delivery,
        client_event_id: IdStr,
        submission_id: Option<IdStr>,
    },
}

/// The senders `TextInput` may use.
pub struct TextInputPorts<'a> {
    pub close: &'a mut CloseLane,
    pub outbox: &'a mut Outbox,
}

/// `TextInput` receives nothing from other systems.
#[derive(Debug, Default)]
pub struct TextInputInbox;

/// What Text input counted.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TextInputCounters {
    pub sent: u32,
    /// Texts dropped: empty, too long, or no room.
    pub dropped: u32,
    pub accepted: u32,
    /// A receipt whose `submission_id` names a different submission: the text stays pending.
    pub mismatched: u32,
    /// A receipt for a non-text event (a command-results `event_id` with no `submission_id`):
    /// tolerated, never "unexpected" (the piano golden has one).
    pub other_receipts: u32,
    /// A receipt with a `submission_id` for nothing pending.
    pub unexpected: u32,
    /// Pending submissions forgotten because a newer one needed the slot.
    pub forgotten: u32,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct Pending {
    key: SubmissionKey,
    task: Option<SubmissionTask>,
}

pub struct TextInput {
    pending: [Option<Pending>; PENDING_CAP],
    counters: TextInputCounters,
    /// The display epoch last seen; a change sets `display_changed`.
    epoch: Option<Epoch>,
    /// The next text carries [`DISPLAY_CHANGED`].
    display_changed: bool,
    /// Zero when idle. A deadline is always positive, even for a receipt at time zero.
    thinking_until: MonoTime,
    submission: Option<SubmissionKey>,
    task: Option<u64>,
    /// Older task ids were already issued, even when the server upserts them again.
    issued_through: Option<u64>,
    next_submission: NonZeroU32,
    /// Prevents an assembly that arrived before a command or interrupt from restarting Thinking.
    generation: u32,
}

const _: () = assert!(core::mem::size_of::<TextInput>() <= 320);

impl TextInput {
    #[must_use]
    pub const fn new() -> Self {
        Self {
            pending: [None; PENDING_CAP],
            counters: TextInputCounters { sent: 0, dropped: 0, accepted: 0, mismatched: 0, other_receipts: 0, unexpected: 0, forgotten: 0 },
            epoch: None,
            display_changed: false,
            thinking_until: MonoTime(0),
            submission: None,
            task: None,
            issued_through: None,
            next_submission: NonZeroU32::MIN,
            generation: 0,
        }
    }

    pub fn on_input(&mut self, now: Now, input: TextInputInput, ports: &mut TextInputPorts<'_>) {
        match input {
            TextInputInput::User { text: UserBody::Text(text), source, notice } => {
                let len = usize::try_from(text.len).unwrap_or(usize::MAX);
                if (1..=TEXT_MAX).contains(&len) && ports.outbox.push(Effect::Wire(Out::InputText { text, source })).is_ok() {
                    self.counters.sent = self.counters.sent.saturating_add(1);
                    if let Some(epoch) = notice {
                        (self.display_changed, self.epoch) = (false, Some(epoch));
                    }
                } else {
                    self.counters.dropped = self.counters.dropped.saturating_add(1);
                }
            }
            TextInputInput::User { text: UserBody::Held(_) | UserBody::Empty | UserBody::TooLong | UserBody::NoRoom, .. } => {
                self.counters.dropped = self.counters.dropped.saturating_add(1);
            }
            TextInputInput::Accepted { delivery: Delivery::Other, .. } => ports.close.push(CloseReason::ProtocolError),
            TextInputInput::Accepted { delivery: Delivery::InferenceTransport, client_event_id, submission_id } => {
                self.receipt(now.mono, client_event_id, submission_id);
            }
        }
    }

    fn receipt(&mut self, now: MonoTime, client_event_id: IdStr, submission_id: Option<IdStr>) {
        let at = compact_event_id(client_event_id.as_str())
            .and_then(|event| self.pending.iter().position(|p| p.is_some_and(|p| p.key.event == event)));
        let same = submission_id.is_none_or(|s| s == client_event_id);
        match (at, same, submission_id.is_some()) {
            (Some(i), true, _) => {
                // The later ones move up, so the list stays in submission order and a full list
                // forgets the oldest (core Task 8, client walk seed 9).
                let Some(rest) = self.pending.get_mut(i..) else { return };
                let Some(pending) = rest.first_mut().and_then(Option::take) else { return };
                rest.rotate_left(1);
                self.counters.accepted = self.counters.accepted.saturating_add(1);
                if !pending.task.is_some_and(|t| t.done) {
                    self.start_thinking(now, Some(pending.key), pending.task.map(|t| t.id));
                }
            }
            (Some(_), false, _) => self.counters.mismatched = self.counters.mismatched.saturating_add(1),
            (None, _, false) => self.counters.other_receipts = self.counters.other_receipts.saturating_add(1),
            (None, _, true) => self.counters.unexpected = self.counters.unexpected.saturating_add(1),
        }
    }

    /// Phase C sent an `input.text.append` with this event id (its submission id).
    pub fn submitted(&mut self, event: EventId) {
        let Some(event) = compact_event_id(event.as_str()) else { return };
        let pending = Some(Pending { key: SubmissionKey { event, token: self.next_submission }, task: None });
        self.next_submission = NonZeroU32::new(self.next_submission.get().wrapping_add(1)).unwrap_or(NonZeroU32::MIN);
        if let Some(free) = self.pending.iter_mut().find(|p| p.is_none()) {
            *free = pending;
            return;
        }
        self.pending.rotate_left(1);
        if let Some(last) = self.pending.last_mut() {
            *last = pending;
        }
        self.counters.forgotten = self.counters.forgotten.saturating_add(1);
    }

    /// A new display epoch (a display change or a new grant) sets the sentence for the next text.
    pub fn update(&mut self, now: Now, views: &Views<'_>, _inbox: TextInputInbox, _ports: &mut TextInputPorts<'_>) {
        if self.thinking() && (now.mono >= self.thinking_until || views.phase.phase != Phase::Open) {
            self.stop_thinking();
        }
        let epoch = views.context.epoch;
        if self.epoch.is_some_and(|e| e != epoch) {
            self.display_changed = true;
        }
        self.epoch = Some(epoch);
    }

    /// The next text carries [`DISPLAY_CHANGED`]: the display changed since the last text that
    /// carried it, counting a change phase A applied this tick, before phase B sees it.
    #[must_use]
    pub fn notice_due(&self, epoch: Epoch) -> bool {
        self.display_changed || self.epoch.is_some_and(|e| e != epoch)
    }

    #[must_use]
    pub const fn counters(&self) -> TextInputCounters {
        self.counters
    }

    /// Applied in input order so a later receipt in this tick can start a new turn.
    pub(crate) fn stop_thinking(&mut self) {
        self.thinking_until = MonoTime(0);
        self.submission = None;
        self.task = None;
        self.generation = self.generation.wrapping_add(1);
    }

    fn start_thinking(&mut self, now: MonoTime, submission: Option<SubmissionKey>, task: Option<u64>) {
        self.thinking_until = now.saturating_add_ns(THINKING_TIMEOUT_NS);
        self.submission = submission;
        self.task = task;
        self.generation = self.generation.wrapping_add(1);
    }

    pub(crate) const fn generation(&self) -> u32 {
        self.generation
    }

    pub(crate) const fn spoken_task(&self) -> Option<u64> {
        if self.submission.is_none() { self.task } else { None }
    }

    pub(crate) fn task_query(&self) -> TaskQuery {
        TaskQuery {
            pending: self.pending.map(|p| p.map(|p| p.key)),
            pending_tasks: self.pending.map(|p| p.and_then(|p| p.task).map(|t| t.id)),
            accepted: self.submission,
            task: self.task,
            generation: self.generation,
        }
    }

    pub(crate) fn memory_tasks(&mut self, now: MonoTime, changes: &TaskChanges) {
        let allow_spoken = changes.generation == self.generation;
        if self.task.is_some() && changes.completed == self.task {
            self.stop_thinking();
        }
        for &task in changes.submissions.iter().flatten() {
            if let Some(pending) = self.pending.iter_mut().flatten().find(|p| p.key.token == task.token)
                && pending.task.is_none_or(|old| old.id == task.id && !old.done)
            {
                pending.task = Some(task);
            }
            if self.submission.is_some_and(|s| s.token == task.token) && self.task.is_none_or(|known| known == task.id) {
                if task.done {
                    self.stop_thinking();
                } else {
                    self.task = Some(task.id);
                }
            }
        }
        if let Some(spoken) = changes.spoken.filter(|&id| self.issued_through.is_none_or(|last| id > last)) {
            // The first new, unfinished spoken-summary task is the microphone's receipt.
            // An assembly can finish after a newer turn or after a command already arrived.
            if allow_spoken {
                self.start_thinking(now, None, Some(spoken));
            }
            self.issued_through = Some(spoken);
        }
        self.issued_through = self.issued_through.max(changes.next_id.and_then(|id| id.checked_sub(1)));
    }

    #[must_use]
    pub const fn thinking(&self) -> bool {
        self.thinking_until.0 != 0
    }

    /// Only the indicator expires. Pending submissions still wait indefinitely for receipts.
    #[must_use]
    pub const fn deadline(&self) -> Option<MonoTime> {
        if self.thinking() { Some(self.thinking_until) } else { None }
    }

    /// # Errors
    /// A [`Violation`] when one submission id is pending twice, or the pending ids are not packed
    /// at the front in submission order (a hole would make a full list forget a newer id).
    pub fn check(&self) -> Result<(), Violation> {
        for (i, a) in self.pending.iter().enumerate() {
            if let Some(a) = a
                && self.pending.iter().skip(i.saturating_add(1)).flatten().any(|b| b.key.event == a.key.event)
            {
                return Err(Violation::new("text_input", "pending-ids-unique"));
            }
        }
        if self.pending.iter().skip_while(|p| p.is_some()).any(Option::is_some) {
            return Err(Violation::new("text_input", "pending-packed-in-submission-order"));
        }
        Ok(())
    }
}

impl Default for TextInput {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing)]
mod tests {
    use super::*;
    use crate::time::NtpMs;

    struct Rig {
        t: TextInput,
        close: CloseLane,
        out: Outbox,
    }

    fn id(s: &str) -> IdStr {
        IdStr::new(s).unwrap()
    }

    fn events() -> impl Iterator<Item = EventId> {
        let mut ids = crate::ids::EventIds::new(7);
        core::iter::from_fn(move || Some(ids.next_id()))
    }
    const NOW: Now = Now { mono: MonoTime(0), ntp: NtpMs(0) };

    impl Rig {
        fn new() -> Self {
            Self { t: TextInput::new(), close: CloseLane::new(), out: Outbox::new() }
        }
        fn put(&mut self, input: TextInputInput) {
            self.t.on_input(NOW, input, &mut TextInputPorts { close: &mut self.close, outbox: &mut self.out });
            assert_eq!(self.t.check(), Ok(()));
        }
        fn user(&mut self, s: &str, source: TextSource) {
            let text = self.out.alloc_str(s).unwrap();
            self.put(TextInputInput::User { text: UserBody::Text(text), source, notice: None });
        }
        fn accepted(&mut self, client: &str, submission: Option<&str>) {
            self.put(TextInputInput::Accepted {
                delivery: Delivery::InferenceTransport,
                client_event_id: id(client),
                submission_id: submission.map(id),
            });
        }
    }

    #[test]
    fn a_text_goes_out_as_input_text_append_with_its_source() {
        let mut r = Rig::new();
        r.user("hello", TextSource::SpokenSummary);
        let Some(Effect::Wire(Out::InputText { text, source })) = r.out.pop() else { panic!() };
        assert_eq!((r.out.arena().get(text), source), (&b"hello"[..], TextSource::SpokenSummary));
        assert_eq!(r.t.counters().sent, 1);
    }

    #[test]
    fn empty_and_oversized_texts_are_dropped() {
        let mut r = Rig::new();
        r.user("", TextSource::Typed);
        r.user(&"x".repeat(TEXT_MAX + 1), TextSource::Typed);
        r.put(TextInputInput::User { text: UserBody::NoRoom, source: TextSource::Typed, notice: None });
        assert_eq!(r.out.len(), 0);
        r.user(&"x".repeat(TEXT_MAX), TextSource::Typed);
        assert_eq!(r.out.len(), 1, "exactly 8192 bytes is allowed");
        assert_eq!(r.t.counters().dropped, 3);
    }

    #[test]
    fn receipts_match_pending_submissions() {
        let mut r = Rig::new();
        let mut events = events();
        let first = events.next().unwrap();
        let second = events.next().unwrap();
        r.t.submitted(first);
        r.accepted(first.as_str(), Some(first.as_str()));
        assert_eq!(r.t.counters().accepted, 1);
        r.accepted(first.as_str(), Some(first.as_str()));
        assert_eq!(r.t.counters().unexpected, 1, "already accepted");
        r.t.submitted(second);
        r.accepted(second.as_str(), Some("evt:99"));
        assert_eq!(r.t.counters().mismatched, 1);
        r.accepted(second.as_str(), None);
        assert_eq!(r.t.counters().accepted, 2, "kept pending after the mismatch");
        assert!(r.close.is_empty());
    }

    #[test]
    fn a_receipt_for_a_command_result_event_is_tolerated() {
        let mut r = Rig::new();
        r.accepted("evt:64", None);
        assert!(!r.t.thinking());
        assert_eq!((r.t.counters().other_receipts, r.t.counters().unexpected), (1, 0));
        assert!(r.close.is_empty());
    }

    #[test]
    fn only_a_matching_user_receipt_starts_thinking() {
        let mut r = Rig::new();
        let user = events().next().unwrap();
        r.t.submitted(user);
        r.accepted("other", Some("other"));
        r.accepted(user.as_str(), Some("different"));
        assert!(!r.t.thinking());
        r.accepted(user.as_str(), None);
        assert!(r.t.thinking());
        r.t.stop_thinking();
        r.accepted(user.as_str(), Some(user.as_str()));
        assert!(!r.t.thinking(), "a duplicate receipt cannot restart the indicator");
    }

    #[test]
    fn a_receipt_not_on_the_inference_transport_closes_the_session() {
        let mut r = Rig::new();
        r.put(TextInputInput::Accepted { delivery: Delivery::Other, client_event_id: id("e"), submission_id: None });
        assert_eq!(r.close.take(), Some(CloseReason::ProtocolError));
    }

    #[test]
    fn a_fifth_pending_submission_forgets_the_oldest() {
        let mut r = Rig::new();
        let events: Vec<_> = events().take(5).collect();
        for &id in &events {
            r.t.submitted(id);
        }
        assert_eq!(r.t.counters().forgotten, 1);
        for i in [0, 4] {
            r.accepted(events[i].as_str(), Some(events[i].as_str()));
        }
        assert_eq!((r.t.counters().unexpected, r.t.counters().accepted), (1, 1));
    }

    /// Found by the client walk (core Task 8, seed 9): after a receipt freed a slot before newer
    /// submissions, a full list forgot a newer submission instead of the oldest.
    #[test]
    fn a_full_list_forgets_the_oldest_after_an_earlier_receipt() {
        let mut r = Rig::new();
        let events: Vec<_> = events().take(6).collect();
        for &id in &events[..4] {
            r.t.submitted(id);
        }
        r.accepted(events[0].as_str(), Some(events[0].as_str()));
        r.t.submitted(events[4]);
        r.t.submitted(events[5]);
        assert_eq!(r.t.counters().forgotten, 1);
        assert_eq!(r.t.check(), Ok(()));
        r.accepted(events[1].as_str(), Some(events[1].as_str()));
        assert_eq!((r.t.counters().accepted, r.t.counters().unexpected), (1, 1), "e1, the oldest, was forgotten");
        for live in &events[2..] {
            r.accepted(live.as_str(), Some(live.as_str()));
        }
        assert_eq!((r.t.counters().accepted, r.t.counters().unexpected), (5, 1), "the newer ones are still pending");
    }
}
