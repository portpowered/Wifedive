//! The UI side of the loop: the core's `UiState` in a latest-value cell the plugin main reads
//! (wire plan "Rings and channels", UI out), and what it becomes in the route's status. The loop
//! publishes with one atomic swap, so it never waits for a reader (I16); when the loop has ended,
//! the session writes the final state, with the close reason and the reference's text for it, under
//! a lock.
//!
//! A watcher cannot miss a state: every change bumps a counter and wakes [`UiCell::wait_change`],
//! and every phase the session reached stays marked ([`UiCell::reached`]), however short it was.

use std::sync::atomic::{AtomicU32, AtomicU64, Ordering};
use std::sync::{Arc, Condvar, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use portos_skydive_core::effects::{Effect, UiState};
use portos_skydive_core::ids::IdStr;
use portos_skydive_core::input::bus::{CloseReason, HandshakeStage};
use portos_skydive_core::input::views::Phase;
use portos_skydive_core::overflow::{Overflow, OverflowSource};
use portos_skydive_core::schedule::Emitted;
use portos_skydive_core::systems::text_input::TEXT_MAX;
use portos_skydive_transport::connect::ConnectTimings;
use serde_json::{Value, json};

use super::transport::Timeline;
use super::{EffectSink, Refused};

/// The longest text one `say` takes, in UTF-8 bytes: what one `input.text.append` carries (the core
/// drops a longer one, so the worker refuses it first).
pub const USER_TEXT_MAX: usize = TEXT_MAX;

/// The longest a waiter sleeps before it looks at the counter again: the loop wakes it without
/// taking the lock (it must not block), so a wake can fall between a waiter's look and its wait.
const WAKE_SLICE: Duration = Duration::from_millis(20);

/// The final state, once the loop has ended.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct UiFinal {
    pub state: UiState,
    /// The reference's text for the close, where it has one (`Schedule::close_detail`).
    pub detail: Option<&'static str>,
}

/// The latest `UiState`: packed while the loop runs, whole once it has ended.
#[derive(Debug, Default)]
pub struct UiCell {
    live: AtomicU32,
    overflow: OnceLock<Overflow>,
    /// How many times the state changed.
    changes: AtomicU64,
    /// One bit per phase (by its place in `PHASES`) the session has been in.
    reached: AtomicU32,
    last: Mutex<Option<UiFinal>>,
    wake: Mutex<()>,
    woken: Condvar,
}

/// Set in every packed value, so 0 means "nothing published yet".
const SET: u32 = 1 << 31;
/// Bits 0..3: the phase's index in [`PHASES`].
const PHASE_MASK: u32 = 0b111;
/// Bits 3..8: the reason's index in [`REASONS`] plus one, 0 for none.
const REASON_SHIFT: u32 = 3;
const REASON_MASK: u32 = 0b1_1111;
/// Bit 8: paused; bit 9: busy; bit 10: thinking.
const PAUSED_SHIFT: u32 = 8;
const BUSY_SHIFT: u32 = 9;
const THINKING_SHIFT: u32 = 10;

const PHASES: [Phase; 5] = [Phase::Connecting, Phase::AwaitingCreated, Phase::Open, Phase::Closing, Phase::Closed];

/// The close reasons by number (0 is none). The server's reason id is not packed: the final
/// state has it.
const REASONS: [CloseReason; 10] = [
    CloseReason::UserStop,
    CloseReason::Hangup,
    CloseReason::ProtocolError,
    OVERLOAD_REASON,
    CloseReason::StoreUnreadable,
    CloseReason::ConnectionLost,
    TRANSPORT_OVERFLOW_REASON,
    CloseReason::HandshakeTimeout(HandshakeStage::DataChannel),
    CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated),
    CloseReason::Server(None),
];

// The packed form carries the reason's index. The sole publisher sets the full detail before the swap.
const OVERLOAD_REASON: CloseReason = CloseReason::ClientOverloaded(Overflow { source: OverflowSource::InputBuffer, capacity: 0, fill: 0 });

const TRANSPORT_OVERFLOW_REASON: CloseReason =
    CloseReason::TransportOverflow(Overflow { source: OverflowSource::TransportInput, capacity: 0, fill: 0 });

fn reason_index(r: CloseReason) -> u32 {
    let r = match r {
        CloseReason::Server(_) => CloseReason::Server(None),
        CloseReason::ClientOverloaded(_) => OVERLOAD_REASON,
        CloseReason::TransportOverflow(_) => TRANSPORT_OVERFLOW_REASON,
        _ => r,
    };
    REASONS.iter().position(|k| *k == r).and_then(|i| u32::try_from(i + 1).ok()).unwrap_or(0)
}

fn pack(ui: UiState) -> u32 {
    let phase = PHASES.iter().position(|p| *p == ui.phase).and_then(|i| u32::try_from(i).ok()).unwrap_or(0);
    let reason = ui.reason.map_or(0, reason_index);
    SET | phase
        | (reason << REASON_SHIFT)
        | (u32::from(ui.paused) << PAUSED_SHIFT)
        | (u32::from(ui.busy) << BUSY_SHIFT)
        | (u32::from(ui.thinking) << THINKING_SHIFT)
}

fn unpack(v: u32) -> Option<UiState> {
    if v & SET == 0 {
        return None;
    }
    let at = |i: u32| usize::try_from(i).unwrap_or(usize::MAX);
    let phase = PHASES.get(at(v & PHASE_MASK)).copied().unwrap_or_default();
    let reason = (v >> REASON_SHIFT) & REASON_MASK;
    let reason = if reason == 0 { None } else { REASONS.get(at(reason - 1)).copied() };
    Some(UiState {
        phase,
        reason,
        paused: v & (1 << PAUSED_SHIFT) != 0,
        busy: v & (1 << BUSY_SHIFT) != 0,
        thinking: v & (1 << THINKING_SHIFT) != 0,
    })
}

fn phase_index(p: Phase) -> u32 {
    PHASES.iter().position(|k| *k == p).and_then(|i| u32::try_from(i).ok()).unwrap_or(0)
}

impl UiCell {
    /// Publishes `ui` without blocking: a swap, and on a change a counter bump and a wake.
    fn publish(&self, ui: UiState) {
        if let Some(overflow) = ui.reason.and_then(CloseReason::overflow) {
            let _ = self.overflow.set(overflow);
        }
        let v = pack(ui);
        if self.live.swap(v, Ordering::AcqRel) != v {
            self.reached.fetch_or(1 << phase_index(ui.phase), Ordering::AcqRel);
            self.changes.fetch_add(1, Ordering::AcqRel);
            // Not `lock`: the loop never waits. A waiter between its look and its wait misses this
            // wake and looks again within `WAKE_SLICE`.
            drop(self.wake.try_lock());
            self.woken.notify_all();
        }
    }

    /// How many times the state has changed (the final state counts).
    #[must_use]
    pub fn changes(&self) -> u64 {
        self.changes.load(Ordering::Acquire)
    }

    /// Whether the session has been in `phase`, however briefly.
    #[must_use]
    pub fn reached(&self, phase: Phase) -> bool {
        self.reached.load(Ordering::Acquire) & (1 << phase_index(phase)) != 0
    }

    /// Waits until the state has changed since the reader saw [`Self::changes`] at `seen`, at most
    /// `timeout`; returns the count now. Not for the loop thread.
    #[must_use]
    pub fn wait_change(&self, seen: u64, timeout: Duration) -> u64 {
        let deadline = Instant::now() + timeout;
        let mut guard = self.wake.lock().unwrap_or_else(PoisonError::into_inner);
        loop {
            let now = self.changes();
            let left = deadline.saturating_duration_since(Instant::now());
            if now != seen || left.is_zero() {
                return now;
            }
            guard = self.woken.wait_timeout(guard, left.min(WAKE_SLICE)).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// The latest state: the final one once the loop has ended, `None` before the first tick.
    #[must_use]
    pub fn get(&self) -> Option<UiFinal> {
        if let Some(last) = *self.last.lock().unwrap_or_else(PoisonError::into_inner) {
            return Some(last);
        }
        unpack(self.live.load(Ordering::Acquire)).map(|mut state| {
            state.reason = match state.reason {
                Some(CloseReason::ClientOverloaded(_)) => self.overflow.get().copied().map(CloseReason::ClientOverloaded),
                Some(CloseReason::TransportOverflow(_)) => self.overflow.get().copied().map(CloseReason::TransportOverflow),
                reason => reason,
            };
            UiFinal { state, detail: None }
        })
    }

    /// Whether the final state is in.
    #[must_use]
    pub fn ended(&self) -> bool {
        self.last.lock().unwrap_or_else(PoisonError::into_inner).is_some()
    }

    /// The loop has ended: its final state. Not for the loop thread (it locks).
    pub(crate) fn finish(&self, last: UiFinal) {
        *self.last.lock().unwrap_or_else(PoisonError::into_inner) = Some(last);
        self.publish(last.state);
    }
}

/// The loop's sink for `UiState`: overwrites the cell, and stamps `session.created` in the
/// connect timeline the first time the session is open.
pub(crate) struct UiSink {
    cell: Arc<UiCell>,
    timeline: Arc<Timeline>,
    checkpoint: Option<std::sync::mpsc::SyncSender<()>>,
}

impl UiSink {
    pub(crate) const fn new(cell: Arc<UiCell>, timeline: Arc<Timeline>, checkpoint: Option<std::sync::mpsc::SyncSender<()>>) -> Self {
        Self { cell, timeline, checkpoint }
    }
}

impl EffectSink for UiSink {
    fn send(&mut self, e: Emitted<'_>) -> Result<(), Refused> {
        if let Emitted::Effect { effect: Effect::UiState(ui), .. } = e {
            if ui.phase == Phase::Open {
                self.timeline.mark_created();
            }
            self.cell.publish(ui);
            if ui.phase == Phase::Open
                && let Some(checkpoint) = &self.checkpoint
            {
                let _ = checkpoint.try_send(());
            }
        }
        Ok(())
    }
}

/// The route's `callState` for a phase: `connecting` until `session.created`, `open`, `closing`,
/// and `idle` once closed.
#[must_use]
pub const fn call_state(phase: Phase) -> &'static str {
    match phase {
        Phase::Connecting | Phase::AwaitingCreated => "connecting",
        Phase::Open => "open",
        Phase::Closing => "closing",
        Phase::Closed => "idle",
    }
}

/// The session's phase in `get-status`: `awaiting_created` (the data channel is open, the server
/// has not said `session.created`) apart from `connecting`.
#[must_use]
pub const fn phase_label(phase: Phase) -> &'static str {
    match phase {
        Phase::Connecting => "connecting",
        Phase::AwaitingCreated => "awaiting_created",
        Phase::Open => "open",
        Phase::Closing => "closing",
        Phase::Closed => "closed",
    }
}

/// The server's close reasons this version knows, each with the fixed label it is shown as (Wifedive
/// CX C3: the card's Details). Any other reason is `server`: only these constants leave the worker,
/// never the server's own text.
pub const SERVER_ENDS: [(&str, &str); 3] =
    [("idle_timeout", "server_idle_timeout"), ("session_expired", "server_time_limit"), ("policy_violation", "server_policy")];

/// The label of a server's close reason: its [`SERVER_ENDS`] label, else `server`.
#[must_use]
pub fn server_label(said: Option<IdStr>) -> &'static str {
    said.and_then(|said| SERVER_ENDS.iter().find(|(known, _)| *known == said.as_str())).map_or("server", |(_, label)| label)
}

/// The route's `reason` for a close: a fixed label, never the server's reason id.
#[must_use]
pub fn reason_code(r: CloseReason) -> &'static str {
    match r {
        CloseReason::UserStop => "user_stop",
        CloseReason::Hangup => "hangup",
        CloseReason::ProtocolError => "protocol_error",
        CloseReason::ClientOverloaded(_) => "client_overloaded",
        CloseReason::StoreUnreadable => "store_unreadable",
        CloseReason::ConnectionLost | CloseReason::TransportOverflow(_) => "connection_lost",
        CloseReason::HandshakeTimeout(HandshakeStage::DataChannel) => "handshake_timeout",
        CloseReason::HandshakeTimeout(HandshakeStage::SessionCreated) => "session_created_timeout",
        CloseReason::Server(said) => server_label(said),
    }
}

/// Where the connect time went, in milliseconds since the call started (`null`: not reached).
/// Times only: never an id, a header or SDP.
#[must_use]
pub fn timings_json(t: &ConnectTimings) -> Value {
    let ms = |d: Option<Duration>| d.map_or(Value::Null, |d| json!(u64::try_from(d.as_millis()).unwrap_or(u64::MAX)));
    json!({
        "offerBuilt": ms(t.offer_built),
        "postSent": ms(t.post_sent),
        "responseHeaders": ms(t.response_headers),
        "answerBody": ms(t.answer_body),
        "iceConnected": ms(t.ice_connected),
        "dtlsConnected": ms(t.dtls_connected),
        "sctpUp": ms(t.sctp_up),
        "channelOpen": ms(t.channel_open),
        "sessionCreated": ms(t.session_created),
    })
}

#[cfg(test)]
mod tests {

    use super::*;

    #[test]
    fn every_state_survives_packing() {
        let mut reasons: Vec<Option<CloseReason>> = REASONS.iter().copied().map(Some).collect();
        reasons.push(None);
        for phase in PHASES {
            for reason in &reasons {
                for (paused, busy) in [(false, false), (true, false), (false, true), (true, true)] {
                    for thinking in [false, true] {
                        let ui = UiState { phase, reason: *reason, paused, busy, thinking };
                        assert_eq!(unpack(pack(ui)), Some(ui));
                    }
                }
            }
        }
        assert_eq!(unpack(0), None, "nothing published yet");
        let server = UiState {
            phase: Phase::Closed,
            reason: Some(CloseReason::Server(IdStr::new("x").ok())),
            paused: false,
            busy: false,
            thinking: false,
        };
        assert_eq!(unpack(pack(server)).and_then(|u| u.reason), Some(CloseReason::Server(None)), "the id is in the final state");
    }

    #[test]
    fn the_final_state_wins() {
        let cell = UiCell::default();
        assert_eq!(cell.get(), None);
        let open = UiState { phase: Phase::Open, reason: None, paused: false, busy: false, thinking: false };
        cell.publish(open);
        assert_eq!(cell.get().map(|f| f.state), Some(open));
        assert!(!cell.ended());
        let closed = UiState {
            phase: Phase::Closed,
            reason: Some(CloseReason::Server(IdStr::new("x").ok())),
            paused: false,
            busy: false,
            thinking: false,
        };
        cell.finish(UiFinal { state: closed, detail: Some("why") });
        assert_eq!(cell.get(), Some(UiFinal { state: closed, detail: Some("why") }));
        assert!(cell.ended());
    }

    /// A watcher sees every change: it is woken, the counter says how many it missed, and a phase
    /// it was too slow to see is still marked as reached.
    #[test]
    fn a_watcher_is_woken_and_misses_no_phase() {
        let cell = Arc::new(UiCell::default());
        let state = |phase| UiState { phase, reason: None, paused: false, busy: false, thinking: false };
        let waiter = {
            let cell = Arc::clone(&cell);
            std::thread::spawn(move || cell.wait_change(0, Duration::from_secs(10)))
        };
        cell.publish(state(Phase::AwaitingCreated));
        assert!(waiter.join().unwrap() >= 1);
        cell.publish(state(Phase::AwaitingCreated));
        assert_eq!(cell.changes(), 1, "the same state again is no change");
        cell.publish(state(Phase::Open));
        cell.publish(state(Phase::Closing));
        cell.finish(UiFinal { state: state(Phase::Closed), detail: None });
        assert_eq!(cell.changes(), 4);
        assert!([Phase::AwaitingCreated, Phase::Open, Phase::Closing, Phase::Closed].into_iter().all(|p| cell.reached(p)));
        assert!(!cell.reached(Phase::Connecting), "never published");
        assert_eq!(cell.wait_change(4, Duration::ZERO), 4, "no change: returns at the deadline");
    }

    #[test]
    fn status_labels_are_fixed() {
        assert_eq!(call_state(Phase::AwaitingCreated), "connecting");
        assert_eq!(call_state(Phase::Closed), "idle");
        assert_eq!((phase_label(Phase::Connecting), phase_label(Phase::AwaitingCreated)), ("connecting", "awaiting_created"));
        assert_eq!(reason_code(CloseReason::Server(IdStr::new("secret_reason").ok())), "server");
        assert_eq!(reason_code(CloseReason::Server(None)), "server");
        assert_eq!(reason_code(CloseReason::Server(IdStr::new("idle_timeout").ok())), "server_idle_timeout");
        assert_eq!(reason_code(CloseReason::Server(IdStr::new("session_expired").ok())), "server_time_limit");
        assert_eq!(reason_code(CloseReason::Server(IdStr::new("policy_violation").ok())), "server_policy");
        assert_eq!(reason_code(CloseReason::Server(IdStr::new("idle_timeout_secret").ok())), "server", "only an exact match");
        let t = ConnectTimings { offer_built: Some(Duration::from_millis(3)), ..ConnectTimings::default() };
        assert_eq!(timings_json(&t)["offerBuilt"], 3);
        assert_eq!(timings_json(&t)["sessionCreated"], Value::Null);
    }
}
