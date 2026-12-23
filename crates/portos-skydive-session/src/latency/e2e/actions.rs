use super::turns::Turn;
use super::visual::Frame;
use portos_skydive_core::latency::{
    CommandKind,
    e2e::{Measurement, Outcome, Quality, Reason, Source},
};
use portos_skydive_core::time::NS_PER_US;

#[derive(Clone, Copy)]
pub(super) struct Action {
    pub id: u64,
    pub turn: Option<u64>,
    pub batch: u64,
    pub kind: CommandKind,
    pub ready: u64,
    pub input: Option<u64>,
    pub last: Option<u64>,
    pub result: Option<(u64, Outcome)>,
    pub epoch: u32,
    pub region: u64,
    pub reason: Option<Reason>,
    pub cutoff: Option<u64>,
    /// First input of a later visual action that could explain the same pixels.
    pub until: Option<u64>,
    /// First input of any later visual action: it may show the response marker.
    pub marker_until: Option<u64>,
}

fn us(from: u64, to: u64) -> Option<u64> {
    to.checked_sub(from).map(|v| v / NS_PER_US)
}

impl Action {
    pub fn new(id: u64, turn: Option<u64>, batch: u64, kind: CommandKind, ready: u64) -> Self {
        Self {
            id,
            turn,
            batch,
            kind,
            ready,
            input: None,
            last: None,
            result: None,
            epoch: 0,
            region: 0,
            reason: None,
            cutoff: None,
            until: None,
            marker_until: None,
        }
    }

    pub fn actionable(self) -> bool {
        !matches!(
            self.kind,
            CommandKind::Stop
                | CommandKind::Hangup
                | CommandKind::ConfirmCancel
                | CommandKind::Task
                | CommandKind::Unknown
                | CommandKind::Invalid
        )
    }

    pub fn visual(self) -> bool {
        matches!(self.kind, CommandKind::Scroll | CommandKind::Click)
    }

    pub fn outcome(self) -> Outcome {
        self.result.map_or(Outcome::Unknown, |(_, o)| o)
    }

    pub fn unavailable(self, turn: Option<Turn>) -> Option<Reason> {
        if self.reason.is_some() {
            return self.reason;
        }
        match self.outcome() {
            Outcome::Failed => return Some(Reason::Failed),
            Outcome::Interrupted => return Some(Reason::Interrupted),
            Outcome::Declined => return Some(Reason::Declined),
            Outcome::Skipped => return Some(Reason::Skipped),
            _ => {}
        }
        let Some(turn) = turn else { return Some(Reason::InsufficientEvidence) };
        if !self.actionable() {
            return Some(Reason::NonVisual);
        }
        if let (Some(end), Some(d)) = (turn.end, turn.decision)
            && d < end
        {
            return Some(Reason::EarlyDecision);
        }
        if !self.visual() {
            return Some(Reason::NonVisual);
        }
        None
    }

    pub fn measure(self, turn: Option<Turn>, visible: Option<(Frame, Quality)>, reason: Option<Reason>) -> Measurement {
        let end = turn.and_then(|t| t.end);
        let d = turn.filter(|_| self.actionable()).and_then(|t| t.decision);
        let v = visible.map(|(f, _)| f.at);
        let i = self.input;
        let early = d.zip(end).filter(|(d, e)| d < e).and_then(|(d, e)| i64::try_from((e - d) / NS_PER_US).ok()).map(|n| -n);
        let source = turn.map_or(Source::Unknown, |t| t.source);
        Measurement {
            source,
            kind: self.kind,
            outcome: self.outcome(),
            reason,
            request_to_decision_us: end.zip(d).and_then(|(e, d)| us(e, d)),
            command_offset_us: d.and_then(|d| us(d, self.ready)),
            decision_to_visible_us: v.and_then(|v| us(self.ready, v)),
            request_to_visible_us: end.zip(v).and_then(|(e, v)| us(e, v)),
            decision_to_input_us: i.and_then(|i| us(self.ready, i)),
            input_to_visible_us: i.zip(v).and_then(|(i, v)| us(i, v)),
            execution_us: self.result.and_then(|(t, _)| us(self.ready, t)),
            early_decision_us: early,
            speech_quality: (source == Source::Voice && end.is_some()).then_some(Quality::VadEstimate),
            visual_quality: visible.map(|(_, q)| q),
        }
    }
}
