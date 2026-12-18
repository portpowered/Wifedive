//! Invariant violations returned from `check()`; the core never panics.

/// A broken invariant: which system noticed it and which rule broke.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Violation {
    pub system: &'static str,
    pub invariant: &'static str,
}

impl Violation {
    #[must_use]
    pub const fn new(system: &'static str, invariant: &'static str) -> Self {
        Self { system, invariant }
    }
}
