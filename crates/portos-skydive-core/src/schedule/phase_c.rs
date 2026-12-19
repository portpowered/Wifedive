//! Phase C: encode the outbox and hand it to the caller.

use super::bus::CLOSE_TEXT;
use super::{Emitted, Schedule};
use crate::bounded::SliceWriter;
use crate::check::Violation;
use crate::effects::{Effect, JobRef, OUTBOX_ARENA};
use crate::overflow::{Overflow, OverflowSource};
use crate::wire::encode_into;
use crate::wire::types::Out;

impl Schedule {
    /// In outbox order: the close rule, then encode with a fresh event id (spec 3.2, I1).
    ///
    /// Wire text is encoded into the outbox's text arena. When that runs out, the message and every
    /// later wire message of the tick are dropped (so no type's order has a gap: nothing after a
    /// lost message goes out), except `session.close`, which is encoded on the stack and always
    /// goes out.
    pub(super) fn phase_c<F: FnMut(Emitted<'_>)>(&mut self, send: &mut F) {
        let mut overflow = self.outbox.overflow();
        let mut wire_stopped = false;
        while let Some(e) = self.outbox.pop() {
            match e {
                // Local effects that clean up after the session pass the close rule (I9, spec 8).
                Effect::UiState(_)
                | Effect::ChunkDrop { .. }
                | Effect::ChunkRelease { .. }
                | Effect::CancelSpotlight
                | Effect::ReleaseAll
                | Effect::HideReview => {
                    send(Emitted::Effect { effect: e, arena: self.outbox.arena().read() });
                }
                _ if self.close_sent => self.drop_after_close(&e, send),
                Effect::WireHistory(_) => {
                    send(Emitted::Effect { effect: e, arena: self.outbox.arena().read() });
                    self.tally.frame();
                }
                Effect::Wire(Out::SessionClose) => {
                    if let Err(detail) = self.send_close(send) {
                        overflow.get_or_insert(detail);
                    }
                }
                Effect::Wire(_) if wire_stopped => self.counters.encode_dropped = self.counters.encode_dropped.saturating_add(1),
                Effect::Wire(out) => {
                    let event_id = self.ids.next_id();
                    // Encoded into the outbox's text arena, after the text it references.
                    let encoded = self.outbox.arena_mut().append_with(|src, w| encode_into(&out, event_id.as_str(), src, w));
                    let Ok(r) = encoded else {
                        self.counters.encode_dropped = self.counters.encode_dropped.saturating_add(1);
                        overflow.get_or_insert(Overflow::at(OverflowSource::OutboxText, OUTBOX_ARENA, self.outbox.arena().used()));
                        wire_stopped = true;
                        continue;
                    };
                    let text = core::str::from_utf8(self.outbox.arena().get(r)).unwrap_or_default();
                    send(Emitted::Wire { event_id, out, text });
                    self.tally.sent(&out);
                    if matches!(out, Out::InputText { .. }) {
                        // The submission id is the event id: Text Input waits for its receipt.
                        self.text_input.submitted(event_id);
                    }
                }
                Effect::StorePut { .. } | Effect::ChunkPut { .. } => self.send_body(e, send),
                Effect::Execute { .. }
                | Effect::Draw(..)
                | Effect::ClearAnnotations
                | Effect::ShowReview { .. }
                | Effect::InspectCapture { .. }
                | Effect::Snapshot { .. }
                | Effect::StoreSession => send(Emitted::Effect { effect: e, arena: self.outbox.arena().read() }),
            }
        }
        if let Some(overflow) = overflow {
            // A full outbox or text arena is a bug (spec 4.3): debug builds report it; every build
            // closes.
            if cfg!(debug_assertions) {
                self.record(Violation::new("schedule", "outbox-never-full"));
            }
            self.overloaded.get_or_insert(overflow);
        }
        self.outbox.clear();
    }

    /// Encodes `session.close` in its reserved stack buffer.
    fn send_close<F: FnMut(Emitted<'_>)>(&mut self, send: &mut F) -> Result<(), Overflow> {
        let event_id = self.ids.next_id();
        let mut buf = [0u8; CLOSE_TEXT];
        let mut w = SliceWriter::new(&mut buf);
        if encode_into(&Out::SessionClose, event_id.as_str(), self.outbox.arena().read(), &mut w).is_err() {
            // Cannot happen: `session_close_fits_its_stack_buffer` checks the size.
            self.counters.encode_dropped = self.counters.encode_dropped.saturating_add(1);
            return Err(Overflow::at(OverflowSource::CloseText, CLOSE_TEXT, w.as_bytes().len()));
        }
        self.close_sent = true;
        let text = core::str::from_utf8(w.as_bytes()).unwrap_or_default();
        send(Emitted::Wire { event_id, out: Out::SessionClose, text });
        Ok(())
    }

    /// An effect after `session.close` that the close rule does not pass: counted and dropped. A
    /// dropped write would have moved job-held bytes on: they are freed instead, so the job's
    /// buffers do not leak until the session ends (spec 4.3).
    fn drop_after_close<F: FnMut(Emitted<'_>)>(&mut self, e: &Effect, send: &mut F) {
        self.counters.dropped_after_close = self.counters.dropped_after_close.saturating_add(1);
        if let Some(release) = release_for(e) {
            send(Emitted::Effect { effect: release, arena: self.outbox.arena().read() });
        }
    }

    /// A store or job write: with its bytes when the schedule holds them. Texts are freed only after
    /// phase C, so a span decoded this tick still reads.
    fn send_body<F: FnMut(Emitted<'_>)>(&mut self, e: Effect, send: &mut F) {
        let Some((r, span)) = e.held_body() else { return send(Emitted::Effect { effect: e, arena: self.outbox.arena().read() }) };
        if let Some(body) = span.slice(self.texts.get(r), &self.wire_arena) {
            send(Emitted::Body { effect: e, body });
        } else {
            // A span kept past its tick: the bytes are gone and the write would be wrong. The update
            // was accepted and will never be acknowledged, so the session cannot go on.
            if cfg!(debug_assertions) {
                self.record(Violation::new("schedule", "body-read-in-its-tick"));
            }
            self.invalid_body = true;
        }
    }
}

/// What frees the job-held bytes a dropped effect would have moved on: its assembly (`ChunkDrop`),
/// or the slot a decoded chunk is in (`ChunkRelease`).
const fn release_for(e: &Effect) -> Option<Effect> {
    if let Effect::StorePut { update: JobRef::Assembly(assembly), .. } = *e {
        Some(Effect::ChunkDrop { assembly })
    } else if let Effect::ChunkPut { data: JobRef::Slot { slot, .. }, .. } = *e {
        Some(Effect::ChunkRelease { slot })
    } else {
        None
    }
}
