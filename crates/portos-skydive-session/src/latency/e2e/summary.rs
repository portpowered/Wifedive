use super::super::histogram::Histogram;
use portos_skydive_core::latency::{
    CommandKind,
    e2e::{Coverage, Measurement, Outcome, Reason, Source, Summary},
};
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Totals {
    summary: Summary,
    hist: BTreeMap<(Source, CommandKind, &'static str), Histogram>,
}

fn count(c: &mut Coverage, m: Measurement, expired: bool) {
    c.eligible += u64::from(matches!(m.kind, CommandKind::Scroll | CommandKind::Click));
    c.measured += u64::from(m.request_to_visible_us.is_some());
    c.ambiguous += u64::from(matches!(m.reason, Some(Reason::AmbiguousTurn | Reason::AmbiguousChange)));
    c.interrupted += u64::from(m.outcome == Outcome::Interrupted);
    c.missing_frame += u64::from(m.reason == Some(Reason::MissingFrame));
    c.expired += u64::from(expired);
    c.dropped += u64::from(m.reason == Some(Reason::Dropped));
}

impl Totals {
    pub fn record(&mut self, m: Measurement, first: bool, expired: bool) {
        let group = self.summary.groups.entry(m.source).or_default().entry(m.kind).or_default();
        count(&mut group.coverage, m, expired);
        count(&mut self.summary.coverage, m, expired);
        self.summary.last = Some(m);
        if let Some(reason) = m.reason {
            *self.summary.unmeasured.entry(reason).or_default() += 1;
        }
        for (name, value) in [
            ("request_to_decision", m.request_to_decision_us.filter(|_| first)),
            ("decision_to_visible", m.decision_to_visible_us),
            ("request_to_visible", m.request_to_visible_us),
            ("decision_to_input", m.decision_to_input_us),
            ("input_to_visible", m.input_to_visible_us),
            ("command_offset", m.command_offset_us),
            ("execution", m.execution_us),
        ] {
            if let Some(value) = value {
                let h = self.hist.entry((m.source, m.kind, name)).or_default();
                h.record(value);
                group.distributions.insert(name.into(), h.summary());
            }
        }
    }

    pub fn summary(&self, drops: u64) -> Summary {
        let mut summary = self.summary.clone();
        summary.version = 1;
        summary.dropped_observations = drops;
        summary.coverage.dropped = drops;
        summary
    }
}
