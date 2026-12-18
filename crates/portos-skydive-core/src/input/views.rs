use super::{Epoch, FrameSeq, MarkRing};
use crate::fresh::InputContext;
use crate::wire::types::HeldKeys;

/// What the Commands system publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct CommandsView {
    /// Held keys in press order, from the last executor report (spec F7).
    pub held_modifiers: HeldKeys,
    pub busy: bool,
    pub open_commands: u8,
}

/// What the Context system publishes. The mark ring is borrowed, not copied.
#[derive(Clone, Copy)]
pub struct ContextView<'a> {
    pub ctx: InputContext,
    pub newest: Option<FrameSeq>,
    pub epoch: Epoch,
    pub marks: &'a MarkRing<{ crate::systems::context::MARKS }>,
}

/// What the Guard publishes: which scopes have pending real input, and the end of the quiet
/// period before which Commands starts no desktop command (spec 5.2).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GuardView {
    pub pointer: bool,
    pub keyboard: bool,
    pub all: bool,
    pub resume_at: Option<crate::time::MonoTime>,
}

impl GuardView {
    #[must_use]
    pub const fn any(self) -> bool {
        self.pointer || self.keyboard || self.all
    }
}

/// The session phase (spec 6.1).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Phase {
    /// Signalling done; waiting for the data channel.
    #[default]
    Connecting,
    /// The data channel is open; waiting for `session.created`.
    AwaitingCreated,
    Open,
    /// `session.close` sent; waiting for `session.closed`.
    Closing,
    Closed,
}

impl Phase {
    /// Inputs other than Lifecycle's are routed only in these phases (spec 2.3).
    #[must_use]
    pub const fn routes_all(self) -> bool {
        matches!(self, Self::Open | Self::Closing)
    }
}

/// What Lifecycle publishes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct PhaseView {
    pub phase: Phase,
}

/// Every view, as one system sees them in phase B.
#[derive(Clone, Copy)]
pub struct Views<'a> {
    /// Current tick (Context runs first).
    pub context: ContextView<'a>,
    /// Current tick for Inspect, Review and `UiState`; previous tick for Guard and Context.
    pub commands: CommandsView,
    /// Current tick for Commands and later; previous tick for Context.
    pub guard: GuardView,
    /// Lifecycle runs last, so every system reads the previous tick's phase.
    pub phase: PhaseView,
}
