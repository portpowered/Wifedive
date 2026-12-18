//! The twelve systems and the order phase B runs them in.

/// The twelve systems.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SystemId {
    Context,
    Guard,
    Batches,
    Commands,
    Inspect,
    Review,
    Memory,
    History,
    Safety,
    Tools,
    TextInput,
    Lifecycle,
}

impl SystemId {
    /// The plan id (spec 2.2's "Plan id" column).
    #[must_use]
    pub const fn plan_id(self) -> &'static str {
        match self {
            Self::Context => "C4",
            Self::Guard => "C10",
            Self::Batches => "C5",
            Self::Commands => "C6",
            Self::Inspect => "C7",
            Self::Review => "C8",
            Self::Memory => "C11",
            Self::History => "C12",
            Self::Safety => "C13",
            Self::Tools => "C14",
            Self::TextInput => "C15",
            Self::Lifecycle => "C3",
        }
    }
}

/// The order `update` runs in every tick (spec 2.2).
pub const ORDER: [SystemId; 12] = [
    SystemId::Context,
    SystemId::Guard,
    SystemId::Batches,
    SystemId::Commands,
    SystemId::Inspect,
    SystemId::Review,
    SystemId::Memory,
    SystemId::History,
    SystemId::Safety,
    SystemId::Tools,
    SystemId::TextInput,
    SystemId::Lifecycle,
];
