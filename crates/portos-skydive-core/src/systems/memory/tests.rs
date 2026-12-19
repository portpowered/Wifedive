use super::*;
use crate::bounded::TextRef;
use crate::fresh::InputContext;
use crate::ids::Epoch;
use crate::input::MarkRing;
use crate::input::views::{CommandsView, ContextView, GuardView, Phase, PhaseView};
use crate::wire::types::{
    InlineUpdate, MemoryUpdated, Out, RejectReason, Rejected, TaskChanges, TextSpan, UpdateChunk, UpdateHeader, UpdateOutcome,
};

const REV: u64 = 11_144;

fn now(ms: u64) -> Now {
    Now { mono: MonoTime::from_ms(ms), ntp: crate::time::NtpMs(ms) }
}
fn id(s: &str) -> IdStr {
    IdStr::new(s).unwrap()
}
const AT: TextAt = TextAt::Held(TextRef(3));
const BODY: TextSpan = TextSpan::new(10, 20);

fn inline(uid: Option<&str>, base: Option<u64>) -> MemoryInput {
    let u = InlineUpdate { update_id: uid.map(id), base_revision: base.map(Revision), next_task_id: None, body: BODY };
    MemoryInput::Update { msg: MemoryUpdate { update: Some(u), chunk: None }, at: AT }
}
fn chunk(uid: &str, index: u32, count: u32, len: u32) -> MemoryInput {
    let c = UpdateChunk { update_id: id(uid), index, count, data: TextSpan::new(index, 4), len };
    MemoryInput::Update { msg: MemoryUpdate { update: None, chunk: Some(c) }, at: AT }
}
fn ready(uid: &str, index: u32, count: u32, len: u32, slot: u32) -> MemoryInput {
    MemoryInput::Chunk(ChunkReady { update_id: id(uid), index, count, len, slot })
}
fn slot_part(job: u32, index: u8, count: u8, slot: u32, len: u32) -> Effect {
    Effect::ChunkPut { assembly: job, index, count, data: JobRef::Slot { slot, len }, tasks: TaskQuery::default() }
}
fn assembled(job: u32, uid: Option<&str>, base: Option<u64>) -> MemoryInput {
    MemoryInput::Assembled(Assembled {
        assembly: job,
        header: Ok(UpdateHeader { update_id: uid.map(id), base_revision: base.map(Revision), tasks: TaskChanges::default() }),
    })
}
fn put(rev: u64, update: JobRef) -> Effect {
    Effect::StorePut { revision: Revision(rev), update }
}
fn held(span: TextSpan) -> JobRef {
    JobRef::Text { at: AT, span }
}
fn ack(uid: &str, rev: u64) -> Effect {
    Effect::Wire(Out::MemoryUpdated(MemoryUpdated {
        update_id: id(uid),
        outcome: UpdateOutcome::Committed,
        revision: Some(Revision(rev)),
        reason: None,
    }))
}
fn part(job: u32, index: u8, count: u8) -> Effect {
    Effect::ChunkPut { assembly: job, index, count, data: held(TextSpan::new(u32::from(index), 4)), tasks: TaskQuery::default() }
}

struct Rig {
    m: Memory,
    out: Outbox,
    lane: CloseLane,
    marks: MarkRing<64>,
    phase: Phase,
}

impl Rig {
    /// Started at revision 11144.
    fn new() -> Self {
        let mut r = Self { m: Memory::new(), out: Outbox::new(), lane: CloseLane::new(), marks: MarkRing::new(), phase: Phase::Open };
        r.input(0, MemoryInput::Start { revision: Revision(REV) });
        r
    }
    fn input(&mut self, at: u64, i: MemoryInput) {
        self.m.on_input(now(at), i, &mut MemoryPorts { close: &mut self.lane, outbox: &mut self.out, tasks: None });
        assert_eq!(self.m.check(), Ok(()));
    }
    fn update(&mut self, at: u64) {
        let views = Views {
            context: ContextView { ctx: InputContext::new(), newest: None, epoch: Epoch(1), marks: &self.marks },
            commands: CommandsView::default(),
            guard: GuardView::default(),
            phase: PhaseView { phase: self.phase },
        };
        self.m.update(now(at), &views, MemoryInbox, &mut MemoryPorts { close: &mut self.lane, outbox: &mut self.out, tasks: None });
        assert_eq!(self.m.check(), Ok(()));
    }
    fn effects(&mut self) -> Vec<Effect> {
        let mut v = Vec::new();
        while let Some(e) = self.out.pop() {
            v.push(e);
        }
        v
    }
    fn refused(&self) -> u32 {
        self.m.counts().refused
    }
}

#[test]
fn an_inline_update_is_put_and_acknowledged_only_after_the_commit_with_base_plus_one() {
    let mut r = Rig::new();
    r.input(1, inline(Some("upd:1"), Some(REV)));
    assert_eq!(r.effects(), [put(REV + 1, held(BODY))]);
    assert_eq!((r.m.applied(), r.m.committed()), (Revision(REV + 1), Revision(REV)));
    r.update(2);
    assert!(r.effects().is_empty(), "nothing before the store commits");
    r.input(3, MemoryInput::StoreCommitted(Revision(REV + 1)));
    assert_eq!(r.effects(), [ack("upd:1", REV + 1)]);
    assert_eq!(r.m.committed(), Revision(REV + 1));
}

#[test]
fn stale_missing_base_missing_id_both_and_no_body_are_refused_without_an_ack() {
    let mut r = Rig::new();
    r.input(1, inline(Some("upd:1"), Some(REV - 1)));
    r.input(1, inline(Some("upd:1"), Some(REV + 1)));
    r.input(1, inline(Some("upd:1"), None));
    r.input(1, inline(None, Some(REV)));
    let MemoryInput::Update { msg: mut both, at } = inline(Some("upd:1"), Some(REV)) else { unreachable!() };
    let MemoryInput::Update { msg: c, .. } = chunk("upd:1", 0, 1, 10) else { unreachable!() };
    both.chunk = c.chunk;
    r.input(1, MemoryInput::Update { msg: both, at });
    r.input(1, MemoryInput::Update { msg: MemoryUpdate { update: None, chunk: None }, at });
    assert_eq!(r.refused(), 6);
    assert!(r.effects().is_empty());
    assert_eq!(r.m.applied(), Revision(REV));
    r.input(2, MemoryInput::StoreCommitted(Revision(REV + 1)));
    assert!(r.effects().is_empty(), "a commit with nothing waiting sends nothing");
    assert_eq!(r.m.counts().unmatched, 1);
}

#[test]
fn acks_leave_in_update_order_when_the_store_commits_in_a_burst() {
    let mut r = Rig::new();
    for n in 0..5 {
        r.input(1, inline(Some(&format!("upd:{n}")), Some(REV + n)));
    }
    assert_eq!(r.effects().len(), 5);
    for n in 0..5 {
        r.input(9, MemoryInput::StoreCommitted(Revision(REV + n + 1)));
    }
    let want: Vec<Effect> = (0..5).map(|n| ack(&format!("upd:{n}"), REV + n + 1)).collect();
    assert_eq!(r.effects(), want);
}

#[test]
fn a_full_ack_ring_closes_with_client_overloaded_and_does_not_accept() {
    let mut r = Rig::new();
    for n in 0..ACKS as u64 {
        r.input(1, inline(Some("u"), Some(REV + n)));
    }
    assert!(r.lane.is_empty());
    r.input(1, inline(Some("u"), Some(REV + ACKS as u64)));
    assert_eq!(r.lane.take(), Some(CloseReason::ClientOverloaded(Overflow::full(OverflowSource::MemoryAcks, ACKS))));
    assert_eq!(r.m.applied(), Revision(REV + ACKS as u64));
}

#[test]
fn store_failed_closes_store_unreadable_and_nothing_more_is_acknowledged() {
    let mut r = Rig::new();
    r.input(1, inline(Some("upd:1"), Some(REV)));
    r.input(1, inline(Some("upd:2"), Some(REV + 1)));
    r.effects();
    r.input(2, MemoryInput::StoreFailed);
    assert_eq!(r.lane.take(), Some(CloseReason::StoreUnreadable));
    r.input(3, MemoryInput::StoreCommitted(Revision(REV + 1)));
    r.input(3, inline(Some("upd:3"), Some(REV + 2)));
    assert!(r.effects().is_empty());
}

#[test]
fn chunks_go_to_the_job_and_the_joined_update_is_put_then_acknowledged() {
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 0, 3, 32_768));
    r.input(2, chunk("upd:c", 1, 3, 1));
    r.input(3, chunk("upd:c", 2, 3, 100));
    assert_eq!(r.effects(), [part(0, 0, 3), part(0, 1, 3), part(0, 2, 3)]);
    assert_eq!(r.m.applied(), Revision(REV), "not accepted before the header is known");
    r.input(4, assembled(0, Some("upd:c"), Some(REV)));
    assert_eq!(r.effects(), [put(REV + 1, JobRef::Assembly(0))]);
    assert_eq!(r.m.deadline(), None);
    r.input(5, MemoryInput::StoreCommitted(Revision(REV + 1)));
    assert_eq!(r.effects(), [ack("upd:c", REV + 1)]);
}

#[test]
fn a_commit_naming_another_revision_than_the_oldest_ack_breaks_commits_match_acks() {
    let mut r = Rig::new();
    r.input(1, inline(Some("upd:1"), Some(REV)));
    r.input(1, inline(Some("upd:2"), Some(REV + 1)));
    r.effects();
    // A store that answered out of order: the ack still leaves in update order, and the check fails.
    r.m.on_input(
        now(2),
        MemoryInput::StoreCommitted(Revision(REV + 2)),
        &mut MemoryPorts { close: &mut r.lane, outbox: &mut r.out, tasks: None },
    );
    assert_eq!(r.effects(), [ack("upd:1", REV + 1)]);
    assert_eq!(r.m.check(), Err(Violation::new("memory", "commits-match-acks")));
}

#[test]
fn a_chunk_out_of_order_is_refused_and_breaks_the_open_assembly() {
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 1, 2, 10));
    assert!(r.effects().is_empty(), "index 1 before 0");
    r.input(2, chunk("upd:c", 0, 3, 10));
    r.input(3, chunk("upd:c", 2, 3, 10));
    assert_eq!(r.effects(), [part(0, 0, 3), Effect::ChunkDrop { assembly: 0 }]);
    assert_eq!((r.refused(), r.m.counts().assemblies_dropped, r.m.deadline()), (2, 1, None));
    r.input(4, chunk("upd:c", 1, 3, 10));
    assert!(r.effects().is_empty(), "the stream does not resume");
}

#[test]
fn an_interleaved_chunk_is_refused_and_the_open_assembly_goes_on() {
    let mut r = Rig::new();
    r.input(1, chunk("upd:a", 0, 2, 10));
    r.input(2, chunk("upd:b", 0, 1, 10));
    r.input(2, chunk("upd:a", 1, 3, 10));
    r.input(3, chunk("upd:a", 1, 2, 10));
    assert_eq!(r.effects(), [part(0, 0, 2), part(0, 1, 2)]);
    assert_eq!(r.refused(), 2);
    r.input(4, assembled(0, Some("upd:a"), Some(REV)));
    assert_eq!(r.effects(), [put(REV + 1, JobRef::Assembly(0))]);
}

#[test]
fn oversize_empty_and_out_of_range_chunks_are_refused() {
    let mut r = Rig::new();
    r.input(1, chunk("u", 0, 1, CHUNK_BYTES_MAX + 1));
    r.input(1, chunk("u", 0, 1, 0));
    r.input(1, chunk("u", 0, 0, 10));
    r.input(1, chunk("u", 0, CHUNKS_MAX + 1, 10));
    r.input(1, chunk("u", 1, 1, 10));
    assert!(r.effects().is_empty());
    assert_eq!((r.refused(), r.m.deadline()), (5, None));
    r.input(2, chunk("u", 0, CHUNKS_MAX, CHUNK_BYTES_MAX));
    assert_eq!(r.effects(), [part(0, 0, 255)]);
    r.input(3, chunk("u", 1, CHUNKS_MAX, 0));
    assert_eq!(r.effects(), [Effect::ChunkDrop { assembly: 0 }], "an empty chunk breaks the open assembly");
}

#[test]
fn a_joined_update_with_another_uid_a_stale_base_or_no_bytes_is_dropped_without_an_ack() {
    let mut r = Rig::new();
    let cases = [
        assembled(0, Some("upd:other"), Some(REV)),
        assembled(1, Some("upd:c"), Some(REV + 1)),
        assembled(2, None, Some(REV)),
        MemoryInput::Assembled(Assembled { assembly: 3, header: Err(Rejected::new(RejectReason::MissingField("data"))) }),
    ];
    for (job, case) in cases.into_iter().enumerate() {
        r.input(1, chunk("upd:c", 0, 1, 10));
        r.input(2, case);
        let job = u32::try_from(job).unwrap();
        assert_eq!(r.effects(), [part(job, 0, 1), Effect::ChunkDrop { assembly: job }]);
    }
    assert_eq!((r.refused(), r.m.counts().assemblies_dropped, r.m.applied()), (4, 4, Revision(REV)));
}

#[test]
fn a_joined_body_the_reference_cannot_decode_closes_before_any_store_write() {
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 0, 1, 10));
    r.input(2, MemoryInput::Assembled(Assembled { assembly: 0, header: Err(Rejected::new(RejectReason::BadEvent("next_task_id"))) }));
    assert_eq!(r.effects(), [part(0, 0, 1), Effect::ChunkDrop { assembly: 0 }], "no StorePut");
    assert_eq!((r.lane.take(), r.m.applied()), (Some(CloseReason::ProtocolError), Revision(REV)));
}

#[test]
fn a_stalled_assembly_is_dropped_10_s_after_its_last_chunk_and_late_answers_are_unmatched() {
    // Complete, and the job answers within 10 s of the last chunk.
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 0, 1, 10));
    assert_eq!(r.m.deadline(), Some(MonoTime::from_ms(10_001)), "waiting for the job's answer");
    r.update(10_000);
    assert_eq!(r.effects(), [part(0, 0, 1)]);
    r.input(10_000, assembled(0, Some("upd:c"), Some(REV)));
    assert_eq!(r.effects(), [put(REV + 1, JobRef::Assembly(0))]);
    assert_eq!(r.m.deadline(), None);

    // Complete, and the job never answers: the assembly is dropped, not wedged.
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 0, 1, 10));
    r.effects();
    r.update(10_001);
    assert_eq!(r.effects(), [Effect::ChunkDrop { assembly: 0 }]);
    assert_eq!((r.m.counts().assemblies_dropped, r.m.deadline()), (1, None));
    r.input(10_002, chunk("upd:e", 0, 1, 10));
    assert_eq!(r.effects(), [part(1, 0, 1)], "the next chunked update gets through");

    let mut r = Rig::new();
    r.input(1_000, chunk("upd:c", 0, 3, 10));
    r.input(4_000, chunk("upd:c", 1, 3, 10));
    assert_eq!(r.m.deadline(), Some(MonoTime::from_ms(14_000)));
    r.effects();
    r.update(13_995);
    assert!(r.effects().is_empty());
    r.update(14_000);
    assert_eq!(r.effects(), [Effect::ChunkDrop { assembly: 0 }]);
    assert_eq!(r.m.deadline(), None);
    r.input(14_001, assembled(0, Some("upd:c"), Some(REV)));
    assert!(r.effects().is_empty());
    assert_eq!(r.m.counts().unmatched, 1);
}

#[test]
fn closing_cancels_the_assembly_deadline() {
    let mut r = Rig::new();
    r.input(1, chunk("upd:c", 0, 2, 10));
    r.effects();
    r.phase = Phase::Closing;
    r.update(2);
    assert_eq!(r.m.deadline(), None);
}

#[test]
fn a_decoded_chunk_is_put_from_its_slot_and_a_refused_one_releases_its_slot() {
    let mut r = Rig::new();
    r.input(1, ready("upd:c", 0, 2, 32_768, 7));
    assert_eq!(r.effects(), [slot_part(0, 0, 2, 7, 32_768)]);
    // Interleaved: refused, the open assembly goes on, the slot goes back.
    r.input(2, ready("upd:b", 0, 1, 10, 8));
    assert_eq!(r.effects(), [Effect::ChunkRelease { slot: 8 }]);
    r.input(3, ready("upd:c", 1, 2, 5, 9));
    assert_eq!(r.effects(), [slot_part(0, 1, 2, 9, 5)]);
    r.input(4, assembled(0, Some("upd:c"), Some(REV)));
    assert_eq!(r.effects(), [put(REV + 1, JobRef::Assembly(0))]);
    assert_eq!(r.refused(), 1);
}

#[test]
fn a_decoded_chunk_out_of_order_breaks_the_assembly_and_releases_its_slot() {
    let mut r = Rig::new();
    r.input(1, ready("upd:c", 0, 3, 10, 1));
    r.input(2, ready("upd:c", 2, 3, 10, 2));
    assert_eq!(r.effects(), [slot_part(0, 0, 3, 1, 10), Effect::ChunkDrop { assembly: 0 }, Effect::ChunkRelease { slot: 2 }]);
    r.input(3, ready("upd:c", 0, 0, 10, 3));
    r.input(3, ready("upd:c", 1, 1, 10, 4));
    assert_eq!(r.effects(), [Effect::ChunkRelease { slot: 3 }, Effect::ChunkRelease { slot: 4 }]);
    assert_eq!((r.refused(), r.m.counts().assemblies_dropped), (3, 1));
}
