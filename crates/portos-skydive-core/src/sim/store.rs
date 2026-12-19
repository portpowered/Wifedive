//! A fake store and job thread for the sim (feature `sim`): what the real W14 store and the job do
//! with Memory's and History's effects, in memory.
//!
//! The store is one FIFO. `StorePut` writes the update at once and answers `StoreCommitted` after
//! the commit delay; `Snapshot` selects the offered archive or a committed revision in FIFO
//! order with `wire::archive` and `wire::history::encode_history`, appends the replies
//! to its pool and answers `HistoryFrames` or `HistoryJson`. While [paused](FakeStore::pause) it answers nothing;
//! [`Sim::resume_store`](super::Sim::resume_store) lets every held answer out at once, in order, as
//! a store that commits in bursts. [`FakeStore::fail_next`] makes the next put answer `StoreFailed`.
//! Answers stay FIFO (spec O2): none is stamped earlier than the last one already scheduled, so a
//! resume never overtakes an earlier write still in flight.
//!
//! The job joins `ChunkPut` data and, after the last chunk, answers `Assembled` with
//! `wire::decode_update_header` of the joined bytes; `ChunkDrop` frees them.
//!
//! Page layout: windows plan 5.3 (page 0 tasks, 1 files, 2 and on items, newest first; see
//! `wire::archive`). A binary request for page 0 gets every page in one burst, as the native app
//! does (wire recordings-2 report). A legacy request gets just the requested page.
//! A simpler client could send every page for any request, or flat items by default; neither is
//! done here.

use super::Sent;
use crate::effects::{Effect, JobRef};
use crate::ids::{EventIds, Revision};
use crate::input::{Assembled, FrameRange, InputKind};
use crate::time::MonoTime;
use crate::wire::archive::archive_pages;
use crate::wire::history::{HistoryPacket, encode_history};
use crate::wire::types::TaskQuery;
use crate::wire::{decode_base64, decode_update_header};

/// The store and job behind the sim's schedule.
#[derive(Debug, Default)]
pub struct FakeStore {
    delay_ns: u64,
    paused: bool,
    fail_next: bool,
    /// Answers held while paused, in FIFO order.
    held: Vec<InputKind>,
    /// Answers ready for the schedule, at the time they arrive.
    out: Vec<(MonoTime, InputKind)>,
    /// The stamp of the last store answer scheduled: the next is never earlier (FIFO).
    last: MonoTime,
    /// The stamps of the `StoreFailed` answers scheduled, in order.
    failures: Vec<MonoTime>,
    /// Update objects written, in order (preloaded ones first).
    bodies: Vec<Vec<u8>>,
    /// Revisions written, in order.
    revisions: Vec<Revision>,
    /// Job buffers: assembly number and the bytes joined so far.
    assemblies: Vec<(u32, Vec<u8>)>,
    pool: Vec<HistoryPacket>,
    opening: Option<Revision>,
    ids: Option<EventIds>,
    /// Puts and chunks that came without their bytes (a bug: the loop hands every body over).
    pub bodiless: u32,
}

impl FakeStore {
    /// Answers `delay_ms` after the effect leaves the tick.
    #[must_use]
    pub fn new(delay_ms: u64) -> Self {
        Self { delay_ns: delay_ms.saturating_mul(crate::time::NS_PER_MS), ..Self::default() }
    }

    /// An update object already in the store when the session starts.
    pub fn preload(&mut self, update: &str) {
        self.bodies.push(update.as_bytes().to_vec());
    }

    /// The next put fails (`StoreFailed`) and writes nothing.
    pub fn fail_next(&mut self) {
        self.fail_next = true;
    }

    /// Holds every answer until [`Sim::resume_store`](super::Sim::resume_store).
    pub fn pause(&mut self) {
        self.paused = true;
    }

    /// The history frames built so far, by `FrameRef` index.
    #[must_use]
    pub fn frames(&self) -> &[HistoryPacket] {
        &self.pool
    }

    /// Revisions written, in order.
    #[must_use]
    pub fn revisions(&self) -> &[Revision] {
        &self.revisions
    }

    /// When each `StoreFailed` answer arrives, in order: known once it is scheduled, before the
    /// tick that applies it.
    #[must_use]
    pub fn failures(&self) -> &[MonoTime] {
        &self.failures
    }

    /// Update objects held, in write order.
    #[must_use]
    pub fn bodies(&self) -> &[Vec<u8>] {
        &self.bodies
    }

    pub(super) fn resume(&mut self, at: MonoTime) {
        self.paused = false;
        for k in core::mem::take(&mut self.held) {
            self.schedule(at, k);
        }
    }

    /// A store answer at `at`, or after the last one scheduled if that is later (FIFO).
    fn schedule(&mut self, at: MonoTime, kind: InputKind) {
        self.last = self.last.max(at);
        if matches!(kind, InputKind::StoreFailed) {
            self.failures.push(self.last);
        }
        self.out.push((self.last, kind));
    }

    pub(super) fn take_out(&mut self) -> Vec<(MonoTime, InputKind)> {
        core::mem::take(&mut self.out)
    }

    fn answer(&mut self, t: MonoTime, kind: InputKind) {
        if self.paused {
            self.held.push(kind);
        } else {
            self.schedule(t.saturating_add_ns(self.delay_ns), kind);
        }
    }

    /// What phase C sent in the tick at `t`.
    pub(super) fn feed(&mut self, t: MonoTime, sent: &Sent, opening: Option<Revision>) {
        self.opening = opening.or(self.opening);
        let (effect, body) = match sent {
            Sent::Body { effect, body } => (effect, Some(body.as_bytes())),
            Sent::Effect(effect) => (effect, None),
            Sent::Wire { .. } => return,
        };
        match *effect {
            Effect::StorePut { revision, update } => self.put(t, revision, update, body),
            Effect::ChunkPut { assembly, index, count, tasks, .. } => self.chunk(t, assembly, index, count, body, &tasks),
            Effect::ChunkDrop { assembly } => self.assemblies.retain(|(n, _)| *n != assembly),
            // The sim's transport sends chunks as text: it decodes none into slots.
            Effect::ChunkRelease { .. } => {}
            Effect::Snapshot { origin_revision, page, legacy } => self.snapshot(t, origin_revision, page, legacy),
            Effect::Wire(_)
            | Effect::WireHistory(_)
            | Effect::StoreSession
            | Effect::Execute { .. }
            | Effect::CancelSpotlight
            | Effect::ReleaseAll
            | Effect::Draw(..)
            | Effect::ClearAnnotations
            | Effect::ShowReview { .. }
            | Effect::HideReview
            | Effect::InspectCapture { .. }
            | Effect::UiState(_) => {}
        }
    }

    fn put(&mut self, t: MonoTime, revision: Revision, update: JobRef, body: Option<&[u8]>) {
        if core::mem::take(&mut self.fail_next) {
            return self.answer(t, InputKind::StoreFailed);
        }
        let body = match (update, body) {
            (_, Some(b)) => Some(b.to_vec()),
            (JobRef::Assembly(n), None) => self.take_assembly(n),
            (JobRef::Text { .. } | JobRef::Slot { .. }, None) => None,
        };
        match body {
            Some(b) => self.bodies.push(b),
            None => self.bodiless = self.bodiless.saturating_add(1),
        }
        self.revisions.push(revision);
        self.answer(t, InputKind::StoreCommitted(revision));
    }

    fn take_assembly(&mut self, n: u32) -> Option<Vec<u8>> {
        let at = self.assemblies.iter().position(|(m, _)| *m == n)?;
        Some(self.assemblies.swap_remove(at).1)
    }

    fn chunk(&mut self, t: MonoTime, assembly: u32, index: u8, count: u8, data: Option<&[u8]>, tasks: &TaskQuery) {
        let Some(data) = data.and_then(|d| core::str::from_utf8(d).ok()) else {
            self.bodiless = self.bodiless.saturating_add(1);
            return;
        };
        let mut bytes = vec![0u8; data.len()];
        let n = decode_base64(data, &mut bytes).unwrap_or(0);
        bytes.truncate(n);
        if index == 0 {
            self.assemblies.retain(|(m, _)| *m != assembly);
            self.assemblies.push((assembly, Vec::new()));
        }
        let Some((_, buf)) = self.assemblies.iter_mut().find(|(m, _)| *m == assembly) else { return };
        buf.extend_from_slice(&bytes);
        if index.saturating_add(1) == count {
            let header = decode_update_header(buf, tasks);
            // The job, not the store: it answers even while the store is paused.
            self.out.push((t.saturating_add_ns(self.delay_ns), InputKind::Assembled(Assembled { assembly, header })));
        }
    }

    fn snapshot(&mut self, t: MonoTime, origin: Revision, page: u64, legacy: bool) {
        let initial = self.bodies.len().saturating_sub(self.revisions.len());
        let count = if self.opening == Some(origin) {
            initial
        } else if let Some(i) = self.revisions.iter().position(|r| *r == origin) {
            initial.saturating_add(i).saturating_add(1)
        } else {
            return self.answer(t, InputKind::HistoryRefused);
        };
        let pages = archive_pages(self.bodies.iter().take(count).map(Vec::as_slice));
        let ids = self.ids.get_or_insert_with(|| EventIds::new(u128::MAX));
        let Ok(packets) = encode_history(origin, page, legacy, &pages, ids) else { return self.answer(t, InputKind::HistoryRefused) };
        let first = u32::try_from(self.pool.len()).unwrap_or(u32::MAX);
        let count = u32::try_from(packets.len()).unwrap_or(u32::MAX);
        if legacy {
            for (index, packet) in (first..).zip(&packets) {
                let bytes = u32::try_from(packet.bytes().len()).unwrap_or(u32::MAX);
                self.answer(t, InputKind::HistoryJson { index, bytes });
            }
        } else {
            self.answer(t, InputKind::HistoryFrames(FrameRange { first, count }));
        }
        self.pool.extend(packets);
    }
}
