//! One `e2e.memory_ack` row per acknowledged `memory.update`: received, applied, committed, queued
//! and written, matched by revision and then by the acknowledgement's event key.

use std::collections::VecDeque;

use portos_skydive_core::ids::IdStr;
use portos_skydive_core::latency::Decode;
use portos_skydive_core::latency::event::{AckStamps, Data};
use portos_skydive_core::time::MonoTime;

use super::stamps::protocol_id;
use super::{Bridge, CAP, EXPIRE_NS, Key, push};

const VERSION: u32 = 1;

#[derive(Clone, Copy, Default)]
struct Ack {
    revision: u64,
    update_id: Option<IdStr>,
    key: Option<Key>,
    received: Option<MonoTime>,
    applied: Option<MonoTime>,
    committed: Option<MonoTime>,
    queued: Option<MonoTime>,
    sent: Option<MonoTime>,
}

impl Ack {
    fn first(&self) -> MonoTime {
        [self.received, self.applied, self.committed, self.queued].into_iter().flatten().min().unwrap_or(MonoTime(0))
    }
}

#[derive(Default)]
pub(super) struct Acks {
    open: VecDeque<Ack>,
    /// Acknowledgements written to the transport, possibly before their route was seen.
    written: VecDeque<(Key, MonoTime)>,
}

impl Acks {
    fn update(&mut self, bridge: &mut Bridge, revision: u64, set: impl FnOnce(&mut Ack)) {
        let i = self.open.iter().position(|a| a.revision == revision).unwrap_or_else(|| {
            if self.open.len() == CAP
                && let Some(old) = self.open.pop_front()
            {
                emit(bridge, &old, old.first());
            }
            self.open.push_back(Ack { revision, ..Ack::default() });
            self.open.len().saturating_sub(1)
        });
        if let Some(ack) = self.open.get_mut(i) {
            set(ack);
        }
    }

    pub(super) fn mark(&mut self, bridge: &mut Bridge, marker: Decode, at: MonoTime) {
        match marker {
            Decode::MemoryApplied { received, revision } => {
                self.update(bridge, revision, |a| (a.received, a.applied) = (Some(received), Some(at)));
            }
            Decode::MemoryCommitted { committed, revision } => self.update(bridge, revision, |a| a.committed = Some(committed)),
            _ => {}
        }
    }

    pub(super) fn queued(&mut self, bridge: &mut Bridge, update_id: IdStr, revision: u64, key: Key, at: MonoTime) {
        self.update(bridge, revision, |a| (a.update_id, a.key, a.queued) = (protocol_id(update_id), Some(key), Some(at)));
    }

    pub(super) fn written(&mut self, key: Key, at: MonoTime) {
        push(&mut self.written, (key, at));
    }

    pub(super) fn poll(&mut self, bridge: &mut Bridge, now: MonoTime, closing: bool) {
        for ack in self.open.iter_mut().filter(|a| a.sent.is_none() && a.key.is_some()) {
            if let Some(i) = self.written.iter().position(|(key, _)| Some(*key) == ack.key) {
                ack.sent = self.written.remove(i).map(|(_, at)| at);
            }
        }
        self.written.retain(|(_, at)| now.saturating_since(*at) < EXPIRE_NS && !closing);
        self.open.retain(|a| {
            let done = a.sent.is_some() || closing || now.saturating_since(a.first()) >= EXPIRE_NS;
            if done {
                emit(bridge, a, now);
            }
            !done
        });
    }
}

fn emit(bridge: &mut Bridge, a: &Ack, now: MonoTime) {
    let at = |time: Option<MonoTime>| time.map(|time| bridge.relative(time));
    let stamps = AckStamps {
        received_ns: at(a.received),
        applied_ns: at(a.applied),
        committed_ns: at(a.committed),
        ack_queued_ns: at(a.queued),
        ack_sent_ns: at(a.sent),
    };
    bridge.diagnostic(now, Data::MemoryAck { ack_version: VERSION, update_id: a.update_id, revision: a.revision, stamps });
}
