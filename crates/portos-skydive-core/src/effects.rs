//! The outbox: one ordered queue of effects per tick, and the text arena wire messages point into
//! (spec 4.3, 5.11).

use crate::bounded::{ArenaRef, BumpArena, Full, Ring, TextRef};
use crate::ids::{EVENT_ID_LEN, Epoch, IdStr, Revision};
use crate::input::bus::CloseReason;
use crate::input::views::Phase;
use crate::overflow::{Overflow, OverflowSource};
use crate::time::{MonoTime, NtpMs};
use crate::wire::encode_into;
use crate::wire::types::{ClientError, ClientErrorCode, Command, Out, Point, TaskQuery, TextSpan};

/// Outbox capacity per tick.
pub const OUTBOX_CAP: usize = 256;

/// Bytes of outbound text per tick (input text up to 8 KiB, client errors).
pub const OUTBOX_ARENA: usize = 65_536;
/// The cap on one outbound event, the reference's 65,536 bytes each way (plan 8.5, M8). The arena
/// is no larger, but escapes grow text when it is encoded, so `Outbox::push` checks it too.
pub const OUTBOUND_EVENT_MAX: usize = crate::wire::EVENT_MAX;
const _: () = assert!(OUTBOX_ARENA <= OUTBOUND_EVENT_MAX);

/// Whether an outbound event of `encoded` bytes may be sent: at most [`OUTBOUND_EVENT_MAX`],
/// whatever room the arena has.
#[must_use]
pub const fn outbound_fits(encoded: usize) -> bool {
    encoded <= OUTBOUND_EVENT_MAX
}

/// The most effects Review queues in one tick's phase B: a hide on cancel, a show for each of the
/// two arms, and a hide at the deadline.
pub const REVIEW_EFFECTS_MAX: usize = 4;
/// The most effects History queues in one tick: a `Snapshot` and `FRAMES_PER_TICK` frames.
pub const HISTORY_EFFECTS_MAX: usize = 33;
/// Effects kept free for the systems that run after Commands in phase B, from their worst case per
/// tick (spec 4.3): Review 4, Memory 1 (`ChunkDrop`), History 33, Lifecycle 1 (`session.close`), the
/// `UiState` after phase B 1, and 1 for the sim's probe. Inspect, Safety, Tools and Text input
/// queue nothing in phase B. Commands stops for the tick rather than eat into it (I3).
pub const OUTBOX_RESERVE: usize = REVIEW_EFFECTS_MAX + 1 + HISTORY_EFFECTS_MAX + 1 + 1 + 1;
/// Text kept free for the systems after Commands. None writes any in phase B (Commands copies a
/// review's action, `session.close` is encoded on the stack, frames are binary): this is a margin.
pub const OUTBOX_TEXT_RESERVE: usize = 1_024;

/// Stands in for an event id when a wire message's encoded size is measured: every id is this long.
const SIZING_ID: &str = "00000000-0000-4000-8000-000000000000";
const _: () = assert!(SIZING_ID.len() == EVENT_ID_LEN);

/// A history frame in the store thread's frame pool: its index there. The store numbers the frames
/// it builds consecutively, so each `HistoryFrames` range follows the one before it.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameRef {
    pub index: u32,
}

/// The data-channel text a decoded message's spans point into.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextAt {
    /// Held by the schedule until the end of the tick that applied it.
    Held(TextRef),
}

/// Where the bytes of a `memory.update` body or chunk are. The loop never copies them: phase C
/// hands held bytes to the caller with the effect (`Emitted::Body`), for the store or the job.
///
/// Ownership: a `StorePut` of `Assembly(n)` moves that buffer from the job to the store, which
/// takes it from the job's buffer in its FIFO order (so before any later `Snapshot`) and frees it
/// once written. A `ChunkPut` of held text moves the data into the assembly's buffer; a `ChunkPut`
/// of `Slot` hands the job the slot the driver decoded the chunk into, and the job frees it once
/// the bytes are joined.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum JobRef {
    /// A span of a data-channel text: the `update` object, or a chunk's base64 `data`.
    Text { at: TextAt, span: TextSpan },
    /// The assembled body of chunk assembly `n`, in the job thread's buffer.
    Assembly(u32),
    /// A chunk's `len` decoded bytes in job slot `slot`, decoded before the loop
    /// (`InputKind::ChunkReady`). Only a `ChunkPut` carries it.
    Slot { slot: u32, len: u32 },
}

/// What the droid page shows (W20). A latest-value cell, not a queue.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiState {
    pub phase: Phase,
    /// Why the session is closing or closed.
    pub reason: Option<CloseReason>,
    /// Real input is active: the droid shows Paused.
    pub paused: bool,
    pub busy: bool,
    /// A user submission was accepted and is waiting for a response.
    pub thinking: bool,
}

/// What a system asks the schedule to send or do. Phase C routes each to its ring.
///
/// Every [`ArenaRef`] an effect carries (in `Execute`'s and `Draw`'s command, `ShowReview`'s
/// action) points into the outbox arena, which the caller reads through
/// [`Emitted::Effect`](crate::schedule::Emitted) while it handles the effect.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum Effect {
    /// A data-channel message; text it references is in the outbox arena. Phase C gives it its
    /// event id and encodes it.
    Wire(Out),
    /// A history frame; the bytes stay in the store thread's pool.
    WireHistory(FrameRef),
    /// A command for an I/O edge. The executor or overlay answers with one report carrying `id`.
    Execute {
        id: IdStr,
        cmd: Command,
        epoch: Epoch,
    },
    /// Release every held key and button at once (`computer.stop`, `computer.hangup`). No report.
    ReleaseAll,
    /// A new batch starts with something other than text or press. No report.
    CancelSpotlight,
    /// A drawing for the overlay (`computer.ink`, `computer.angle`); it animates on its own.
    Draw(Command, Epoch),
    ClearAnnotations,
    /// Show the review card: `action` at `at` until `until`.
    ShowReview {
        generation: u64,
        epoch: Epoch,
        at: Option<Point>,
        action: Option<ArenaRef>,
        until: MonoTime,
    },
    HideReview,
    /// Force one inspect-size IDR (the display's aspect); the transport answers with
    /// `InspectSent` echoing `request` and the still's own STIME.
    InspectCapture {
        request: u64,
        deadline: MonoTime,
        id: IdStr,
        t: NtpMs,
    },
    /// Write an accepted update to the store; it becomes `revision` once committed. The store is
    /// one FIFO with `Snapshot`, and answers each put with `StoreCommitted` or `StoreFailed`.
    StorePut {
        revision: Revision,
        update: JobRef,
    },
    /// Persist the history number once the session has been accepted.
    StoreSession,
    /// Chunk `index` of `count` of assembly `assembly`, base64 in `data`, for the job thread's
    /// buffer. After the last chunk the job decodes the assembled update's header and answers
    /// `InputKind::Assembled`.
    ChunkPut {
        assembly: u32,
        index: u8,
        count: u8,
        data: JobRef,
        tasks: TaskQuery,
    },
    /// Assembly `assembly` is broken, stalled or refused: the job frees its buffer.
    ChunkDrop {
        assembly: u32,
    },
    /// A decoded chunk (`InputKind::ChunkReady`) that is not put: refused, or dropped at routing.
    /// Its job slot `slot` goes back to the free ones.
    ChunkRelease {
        slot: u32,
    },
    /// Build the history page `page` at `origin_revision` behind every earlier `StorePut`, frame
    /// it into the frame pool and answer `HistoryFrames` or `HistoryJson`.
    Snapshot {
        origin_revision: Revision,
        page: u64,
        legacy: bool,
    },
    UiState(UiState),
}

impl Effect {
    /// The bytes this effect carries when the schedule holds them: phase C hands them over.
    #[must_use]
    pub const fn held_body(&self) -> Option<(TextRef, TextSpan)> {
        if let Self::StorePut { update: JobRef::Text { at: TextAt::Held(r), span }, .. }
        | Self::ChunkPut { data: JobRef::Text { at: TextAt::Held(r), span }, .. } = self
        {
            Some((*r, *span))
        } else {
            None
        }
    }

    /// The `session.close` message.
    #[must_use]
    pub const fn is_session_close(&self) -> bool {
        matches!(self, Self::Wire(Out::SessionClose))
    }
}

/// The per-tick ordered queue and its text arena. A full outbox is a bug: `overflow` records it
/// and the schedule reports it.
///
/// Each wire message promises the arena its encoded size when it is queued, since phase C encodes
/// it there after every text of the tick; copies and later messages fit only in what is neither
/// used nor promised. So phase C never runs out of text (I3).
pub struct Outbox {
    q: Ring<Effect, OUTBOX_CAP>,
    arena: BumpArena<OUTBOX_ARENA>,
    promised: usize,
    overflow: Option<Overflow>,
    /// Wire messages refused for encoding to more than [`OUTBOUND_EVENT_MAX`] bytes, before they
    /// were queued; kept across ticks.
    oversized: u32,
}

/// Counts what a writer would write.
struct Measure(usize);

impl core::fmt::Write for Measure {
    fn write_str(&mut self, s: &str) -> core::fmt::Result {
        self.0 = self.0.saturating_add(s.len());
        Ok(())
    }
}

impl Outbox {
    #[must_use]
    pub fn new() -> Self {
        Self { q: Ring::new(), arena: BumpArena::new(), promised: 0, overflow: None, oversized: 0 }
    }

    /// Queues `e`; a wire message also promises its encoded size (`session.close` is encoded on the
    /// stack).
    ///
    /// # Errors
    /// [`Full`] when 256 effects are queued, the message's text would not fit, or it would encode
    /// to more than [`OUTBOUND_EVENT_MAX`] bytes (never sent); `overflow` is then set, so the
    /// session closes `client_overloaded` rather than drop it silently.
    pub fn push(&mut self, e: Effect) -> Result<(), Full> {
        let text = match e {
            Effect::Wire(out) if out != Out::SessionClose => self.encoded_len(&out),
            Effect::Wire(_)
            | Effect::WireHistory(_)
            | Effect::Execute { .. }
            | Effect::CancelSpotlight
            | Effect::ReleaseAll
            | Effect::Draw(..) => 0,
            Effect::ClearAnnotations | Effect::ShowReview { .. } | Effect::HideReview | Effect::InspectCapture { .. } => 0,
            Effect::StorePut { .. }
            | Effect::StoreSession
            | Effect::ChunkPut { .. }
            | Effect::ChunkDrop { .. }
            | Effect::ChunkRelease { .. }
            | Effect::Snapshot { .. } => 0,
            Effect::UiState(_) => 0,
        };
        if !outbound_fits(text) {
            self.oversized = self.oversized.saturating_add(1);
            self.overflow.get_or_insert(Overflow::at(OverflowSource::OutboundOversized, OUTBOUND_EVENT_MAX, text));
            return Err(Full);
        }
        if text > self.text_free() {
            let overflow = Overflow::at(OverflowSource::OutboxText, OUTBOX_ARENA, OUTBOX_ARENA.saturating_sub(self.text_free()));
            self.overflow.get_or_insert(overflow);
            return Err(Full);
        }
        self.q.push(e).inspect_err(|_| {
            self.overflow.get_or_insert(Overflow::full(OverflowSource::Outbox, OUTBOX_CAP));
        })?;
        self.promised = self.promised.saturating_add(text);
        Ok(())
    }

    /// The bytes phase C will encode `out` into, from the text it references now.
    fn encoded_len(&self, out: &Out) -> usize {
        let mut m = Measure(0);
        encode_into(out, SIZING_ID, self.arena.read(), &mut m).map_or(usize::MAX, |()| m.0)
    }

    /// Text bytes neither used nor promised.
    #[must_use]
    pub const fn text_free(&self) -> usize {
        OUTBOX_ARENA.saturating_sub(self.arena.used()).saturating_sub(self.promised)
    }

    /// Queues a `client.error` about command `id`.
    ///
    /// # Errors
    /// [`Full`] when the text or the effect does not fit (a full queue records an overflow).
    pub fn command_error(&mut self, observed_at: NtpMs, id: IdStr, message: &str) -> Result<(), Full> {
        let message = self.alloc_str(message)?;
        let e = ClientError { code: ClientErrorCode::CommandFailed, message, command_id: Some(id), observed_at };
        self.push(Effect::Wire(Out::ClientError(e)))
    }

    /// Whether `effects` more effects and `text` more bytes of text (copied or encoded) still fit
    /// with the reserve for the systems after Commands left free.
    #[must_use]
    pub const fn has_room(&self, effects: usize, text: usize) -> bool {
        OUTBOX_CAP.saturating_sub(self.q.len()).saturating_sub(OUTBOX_RESERVE) >= effects
            && self.text_free().saturating_sub(OUTBOX_TEXT_RESERVE) >= text
    }

    /// Copies `parts`, joined, into the arena as one text.
    ///
    /// # Errors
    /// [`Full`] when the text does not fit in what is left of the 64 KiB.
    pub fn alloc_joined(&mut self, parts: &[&str]) -> Result<ArenaRef, Full> {
        let len = parts.iter().fold(0usize, |n, p| n.saturating_add(p.len()));
        if len > self.text_free() {
            return Err(Full);
        }
        let r = self.arena.alloc_zeroed(len)?;
        for (dst, src) in self.arena.get_mut(r).iter_mut().zip(parts.iter().flat_map(|p| p.bytes())) {
            *dst = src;
        }
        Ok(r)
    }

    /// Copies outbound text into the arena.
    ///
    /// # Errors
    /// [`Full`] when the text does not fit in what is left of the 64 KiB.
    pub fn alloc_str(&mut self, s: &str) -> Result<ArenaRef, Full> {
        self.alloc(s.as_bytes())
    }

    pub(crate) fn copy_command(&mut self, cmd: Command, source: crate::bounded::ArenaRead<'_>) -> Result<Command, Full> {
        if cmd.text_len() > self.text_free() {
            return Err(Full);
        }
        cmd.copy_into(source, &mut self.arena)
    }

    /// Copies outbound bytes into the arena.
    ///
    /// # Errors
    /// [`Full`] when they do not fit in what is neither used nor promised.
    pub fn alloc(&mut self, bytes: &[u8]) -> Result<ArenaRef, Full> {
        if bytes.len() > self.text_free() {
            return Err(Full);
        }
        self.arena.alloc(bytes)
    }

    #[must_use]
    pub const fn arena(&self) -> &BumpArena<OUTBOX_ARENA> {
        &self.arena
    }

    /// The arena, for phase C to encode wire messages into after the text they reference.
    pub(crate) const fn arena_mut(&mut self) -> &mut BumpArena<OUTBOX_ARENA> {
        &mut self.arena
    }

    pub fn pop(&mut self) -> Option<Effect> {
        self.q.pop()
    }

    /// The effects queued so far, oldest first.
    pub fn iter(&self) -> impl Iterator<Item = &Effect> {
        self.q.iter()
    }

    #[must_use]
    pub const fn len(&self) -> usize {
        self.q.len()
    }

    #[must_use]
    pub const fn is_empty(&self) -> bool {
        self.q.is_empty()
    }

    #[must_use]
    pub const fn overflowed(&self) -> bool {
        self.overflow.is_some()
    }

    #[must_use]
    pub const fn overflow(&self) -> Option<Overflow> {
        self.overflow
    }

    /// Wire messages refused, before they were queued, for encoding to more than
    /// [`OUTBOUND_EVENT_MAX`] bytes.
    #[must_use]
    pub const fn oversized(&self) -> u32 {
        self.oversized
    }

    /// Ends a tick: drops what is left, frees the arena and clears the overflow flag.
    pub fn clear(&mut self) {
        while self.q.pop().is_some() {}
        self.arena.reset();
        self.promised = 0;
        self.overflow = None;
    }
}

impl Default for Outbox {
    fn default() -> Self {
        Self::new()
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    #[test]
    fn a_queued_wire_message_promises_its_encoded_text_and_copies_respect_it() {
        let mut o = Outbox::new();
        let text = o.alloc_str(&"t".repeat(25_000)).unwrap();
        let out = Out::InputText { text, source: crate::wire::types::TextSource::Typed };
        let encoded = crate::wire::encode(&out, SIZING_ID, o.arena());
        o.push(Effect::Wire(out)).unwrap();
        assert_eq!(o.text_free(), OUTBOX_ARENA - 25_000 - encoded.len(), "the copy and its encoding");
        assert_eq!(o.alloc_str(&"y".repeat(o.text_free() + 1)), Err(Full), "a copy may not take promised room");
        assert!(o.has_room(1, o.text_free() - OUTBOX_TEXT_RESERVE) && !o.has_room(1, o.text_free() - OUTBOX_TEXT_RESERVE + 1));
        // A second encoding of the same text no longer fits: refused at once, not in phase C.
        assert_eq!(o.push(Effect::Wire(out)), Err(Full));
        assert!(o.overflowed());
        o.clear();
        assert_eq!(o.text_free(), OUTBOX_ARENA);
    }

    /// Text whose `input.text` message encodes to exactly `encoded` bytes: control characters
    /// (six bytes each, `\u0001`) topped up with plain ones.
    fn exact_text(encoded: usize) -> String {
        let mut probe = Outbox::new();
        let one = Out::InputText { text: probe.alloc_str("t").unwrap(), source: crate::wire::types::TextSource::Typed };
        let overhead = crate::wire::encode(&one, SIZING_ID, probe.arena()).len() - 1;
        let room = encoded - overhead;
        format!("{}{}", "\u{1}".repeat(room / 6), "t".repeat(room % 6))
    }

    #[test]
    fn an_outbound_event_over_65536_bytes_is_never_queued() {
        // 12 000 control characters encode as `\u0001` each: 72 000 bytes from 12 000 of text.
        let mut o = Outbox::new();
        let text = o.alloc_str(&"\u{1}".repeat(12_000)).unwrap();
        let out = Out::InputText { text, source: crate::wire::types::TextSource::Typed };
        assert!(crate::wire::encode(&out, SIZING_ID, o.arena()).len() > OUTBOUND_EVENT_MAX);
        assert_eq!(o.push(Effect::Wire(out)), Err(Full));
        assert!(o.overflowed() && o.is_empty(), "refused, and the session closes rather than drop it silently");
        assert_eq!(o.oversized(), 1, "counted as over the cap, before it was queued");
        // The cap itself, whatever room the arena has: messages that encode to exactly 65 536 and
        // 65 537 bytes. Neither fits the arena beside its own text, so both are refused; only the
        // one past the cap counts as oversized.
        assert!(outbound_fits(65_536) && !outbound_fits(65_537));
        for (encoded, oversized) in [(65_536, 0), (65_537, 1)] {
            let mut o = Outbox::new();
            let text = o.alloc_str(&exact_text(encoded)).unwrap();
            let out = Out::InputText { text, source: crate::wire::types::TextSource::Typed };
            assert_eq!(crate::wire::encode(&out, SIZING_ID, o.arena()).len(), encoded);
            assert_eq!(o.push(Effect::Wire(out)), Err(Full), "{encoded}");
            assert_eq!(o.oversized(), oversized, "{encoded}");
            let expected = if oversized == 0 {
                Overflow::at(OverflowSource::OutboxText, OUTBOX_ARENA, o.arena().used())
            } else {
                Overflow::at(OverflowSource::OutboundOversized, OUTBOUND_EVENT_MAX, encoded)
            };
            assert_eq!(o.overflow(), Some(expected));
        }
        // The largest that fits is at most the cap.
        let mut o = Outbox::new();
        let text = o.alloc_str(&"t".repeat(30_000)).unwrap();
        let out = Out::InputText { text, source: crate::wire::types::TextSource::Typed };
        o.push(Effect::Wire(out)).unwrap();
        assert!(crate::wire::encode(&out, SIZING_ID, o.arena()).len() <= OUTBOUND_EVENT_MAX);
    }

    #[test]
    fn the_reserve_is_left_for_the_systems_after_commands() {
        let mut o = Outbox::new();
        for _ in 0..OUTBOX_CAP - OUTBOX_RESERVE - 1 {
            o.push(Effect::HideReview).unwrap();
        }
        assert!(o.has_room(1, 0) && !o.has_room(2, 0));
        for _ in 0..=OUTBOX_RESERVE {
            o.push(Effect::HideReview).unwrap();
        }
        assert!(!o.overflowed(), "the reserve itself still takes effects");
    }

    #[test]
    fn full_outbox_sets_the_flag_and_clear_resets_everything() {
        let mut o = Outbox::new();
        let r = o.alloc_str("hello").unwrap();
        assert_eq!(o.arena().get(r), b"hello");
        for _ in 0..OUTBOX_CAP {
            o.push(Effect::HideReview).unwrap();
        }
        assert_eq!(o.push(Effect::HideReview), Err(Full));
        assert!(o.overflowed());
        o.clear();
        assert!(o.is_empty() && !o.overflowed());
        assert_eq!(o.arena().used(), 0);
    }

    #[test]
    fn session_close_is_recognised() {
        assert!(Effect::Wire(Out::SessionClose).is_session_close());
        assert!(!Effect::HideReview.is_session_close());
    }
}
