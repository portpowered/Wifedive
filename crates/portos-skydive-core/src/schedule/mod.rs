//! The schedule: phase A routes inputs to their owners, phase B runs every system's `update` in
//! `ORDER`, phase C encodes the outbox and hands it to the caller (spec 2.2, 2.3, 3.2, 4, 5.12).
//!
//! `Schedule` is the only struct that holds more than one system's state. It calls each system by
//! name (static dispatch), and the ports and inboxes it builds here are the only lanes there are.

/// `Views` for a system's `update`: Context's live view and the last published others (the phase
/// as of the end of this tick's phase A). A macro, so
/// it borrows only the fields it reads and the system being updated can be borrowed mutably.
macro_rules! views {
    ($s:ident) => {
        Views { context: $s.context.view(), commands: $s.published.commands, guard: $s.published.guard, phase: $s.published.phase }
    };
}

mod bus;
mod checks;
mod order;
mod phase_a;
mod phase_b;
mod phase_c;
mod route;

use crate::bounded::{ArenaRead, BumpArena, Ring, TextHold};
use crate::check::Violation;
use crate::effects::{Effect, Outbox, UiState};
use crate::ids::{Epoch, EventId, EventIds};
use crate::input::bus::CloseReason;
use crate::input::views::{CommandsView, GuardView, Phase, PhaseView};
use crate::input::{Input, InputKind};
use crate::metrics::{Metrics, Tally};
use crate::systems::batches::Batches;
use crate::systems::commands::Commands;
use crate::systems::context::Context;
use crate::systems::guard::{Guard, QuietPeriods};
use crate::systems::history::History;
use crate::systems::inspect::Inspect;
use crate::systems::lifecycle::{Lifecycle, LifecycleConfig};
use crate::systems::memory::Memory;
use crate::systems::review::Review;
use crate::systems::safety::Safety;
use crate::systems::text_input::TextInput;
use crate::systems::tools::Tools;
use crate::time::{MonoTime, Now, TICK_NS};
use crate::wire::types::Out;

pub use bus::{Bus, HOLD_BYTES, INPUT_CAP, InputBuf, NextTick, TextRefused, WIRE_ARENA};
pub use order::{ORDER, SystemId};
pub use route::owner;

// ---------------------------------------------------------------------------------------------
// The schedule
// ---------------------------------------------------------------------------------------------

/// Fixed at session start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SessionConfig {
    /// Seeds the event-id generator; the core has no randomness of its own.
    pub seed: u128,
    /// The display epoch of the granted display.
    pub epoch: Epoch,
    pub lifecycle: LifecycleConfig,
    /// How long desktop commands wait after real input stops (spec 5.2); default 0.
    pub quiet: QuietPeriods,
}

/// What phase C hands the caller, in outbox order. `text` and `arena` are the outbox's text arena,
/// valid only for the call: copy what an effect references to its ring.
#[derive(Debug, Clone, Copy)]
pub enum Emitted<'a> {
    /// A data-channel text message: its event id, what it says, and the encoded JSON to send.
    Wire { event_id: EventId, out: Out, text: &'a str },
    /// A `StorePut` or `ChunkPut` whose bytes the schedule holds (`TextAt::Held`): `body` is them,
    /// good for this call only. The caller copies them to the store or the job thread.
    Body { effect: Effect, body: &'a str },
    /// Every other effect, for its ring. Never `Effect::Wire`. Its arena references (`Execute`'s and
    /// `Draw`'s command text and points, `ShowReview`'s action) are read from `arena`.
    Effect { effect: Effect, arena: ArenaRead<'a> },
}

/// Counted for the problem report.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Counters {
    pub ticks: u64,
    /// Inputs other than Lifecycle's that arrived after the session closed.
    pub after_close: u32,
    /// Server `error` events.
    pub server_errors: u32,
    /// `computer.label.updated` messages.
    pub labels: u32,
    /// `audio_clear` messages from the server (known and ignored, spec 2.3).
    pub audio_clears: u32,
    /// Inputs that did not fit the input buffer (the session closes with `CLIENT_OVERLOADED`).
    pub inputs_dropped: u32,
    /// Effects phase C dropped because `session.close` had gone out (I1), and the
    /// `computer.commands`, `memory.update` and `Assembled` inputs routing dropped while `Closing`.
    pub dropped_after_close: u32,
    /// Times `receive_text` answered [`TextRefused::NotNow`] (the driver offers the text again).
    pub texts_deferred: u32,
    /// Wire messages not sent because the outbox's text arena ran out, counting the rest of that
    /// tick's wire messages (a bug; the session closes).
    pub encode_dropped: u32,
}

/// The views as last published; systems earlier in `ORDER` read Commands' and Guard's from the
/// previous tick, and the phase as phase A left it.
#[derive(Debug, Clone, Copy, Default)]
struct Published {
    commands: CommandsView,
    guard: GuardView,
    phase: PhaseView,
}

/// The inputs the test log keeps (`Schedule::applied`), newest last.
#[cfg(any(test, feature = "sim"))]
const APPLIED_LOG: usize = 64;

pub struct Schedule {
    context: Context,
    guard: Guard,
    batches: Batches,
    commands: Commands,
    inspect: Inspect,
    review: Review,
    memory: Memory,
    history: History,
    safety: Safety,
    tools: Tools,
    text_input: TextInput,
    lifecycle: Lifecycle,
    bus: Bus,
    next_tick: NextTick,
    outbox: Outbox,
    inputs: InputBuf<INPUT_CAP>,
    /// Where data-channel text is decoded, as it is applied; reset at the start of every tick.
    wire_arena: BumpArena<WIRE_ARENA>,
    /// Raw data-channel text from `receive_text` until it is applied; nothing buffered across ticks
    /// points into `wire_arena`.
    texts: TextHold<HOLD_BYTES, INPUT_CAP>,
    ids: EventIds,
    published: Published,
    last_ui: Option<UiState>,
    /// `session.close` went out: from here on phase C sends only `UiState` (I1).
    close_sent: bool,
    /// A bounded buffer overflowed; close with `CLIENT_OVERLOADED` at the next phase A.
    overloaded: Option<crate::overflow::Overflow>,
    invalid_body: bool,
    /// `receive_text` refused a text since the last `tick`: the driver must stop offering.
    refused: bool,
    last_now: Option<Now>,
    counters: Counters,
    /// What crosses the schedule's edges (spec 3.5); the systems keep the rest.
    tally: Tally,
    violation: Option<Violation>,
    /// The order phase B ran in, recorded in debug builds.
    ran: Ring<SystemId, { ORDER.len() }>,
    /// The last inputs applied, as (stamp, source, seq), oldest first.
    #[cfg(any(test, feature = "sim"))]
    applied: Ring<crate::input::InputKey, APPLIED_LOG>,
    /// Test hook: an effect pushed after Lifecycle's update, as a misbehaving system would.
    #[cfg(any(test, feature = "sim"))]
    after_lifecycle: Option<Effect>,
}

impl Schedule {
    /// Finish annotations only on presentation or a typed refusal from the live overlay edge.
    pub fn require_overlay_ack(&mut self) {
        self.commands.require_overlay_ack();
    }
    /// The whole core state, allocated once at session start.
    #[must_use]
    pub fn new(cfg: SessionConfig) -> Box<Self> {
        Box::new(Self {
            context: Context::new(cfg.epoch),
            guard: Guard::new(cfg.quiet),
            batches: Batches::new(),
            commands: Commands::new(),
            inspect: Inspect::new(),
            review: Review::new(),
            memory: Memory::new(),
            history: History::new(),
            safety: Safety::new(),
            tools: Tools::new(),
            text_input: TextInput::new(),
            lifecycle: Lifecycle::new(cfg.lifecycle),
            bus: Bus::default(),
            next_tick: NextTick::default(),
            outbox: Outbox::new(),
            inputs: InputBuf::new(),
            wire_arena: BumpArena::new(),
            texts: TextHold::new(),
            ids: EventIds::new(cfg.seed),
            published: Published::default(),
            last_ui: None,
            close_sent: false,
            overloaded: None,
            invalid_body: false,
            refused: false,
            last_now: None,
            counters: Counters::default(),
            tally: Tally::default(),
            violation: None,
            ran: Ring::new(),
            #[cfg(any(test, feature = "sim"))]
            applied: Ring::new(),
            #[cfg(any(test, feature = "sim"))]
            after_lifecycle: None,
        })
    }

    /// Whether [`Self::receive_text`] would take a text of `len` bytes now.
    #[must_use]
    pub fn can_accept_text(&self, len: usize) -> bool {
        self.texts.fits(len)
    }

    /// Keeps one data-channel text message raw until it is applied, and returns the input kind to
    /// stamp and pass to `tick`.
    ///
    /// # Errors
    /// [`TextRefused::NotNow`] when the holding buffer has no room now: back-pressure, see
    /// [`HOLD_BYTES`]. A text over the reference's cap ([`EVENT_MAX`](crate::wire::EVENT_MAX)) is not
    /// held and not refused: it comes back as [`InputKind::DcOversized`] to stamp like any other, and
    /// Lifecycle closes `protocol_error` when it is applied (spec 3.2).
    pub fn receive_text(&mut self, text: &str) -> Result<InputKind, TextRefused> {
        if self.refused {
            // A driver bug: a later message would overtake the refused one.
            if cfg!(debug_assertions) {
                self.record(Violation::new("schedule", "receive-text-stops-after-refusal"));
            }
            return Err(TextRefused::NotNow);
        }
        // The reference's cap on every event (spec 3.2): over it, the text is refused here, never
        // held, and Lifecycle closes `protocol_error`, whatever the text is.
        if text.len() > crate::wire::EVENT_MAX {
            return Ok(InputKind::DcOversized);
        }
        let Ok(r) = self.texts.hold(text) else {
            self.counters.texts_deferred = self.counters.texts_deferred.saturating_add(1);
            self.refused = true;
            return Err(TextRefused::NotNow);
        };
        Ok(InputKind::DcText(r))
    }

    /// Keeps text the user typed or spoke until it is applied, like [`Self::receive_text`], and
    /// returns the input kind to stamp (source `Ui`) and pass to `tick`. Text Input checks the
    /// length (1..=8192 bytes) when it applies it.
    ///
    /// Text over the holding buffer is refused [`TextRefused::TooLarge`] (the only producer of it).
    ///
    /// # Errors
    /// As for [`Self::receive_text`]; the UI bridge offers the text again on `NotNow`.
    pub fn receive_user_text(&mut self, text: &str, source: crate::wire::types::TextSource) -> Result<InputKind, TextRefused> {
        if text.len() > HOLD_BYTES {
            return Err(TextRefused::TooLarge);
        }
        let r = self.texts.hold(text).map_err(|_| TextRefused::NotNow)?;
        Ok(InputKind::UserText(crate::input::UserText { text: r, source }))
    }

    /// One tick at `now` (spec 3.2). `inputs` are what the channels held; those stamped after `now`
    /// wait in the buffer. `send` gets every effect phase C lets through, in outbox order.
    pub fn tick<I, F>(&mut self, now: Now, inputs: I, mut send: F)
    where
        I: IntoIterator<Item = Input>,
        F: FnMut(Emitted<'_>),
    {
        self.tick_observed(now, inputs, &mut send, |_| now.mono);
    }

    /// As in [`Self::tick`], with local decode markers. The observer cannot change the schedule's clock.
    pub fn tick_observed<I, F, D>(&mut self, now: Now, inputs: I, mut send: F, mut decode: D)
    where
        I: IntoIterator<Item = Input>,
        F: FnMut(Emitted<'_>),
        D: FnMut(crate::latency::Decode) -> MonoTime,
    {
        self.counters.ticks = self.counters.ticks.saturating_add(1);
        // Late against what the schedule itself asked for: the same on every run (spec 3.1).
        if let Some(late) = self.deadline().map(|d| now.mono.saturating_since(d)).filter(|l| *l > TICK_NS) {
            self.tally.late(late);
        }
        self.last_now = Some(now);
        self.refused = false;
        // Nothing from an earlier tick points into the decode arena (buffered text stays raw).
        self.wire_arena.reset();
        for i in inputs {
            if self.inputs.push(i).is_err() {
                if let InputKind::DcText(r) = i.kind {
                    self.texts.spend(r);
                }
                if let InputKind::UserText(text) = i.kind {
                    self.texts.spend(text.text);
                }
                self.release_slot(&i);
                self.counters.inputs_dropped = self.counters.inputs_dropped.saturating_add(1);
                self.overloaded.get_or_insert(crate::overflow::Overflow::full(crate::overflow::OverflowSource::InputBuffer, INPUT_CAP));
            }
        }
        self.phase_a(now, &mut decode);
        self.phase_b(now, &mut decode);
        self.publish_ui();
        self.phase_c(&mut send);
        self.texts.end_tick();
    }

    /// An applied update is waiting for its commit and acknowledgement; `session.close` waits for it.
    #[must_use]
    pub fn acks_pending(&self) -> bool {
        self.memory.acks_pending()
    }

    #[must_use]
    pub const fn phase(&self) -> Phase {
        self.lifecycle.phase()
    }

    #[must_use]
    pub const fn is_closed(&self) -> bool {
        matches!(self.lifecycle.phase(), Phase::Closed)
    }

    #[must_use]
    pub const fn close_reason(&self) -> Option<CloseReason> {
        self.lifecycle.close_reason()
    }

    #[must_use]
    pub const fn session(&self) -> Option<crate::systems::lifecycle::SessionInfo> {
        self.lifecycle.session()
    }

    /// The reference's text for why the session closed, where it has one (for status and the
    /// problem report): a handshake stage's, or a codec rejection's.
    #[must_use]
    pub const fn close_detail(&self) -> Option<&'static str> {
        self.lifecycle.close_detail()
    }

    /// What Text Input counted: texts sent and dropped, receipts matched and not.
    #[must_use]
    pub const fn text_input(&self) -> crate::systems::text_input::TextInputCounters {
        self.text_input.counters()
    }

    #[must_use]
    pub const fn counters(&self) -> Counters {
        self.counters
    }

    /// Locally observed command completions in the last tick, in result order.
    pub fn command_traces(&mut self) -> impl Iterator<Item = crate::latency::CommandTrace> + '_ {
        core::iter::from_fn(|| self.commands.take_trace())
    }

    /// The typing signal: `begin` updates of `computer.text` received (plan 8.5, M8).
    #[must_use]
    pub const fn typing_begins(&self) -> u32 {
        self.batches.typing_begins()
    }

    /// Everything the core counts, copied out for the driver to export (spec 3.5).
    #[must_use]
    pub fn metrics(&self) -> Metrics {
        let t = &self.tally;
        let mut m = Metrics {
            inputs: t.inputs,
            rejections: t.rejections,
            results: t.results,
            nacks: t.nacks,
            interrupts: self.guard.metrics().interrupts,
            overruns: t.overruns,
            memory_acks: t.memory_acks,
            history_frames: t.history_frames,
            late_ticks: t.late_ticks,
            lateness: t.lateness,
            dropped_after_close: self.counters.dropped_after_close,
            encode_dropped: self.counters.encode_dropped,
            ack_latency: self.memory.ack_latency(),
            command_latency: self.commands.latency(),
            inspect_latency: self.inspect.latency(),
            ..Metrics::default()
        };
        m.set_close(self.lifecycle.close_reason());
        m
    }

    /// The driver's tick ended after the next boundary (spec 3.1): counted for the problem report.
    pub const fn note_overrun(&mut self) {
        self.tally.overrun();
    }

    /// Transport inputs retained across ticks. The driver uses this to bound transport intake.
    #[must_use]
    pub fn buffered_transport(&self) -> usize {
        (0..self.inputs.len()).filter_map(|i| self.inputs.get(i)).filter(|input| input.source == crate::input::Source::Transport).count()
    }

    /// All inputs still buffered across ticks.
    #[must_use]
    pub const fn buffered(&self) -> usize {
        self.inputs.len()
    }

    /// The order the last phase B ran in (debug builds; empty otherwise).
    pub fn ran(&self) -> impl Iterator<Item = SystemId> + '_ {
        self.ran.iter().copied()
    }

    /// The last 64 inputs applied, oldest first.
    #[cfg(any(test, feature = "sim"))]
    pub fn applied(&self) -> impl Iterator<Item = crate::input::InputKey> + '_ {
        self.applied.iter().copied()
    }

    /// Test hook: push `e` into the outbox after Lifecycle's next `update`, as a system that emits
    /// after the close would.
    #[cfg(any(test, feature = "sim"))]
    pub const fn emit_after_lifecycle(&mut self, e: Effect) {
        self.after_lifecycle = Some(e);
    }
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests;
