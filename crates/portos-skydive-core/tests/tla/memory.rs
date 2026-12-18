//! `SkydiveMemory.tla`: updates applied and acknowledged, revisions, chunked updates.
//!
//! - `AckRevisionBasePlusOne`, `AckHasRevision`: each `memory.updated` is `committed` with the
//!   revision the walk's `base_revision` + 1.
//! - `RevisionMonotonic`: store writes and acknowledgements count up by one from the session's
//!   revision, never back.
//! - `AckUidMatchesApplied`, `AckMetadataTracked`: the k-th acknowledgement names the k-th update
//!   the store wrote, once.
//! - `AckOnlyForAppliedUpdate`: only for an update the walk sent well-formed; never for a stale
//!   base, a missing `update_id`, a broken or interleaved chunk stream, or a failed write.
//! - `ImmediateAckWhenOpen` (ruled, see the report): the spec acknowledges after the store
//!   commits, so "immediate" is "in the tick the commit arrives": no ack before its write's commit,
//!   and none later than the commit's tick while open.
//! - `AckRevTracksState` (Client): when `session.close` goes out, every write the store has
//!   committed (a tick before) is acknowledged, so the last acknowledged revision is the store's.
//! - `ChunkSequential`, `ChunkUidMatchesDecodedPayload`: chunks go to the job in index order from 0,
//!   and a chunked write is exactly the stream's bytes, whose `update_id` is the stream's.
//! - `ApplyOnlyWhenOpen`, `NoAckAfterClose`: with [`super::common`], nothing after close; and per
//!   input (spec 2.3, core Task 12): an update or chunk phase A routes after a stop or close is
//!   dropped, so its `update_id` is never written or acknowledged, and a tick that begins `Closing`
//!   or `Closed` writes nothing.
//!
//! The fake store answers in order (spec O2): a write's commit is its own (`STORE_DELAY` after it,
//! or the first resume after it if the store was paused) or the previous write's, whichever is later.

use std::collections::BTreeMap;

use portos_skydive_core::effects::{Effect, JobRef};
use portos_skydive_core::input::bus::CloseReason;
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::sim::{FakeStore, Sent};
use portos_skydive_core::wire::types::{MemoryUpdated, Out, UpdateOutcome};
use serde_json::Value;

use super::msg::{self, b64};
use super::{Act, Model, REV, STORE_DELAY, Stats, TICK, Tick, Walk, closing, effect_of};

/// A chunk stream the walk is sending.
#[derive(Debug, Clone)]
struct Stream {
    uid: String,
    parts: Vec<String>,
    next: usize,
    /// Skips an index (the stream breaks) at this part.
    skip_at: Option<usize>,
}

/// A store write the walk saw.
#[derive(Debug, Clone, Copy)]
struct Put {
    tick: u64,
    revision: u64,
    /// The store was paused when it was written: its commit waits for a resume.
    held: bool,
    failed: bool,
}

#[derive(Debug, Default)]
pub struct Memory {
    /// The `base_revision` each uid was sent with; uids are never reused.
    base: BTreeMap<String, u64>,
    /// Chunk streams whose bytes are a well-formed update with their own uid: uid to the joined text.
    good_streams: BTreeMap<String, String>,
    stream: Option<Stream>,
    puts: Vec<Put>,
    acks: Vec<(u64, String, u64)>,
    /// Chunks the job got, by assembly: (next index, count).
    assemblies: BTreeMap<u32, (u8, u8)>,
    paused: bool,
    resumes: Vec<u64>,
    fail_armed: bool,
    failed_at: Option<u64>,
    /// `update_id`s of updates and chunks routed after the close: never written or acknowledged.
    dead: Vec<String>,
    /// Store bodies already checked against `dead`.
    bodies_seen: usize,
}

impl Memory {
    fn applied(&self) -> u64 {
        REV + u64::try_from(self.puts.len()).unwrap_or(0)
    }

    fn inline(&mut self, w: &mut Walk, at: u64) -> Act {
        let uid = format!("upd:{}", w.fresh());
        let base = match w.rng.pick(&[8, 1, 1]) {
            0 => self.applied(),
            1 => self.applied().saturating_sub(w.rng.range(1, 3)),
            _ => self.applied() + w.rng.range(1, 3),
        };
        let uid = (!w.rng.chance(8)).then_some(uid);
        if let Some(u) = &uid {
            self.base.insert(u.clone(), base);
        }
        w.text(at, &msg::update(uid.as_deref(), base));
        Act::Update { uid, base }
    }

    /// Starts a stream: a good one, one whose bytes name another uid, or one that skips an index.
    fn start_stream(&mut self, w: &mut Walk) {
        let uid = format!("upd:{}", w.fresh());
        let kind = w.rng.pick(&[6, 1, 1]);
        let inner = if kind == 1 { format!("{uid}:other") } else { uid.clone() };
        let body = msg::update_obj(Some(&inner), self.applied()).to_string();
        let n = usize::try_from(w.rng.range(1, 4)).unwrap_or(1);
        let size = body.len().div_ceil(n);
        let parts: Vec<String> = body.as_bytes().chunks(size).map(b64).collect();
        let skip_at = (kind == 2 && parts.len() > 1).then(|| parts.len() - 1);
        if kind != 1 && skip_at.is_none() {
            self.good_streams.insert(uid.clone(), body);
            self.base.insert(uid.clone(), self.applied());
        }
        self.stream = Some(Stream { uid, parts, next: 0, skip_at });
    }

    fn chunk(&mut self, w: &mut Walk, at: u64) -> Act {
        if self.stream.is_none() {
            self.start_stream(w);
        } else if w.rng.chance(8) {
            // Interleaved: another update's first chunk while this one is open.
            let uid = format!("upd:i{}", w.fresh());
            w.text(at, &msg::chunk(&uid, 0, 2, &b64(b"{\"update_id\":")));
            return Act::Chunk { uid, index: 0, count: 2 };
        }
        let Some(s) = &mut self.stream else { return Act::StorePause };
        let index = if s.skip_at == Some(s.next) { s.next + 1 } else { s.next };
        let count = u32::try_from(s.parts.len()).unwrap_or(0);
        let (uid, index) = (s.uid.clone(), u32::try_from(index).unwrap_or(0));
        let data = s.parts.get(s.next).cloned().unwrap_or_default();
        w.text(at, &msg::chunk(&uid, index, count, &data));
        s.next += 1;
        if s.next >= s.parts.len() {
            self.stream = None;
        }
        Act::Chunk { uid, index, count }
    }

    fn store(&mut self, w: &mut Walk, at: u64) -> Act {
        if self.paused {
            self.paused = false;
            self.resumes.push(at);
            w.sim.resume_store(super::ms(at));
            return Act::StoreResume;
        }
        if w.rng.chance(5) {
            self.fail_armed = true;
            if let Some(s) = w.sim.store_mut() {
                s.fail_next();
            }
            return Act::StoreFailNext;
        }
        self.paused = true;
        if let Some(s) = w.sim.store_mut() {
            s.pause();
        }
        Act::StorePause
    }

    fn on_effect(&mut self, k: &Tick<'_>, e: &Effect) -> Result<(), String> {
        match *e {
            Effect::StorePut { revision, update } => {
                let want = self.applied() + 1;
                if revision.0 != want {
                    return Err(format!("RevisionMonotonic: store write at {} after {} writes, want {want}", revision.0, self.puts.len()));
                }
                let failed = core::mem::take(&mut self.fail_armed);
                if failed {
                    self.failed_at = Some(revision.0);
                }
                self.puts.push(Put { tick: k.t, revision: revision.0, held: self.paused, failed });
                if let JobRef::Assembly(n) = update {
                    self.assemblies.remove(&n);
                }
            }
            Effect::ChunkPut { assembly, index, count, .. } => {
                let (next, c) = self.assemblies.get(&assembly).copied().unwrap_or((0, count));
                if index != next || count != c {
                    return Err(format!("ChunkSequential: assembly {assembly} got chunk {index}/{count}, want {next}/{c}"));
                }
                self.assemblies.insert(assembly, (next + 1, count));
            }
            Effect::ChunkDrop { assembly } => {
                self.assemblies.remove(&assembly);
            }
            _ => {}
        }
        Ok(())
    }

    fn on_ack(&mut self, k: &Tick<'_>, m: &MemoryUpdated) -> Result<(), String> {
        let (uid, n) = (m.update_id.as_str().to_owned(), self.acks.len());
        let rev = m.revision.map(|r| r.0);
        if m.outcome != UpdateOutcome::Committed || rev.is_none() {
            return Err(format!("AckHasRevision: {m:?}"));
        }
        let rev = rev.unwrap_or(0);
        if self.dead.contains(&uid) {
            return Err(format!("close per input: {uid} acknowledged, routed after the close"));
        }
        let Some(put) = self.puts.get(n).copied() else { return Err(format!("AckOnlyForAppliedUpdate: ack #{n} {uid} with {n} writes")) };
        if put.revision != rev || put.failed {
            return Err(format!("AckUidMatchesApplied: ack #{n} {uid}@{rev} at {} for write {put:?}", k.t));
        }
        // I6: acknowledged only once the store committed it, never before.
        match self.commit_at(n) {
            Some(c) if k.t >= c => {}
            c => return Err(format!("I6/ImmediateAckWhenOpen: ack #{n} {uid}@{rev} at {} before its commit {c:?}", k.t)),
        }
        if self.base.get(&uid).map(|b| b + 1) != Some(rev) {
            return Err(format!("AckRevisionBasePlusOne: {uid}@{rev}, sent with base {:?}", self.base.get(&uid)));
        }
        if self.acks.iter().any(|(_, u, _)| *u == uid) {
            return Err(format!("AckMetadataTracked: {uid} acknowledged twice"));
        }
        let body = k.sim.store().and_then(|s| s.bodies().get(n)).and_then(|b| serde_json::from_slice::<Value>(b).ok());
        if body.as_ref().and_then(|b| b["update_id"].as_str()) != Some(uid.as_str()) {
            return Err(format!("AckUidMatchesApplied: ack #{n} {uid}, the store wrote {body:?}"));
        }
        if let Some(joined) = self.good_streams.get(&uid)
            && serde_json::from_str::<Value>(joined).ok() != body
        {
            return Err(format!("ChunkUidMatchesDecodedPayload: {uid} wrote {body:?}"));
        }
        self.acks.push((k.t, uid, rev));
        Ok(())
    }

    /// When the fake store answers write `n`: commit(n) = max(natural(n), commit(n - 1)), where a
    /// write's natural commit is `STORE_DELAY` after it, or, if the store was paused then, the first
    /// resume after it (`None` while still paused).
    fn commit_at(&self, n: usize) -> Option<u64> {
        self.puts.iter().take(n + 1).try_fold(0, |last, put| {
            let natural = if put.held { self.resumes.iter().find(|r| **r >= put.tick).copied()? } else { put.tick + STORE_DELAY };
            Some(natural.max(last))
        })
    }

    /// The close per input: what phase A dropped is never written, and nothing is written once the
    /// tick began closed.
    fn close_per_input(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        for a in k.after_close() {
            match a {
                Act::Update { uid: Some(uid), .. } | Act::Chunk { uid, .. } => {
                    stats.bump(if k.closed_in_a() {
                        "memory updates routed after the close, in its tick"
                    } else {
                        "memory updates routed after the close"
                    });
                    self.dead.push(uid.clone());
                }
                _ => {}
            }
        }
        if closing(k.before) && k.new.iter().any(|(_, s)| matches!(effect_of(s), Some(Effect::StorePut { .. }))) {
            return Err(format!("ApplyOnlyWhenOpen: a store write in a tick that began {:?}", k.before));
        }
        let bodies = k.sim.store().map_or(&[][..], FakeStore::bodies);
        for body in bodies.get(self.bodies_seen..).unwrap_or_default() {
            let uid = serde_json::from_slice::<Value>(body).ok().and_then(|b| b["update_id"].as_str().map(str::to_owned));
            if uid.as_ref().is_some_and(|u| self.dead.contains(u)) {
                return Err(format!("close per input: the store wrote {uid:?}, routed after the close"));
            }
        }
        self.bodies_seen = bodies.len();
        Ok(())
    }

    /// `AckRevTracksState`: nothing the store committed before the close is left unacknowledged.
    fn ack_rev_tracks_state(&self, k: &Tick<'_>) -> Result<(), String> {
        if !k.new.iter().any(|(_, s)| matches!(s, Sent::Wire { out: Out::SessionClose, .. })) || self.failed_at.is_some() {
            return Ok(());
        }
        for (n, put) in self.puts.iter().enumerate().skip(self.acks.len()) {
            if let Some(commit) = self.commit_at(n)
                && k.t > k.fired(commit) + 2 * TICK
            {
                return Err(format!(
                    "AckRevTracksState: session.close at {} with write {put:?} committed at {commit}, not acknowledged",
                    k.t
                ));
            }
        }
        Ok(())
    }

    /// While open, an unpaused store's commit is acknowledged in the tick it arrives.
    fn check_late(&self, k: &Tick<'_>) -> Result<(), String> {
        if k.before != Phase::Open || k.after() != Phase::Open || self.failed_at.is_some() {
            return Ok(());
        }
        for (n, put) in self.puts.iter().enumerate().skip(self.acks.len()) {
            let Some(commit) = self.commit_at(n) else { break };
            if k.t > k.fired(commit) + 2 * TICK {
                return Err(format!("ImmediateAckWhenOpen: write {put:?} committed at {commit}, still not acknowledged"));
            }
        }
        Ok(())
    }
}

impl Model for Memory {
    fn act(&mut self, w: &mut Walk, at: u64) -> Act {
        match w.rng.pick(&[60, 50, 8]) {
            0 => self.inline(w, at),
            1 => self.chunk(w, at),
            _ => self.store(w, at),
        }
    }

    fn check(&mut self, k: &Tick<'_>, stats: &mut Stats) -> Result<(), String> {
        self.close_per_input(k, stats)?;
        for (_, s) in k.new {
            if let Some(e) = effect_of(s) {
                self.on_effect(k, e)?;
            }
            if let Sent::Wire { out: Out::MemoryUpdated(m), .. } = s {
                self.on_ack(k, m)?;
                stats.bump("memory acks");
            }
        }
        if let Some(f) = self.failed_at
            && self.acks.iter().any(|(_, _, r)| *r >= f)
        {
            return Err(format!("AckOnlyForAppliedUpdate: an ack at or after the failed write {f}"));
        }
        self.check_late(k)?;
        self.ack_rev_tracks_state(k)
    }

    fn finish(&mut self, w: &Walk, stats: &mut Stats) -> Result<(), String> {
        let reason = w.sim.schedule().close_reason();
        if self.failed_at.is_some() && self.puts.iter().any(|p| p.failed && !p.held) {
            stats.bump("store failures");
            if reason.is_none() {
                return Err("a failed store write left the session open".into());
            }
        }
        if reason == Some(CloseReason::StoreUnreadable) && self.failed_at.is_none() {
            return Err("closed store_unreadable without a failed write".into());
        }
        stats.add("store writes", u64::try_from(self.puts.len()).unwrap_or(0));
        Ok(())
    }
}
