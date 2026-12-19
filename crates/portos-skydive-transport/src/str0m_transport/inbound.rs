use std::collections::VecDeque;

use crate::transport::Inbound;

/// What the link thread's counters hold that readers have not seen, least to most urgent.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(super) enum Unpublished {
    Nothing,
    Counts,
    /// A phase stamp: published before the event that reports it, waiting for the lock.
    Phases,
}

/// Inbound events the caller has not taken yet, and the bytes they hold.
#[derive(Default)]
pub(super) struct Backlog {
    pub(super) events: VecDeque<Inbound>,
    pub(super) bytes: usize,
}

impl Backlog {
    pub(super) fn push_back(&mut self, event: Inbound) {
        self.bytes = self.bytes.saturating_add(inbound_bytes(&event));
        self.events.push_back(event);
    }

    pub(super) fn push_front(&mut self, event: Inbound) {
        self.bytes = self.bytes.saturating_add(inbound_bytes(&event));
        self.events.push_front(event);
    }

    pub(super) fn pop_front(&mut self) -> Option<Inbound> {
        let event = self.events.pop_front()?;
        self.bytes = self.bytes.saturating_sub(inbound_bytes(&event));
        Some(event)
    }

    pub(super) fn len(&self) -> usize {
        self.events.len()
    }

    /// Queues a send-buffer report, replacing one the caller has not taken yet if it is last.
    pub(super) fn report(&mut self, report: Inbound) {
        match self.events.back_mut() {
            Some(last @ Inbound::Buffered { .. }) => *last = report,
            _ => self.push_back(report),
        }
    }
}

/// The payload bytes an inbound event holds.
fn inbound_bytes(event: &Inbound) -> usize {
    match event {
        Inbound::Text(text) | Inbound::ReceivedText { text, .. } => text.len(),
        Inbound::Binary(bytes) | Inbound::Audio { opus: bytes, .. } => bytes.len(),
        _ => 0,
    }
}
