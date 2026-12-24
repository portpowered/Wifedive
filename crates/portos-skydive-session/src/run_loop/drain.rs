//! Phase A's feed: take what the rings hold as stamped core inputs (core
//! spec 3.2, 7). Never blocks, and never takes more than the schedule has room for (`room`): the
//! answers the loop owes, a parked text and every ring item count against it, and the rest waits
//! (in `Owed`, parked, or in its ring) for a later tick, sorted by its original stamp when it comes.

use portos_skydive_core::input::{Input, InputKind, Source};
use portos_skydive_core::schedule::{INPUT_CAP, Schedule, TextRefused};
use portos_skydive_core::systems::text_input::TEXT_MAX;
use portos_skydive_core::time::MonoTime;
use portos_skydive_core::wire::types::TextSource;

use super::route::{OWED_SLOTS, Owed};
use super::stats::DrainCounts;

use crate::edge::transport::{FromTransport, from_transport};
use crate::edge::{FromUi, UiIn, from_ui};
use crate::rings::{RingRx, Rings, Stamped, cap};

/// The ingress ring holds further reports in order. Transport retention can never take the
/// 256 core slots reserved for local reports, even when `BatchReady` fills every tick.
const TRANSPORT_BUFFER_CAP: usize = INPUT_CAP / 2;

/// The loop's scratch for one tick's inputs, allocated once.
pub(super) struct Drain {
    pub inputs: Vec<Input>,
    /// A data-channel text the schedule had no room for: offered first next tick, and nothing from
    /// the transport overtakes it.
    parked_text: Option<Stamped<(String, Option<MonoTime>)>>,
    pub(super) origin: Option<crate::edge::input::InstantMap>,
    /// The same for the user's text.
    parked_ui: Option<Stamped<(String, TextSource)>>,
    pub counts: DrainCounts,
    /// Bytes of text this tick handed the schedule to decode (data channel and typed).
    pub text_bytes: u64,
}

impl Drain {
    pub fn new() -> Self {
        Self {
            inputs: Vec::with_capacity(INPUT_CAP.saturating_add(OWED_SLOTS)),
            parked_text: None,
            origin: None,
            parked_ui: None,
            counts: DrainCounts::default(),
            text_bytes: 0,
        }
    }

    /// Fills `inputs`: what the last tick owes first, then local rings before transport, then the
    /// capture ring again. A command read just now can name a frame whose mark came after the first
    /// look at that ring (if this thread was held up in between); without the mark it would be stale.
    pub fn drain(&mut self, s: &mut Schedule, rings: &mut Rings, owed: &mut Owed, now: MonoTime) {
        self.text_bytes = 0;
        if self.room(s) {
            let failure = owed.transport_failure.take().or_else(|| take_transport_overflow(rings, owed));
            self.inputs.extend(failure);
        }
        let n = owed.inputs.len().min(self.free(s));
        self.inputs.extend(owed.inputs.drain(..n));
        self.ui(s, &mut rings.ui);
        self.kinds(s, &mut rings.capture, Source::Capture, cap::CAPTURE + 1);
        self.kinds(s, &mut rings.executor, Source::Executor, cap::EXECUTOR);
        self.hooks(s, &mut rings.hooks);
        self.kinds(s, &mut rings.job, Source::Job, cap::JOB);
        self.kinds(s, &mut rings.store, Source::Store, cap::STORE);
        self.transport(s, rings, owed, now);
        self.kinds(s, &mut rings.capture, Source::Capture, cap::CAPTURE + 1);
    }

    /// Inputs the schedule can still take this tick.
    fn free(&self, s: &Schedule) -> usize {
        INPUT_CAP.saturating_sub(s.buffered()).saturating_sub(self.inputs.len())
    }

    fn room(&self, s: &Schedule) -> bool {
        self.free(s) > 0
    }

    fn transport(&mut self, s: &mut Schedule, rings: &mut Rings, owed: &mut Owed, now: MonoTime) {
        let start = self.inputs.len();
        let allowance = TRANSPORT_BUFFER_CAP.saturating_sub(s.buffered_transport()).min(self.free(s));
        // A parked text goes first, and nothing from the transport overtakes it (spec 8).
        if allowance == 0 {
            return;
        }
        if let Some(p) = self.parked_text.take()
            && !self.offer_text(s, p)
        {
            return;
        }
        #[cfg(test)]
        if let Some(before_read) = rings.before_transport.take() {
            before_read(&mut rings.transport);
        }
        let rx = &mut rings.transport;
        for _ in 0..allowance.saturating_sub(self.inputs.len().saturating_sub(start)) {
            let Some(Stamped { stamp, seq, item }) = rx.try_next() else { break };
            match from_transport(item, stamp) {
                // The core hears a lost transport once, whoever says so first.
                FromTransport::Input(InputKind::TransportLost) if core::mem::replace(&mut owed.transport_lost, true) => {
                    self.counts.lost_repeats = self.counts.lost_repeats.saturating_add(1);
                }
                FromTransport::Text(..) if owed.transport_lost => {}
                FromTransport::Input(kind) => self.inputs.push(Input::new(stamp, seq, kind)),
                // Even after the transport is lost: the core drops it and frees its job slot.
                FromTransport::Chunk(chunk, at) => {
                    let received = at.zip(self.origin).map(|(at, origin)| origin.at(at));
                    self.inputs.push(Input { received, ..Input::new(stamp, seq, InputKind::ChunkReady(chunk)) });
                }
                FromTransport::Text(text, at) => {
                    let received = at.zip(self.origin).map(|(at, origin)| origin.at(at));
                    if !self.offer_text(s, Stamped { stamp, seq, item: (text, received) }) {
                        return;
                    }
                }
                FromTransport::Ignored => self.counts.ignored = self.counts.ignored.saturating_add(1),
            }
        }
        // The pump publishes overflow before dropping the ingress sender. Once disconnected,
        // poll the terminal channel again before attributing the loss to an unreported failure.
        if rx.is_disconnected() && !owed.transport_lost && self.inputs.len().saturating_sub(start) < allowance {
            let failure = take_transport_overflow(rings, owed).unwrap_or_else(|| {
                owed.transport_lost = true;
                self.counts.transport_gone = true;
                Input::new(now, rings.transport.next_seq(), InputKind::TransportLost)
            });
            self.inputs.push(failure);
        }
    }

    /// Offers a data-channel text to the schedule; false when it has no room now (the text is
    /// parked, and nothing from the transport may follow it this tick).
    fn offer_text(&mut self, s: &mut Schedule, p: Stamped<(String, Option<MonoTime>)>) -> bool {
        // Leave room for one maximum-length UI message even when the core retains transport text.
        let held = if p.item.0.len() <= portos_skydive_core::wire::EVENT_MAX && !s.can_accept_text(p.item.0.len().saturating_add(TEXT_MAX))
        {
            Err(TextRefused::NotNow)
        } else {
            self.count_text(p.item.0.len());
            s.receive_text(&p.item.0)
        };
        match held {
            Ok(kind) => self.inputs.push(Input { received: p.item.1, ..Input::new(p.stamp, p.seq, kind) }),
            Err(TextRefused::NotNow) => {
                self.counts.deferred = self.counts.deferred.saturating_add(1);
                self.parked_text = Some(p);
                return false;
            }
            // Never for a data-channel text: over 65,536 bytes `receive_text` returns `DcOversized`.
            Err(TextRefused::TooLarge) => self.counts.too_large = self.counts.too_large.saturating_add(1),
        }
        true
    }

    fn hooks(&mut self, s: &Schedule, ring: &mut RingRx<InputKind>) {
        ring.drain_coalesced(self.free(s), |item| self.push_kind(item, Source::Hooks));
        for _ in 0..self.free(s).min(cap::HOOKS + 1) {
            let Some(item) = ring.try_queued() else { break };
            self.push_kind(item, Source::Hooks);
        }
    }

    fn push_kind(&mut self, Stamped { stamp, seq, item }: Stamped<InputKind>, source: Source) {
        if item.source() == source {
            self.inputs.push(Input::new(stamp, seq, item));
        } else {
            self.counts.misrouted = self.counts.misrouted.saturating_add(1);
        }
    }

    fn kinds(&mut self, s: &Schedule, rx: &mut RingRx<InputKind>, source: Source, cap: usize) {
        for _ in 0..self.free(s).min(cap) {
            let Some(item) = rx.try_next() else { break };
            self.push_kind(item, source);
        }
    }

    fn ui(&mut self, s: &mut Schedule, rx: &mut RingRx<UiIn>) {
        if self.parked_ui.is_some() && !self.room(s) {
            return;
        }
        if let Some(p) = self.parked_ui.take()
            && !self.offer_user(s, p)
        {
            return;
        }
        for _ in 0..self.free(s).min(cap::UI) {
            let Some(Stamped { stamp, seq, item }) = rx.try_next() else { break };
            match from_ui(item) {
                FromUi::Input(kind) => self.inputs.push(Input::new(stamp, seq, kind)),
                FromUi::Text(text, source) => {
                    if !self.offer_user(s, Stamped { stamp, seq, item: (text, source) }) {
                        return;
                    }
                }
            }
        }
    }

    fn count_text(&mut self, len: usize) {
        self.text_bytes = self.text_bytes.saturating_add(u64::try_from(len).unwrap_or(u64::MAX));
    }

    fn offer_user(&mut self, s: &mut Schedule, p: Stamped<(String, TextSource)>) -> bool {
        self.count_text(p.item.0.len());
        match s.receive_user_text(&p.item.0, p.item.1) {
            Ok(kind) => self.inputs.push(Input::new(p.stamp, p.seq, kind)),
            Err(TextRefused::NotNow) => {
                self.counts.deferred = self.counts.deferred.saturating_add(1);
                self.parked_ui = Some(p);
                return false;
            }
            Err(TextRefused::TooLarge) => self.counts.too_large = self.counts.too_large.saturating_add(1),
        }
        true
    }
}

fn take_transport_overflow(rings: &mut Rings, owed: &mut Owed) -> Option<Input> {
    let failure = rings.transport_failure.try_next()?;
    owed.transport_lost = true;
    Some(Input::new(failure.stamp, rings.transport.next_seq(), InputKind::TransportOverflow(failure.item)))
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use portos_skydive_core::ids::{Epoch, FrameSeq, Revision};
    use portos_skydive_core::input::{CaptureMark, InspectSent};
    use portos_skydive_core::schedule::SessionConfig;
    use portos_skydive_core::systems::guard::QuietPeriods;
    use portos_skydive_core::systems::lifecycle::{LifecycleConfig, SessionExpect};
    use portos_skydive_core::time::{ClockMap, NtpMs};

    use super::*;
    use crate::edge::{LoopClock, ManualClock};

    /// What the media lane sends on the capture ring reaches the core as one `Input` each, with
    /// the lane's own stamp and the ring's seq, the payload unchanged (I8 rests on it).
    #[test]
    fn capture_items_reach_the_core_unchanged() {
        let at = MonoTime(1_000_000_000);
        let map = ClockMap { mono0: at, ntp0: NtpMs(4_006_385_000_000) };
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(at, map));
        let (tx, mut rings) = Rings::new(&clock);
        let captured = MonoTime(900_000_000); // before now: the lane stamps when it captured
        let mark = InputKind::CaptureMark(CaptureMark {
            seq: FrameSeq(42),
            ntp: map.ntp_at(captured),
            mono: captured,
            epoch: Epoch(0),
            inspect: true,
        });
        let left = MonoTime(900_500_000);
        let sent = InputKind::InspectSent(InspectSent { request: 7, capture: NtpMs(4_006_384_900_000), at: left });
        tx.capture.send_at(captured, mark).unwrap();
        tx.transport
            .send_at(
                left,
                portos_skydive_transport::Inbound::InspectWritten { request: 7, capture: 4_006_384_900_000, at: std::time::Instant::now() },
            )
            .unwrap();

        let lifecycle = LifecycleConfig {
            t_offer: at,
            t_answer: at,
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(1)), history_number: Some(1), history: None },
        };
        let mut s = Schedule::new(SessionConfig { seed: 1, epoch: Epoch(0), lifecycle, quiet: QuietPeriods::default() });
        let mut drain = Drain::new();
        drain.drain(&mut s, &mut rings, &mut Owed::new(), at);
        assert_eq!(drain.inputs, [Input::new(captured, 0, mark), Input::new(left, 0, sent)]);
        assert_eq!(drain.inputs.last().map(|i| i.source), Some(Source::Transport));
    }

    /// The loop is held up after it read the capture ring; meanwhile a frame is marked and the
    /// server answers it. The answer never reaches the core without the mark.
    #[test]
    fn a_mark_that_came_before_a_server_message_is_taken_with_it() {
        let at = MonoTime(1_000_000_000);
        let map = ClockMap { mono0: at, ntp0: NtpMs(4_006_385_000_000) };
        let clock: Arc<dyn LoopClock> = Arc::new(ManualClock::new(at, map));
        let (tx, mut rings) = Rings::new(&clock);
        let mark = InputKind::CaptureMark(CaptureMark { seq: FrameSeq(1), ntp: map.ntp_at(at), mono: at, epoch: Epoch(0), inspect: false });
        let answered = MonoTime(1_200_000_000);
        let (capture, transport) = (tx.capture.clone(), tx.transport.clone());
        rings.before_transport = Some(Box::new(move |_| {
            capture.send_at(at, mark).unwrap();
            let answer = portos_skydive_transport::Inbound::InspectWritten { request: 7, capture: 1, at: std::time::Instant::now() };
            transport.send_at(answered, answer).unwrap();
        }));
        let lifecycle = LifecycleConfig {
            t_offer: at,
            t_answer: at,
            expect: SessionExpect { ids: None, window_index: 0, revision: Some(Revision(1)), history_number: Some(1), history: None },
        };
        let mut s = Schedule::new(SessionConfig { seed: 1, epoch: Epoch(0), lifecycle, quiet: QuietPeriods::default() });
        let mut drain = Drain::new();
        drain.drain(&mut s, &mut rings, &mut Owed::new(), answered);
        drain.inputs.sort_unstable_by_key(Input::key);
        assert_eq!(drain.inputs.iter().map(|i| i.source).collect::<Vec<_>>(), [Source::Capture, Source::Transport]);
    }
}
