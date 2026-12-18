use portos_skydive_core::latency::e2e::Source;

#[derive(Clone, Copy)]
pub(super) struct Turn {
    pub id: u64,
    pub source: Source,
    pub start: u64,
    pub end: Option<u64>,
    pub first_batch: Option<u64>,
    pub decision: Option<u64>,
    pub first_action: Option<u64>,
    pub evidence: Option<u64>,
    pub closed: bool,
}

impl Turn {
    pub fn new(id: u64, source: Source, start: u64) -> Self {
        Self {
            id,
            source,
            start,
            end: (source == Source::Typed).then_some(start),
            first_batch: None,
            decision: None,
            first_action: None,
            evidence: None,
            closed: false,
        }
    }

    fn candidate(self, at: u64) -> bool {
        !self.closed && at >= self.start && at.saturating_sub(self.end.unwrap_or(self.start)) <= super::WINDOW
    }
}

impl super::Engine {
    // A fresh receipt for a still-unanswered submission takes precedence
    // over a continuation. Two such receipts cannot identify a unique turn.
    pub(crate) fn active(&self, at: u64) -> Option<u64> {
        let candidates = self.turns.iter().filter(|t| t.candidate(at));
        let confirmed = candidates.clone().filter(|t| t.evidence.is_some_and(|time| time <= at));
        let mut pending = confirmed.clone().filter(|t| t.decision.is_none());
        if let Some(t) = pending.next() {
            return pending.next().is_none().then_some(t.id);
        }
        let mut confirmed = confirmed;
        if let Some(t) = confirmed.next() {
            return confirmed.next().is_none().then_some(t.id);
        }
        let mut candidates = candidates;
        let first = candidates.next()?;
        candidates.next().is_none().then_some(first.id)
    }

    pub(super) fn contested(&self, at: u64) -> bool {
        self.turns.iter().filter(|t| t.candidate(at)).nth(1).is_some()
    }

    pub(super) fn bind(&mut self, id: u64, at: u64, action: u64) {
        for t in &mut self.turns {
            if t.id == id {
                // An ambiguous batch may only have acquired its turn at admission.
                t.first_batch = Some(t.first_batch.map_or(at, |first| first.min(at)));
                t.decision.get_or_insert(at);
                t.first_action.get_or_insert(action);
            } else if t.candidate(at) && t.decision.is_some() {
                t.closed = true;
            }
        }
    }
}
