//! The reference's A/B/C freshness rule (spec F3, section 5.1).

use crate::time::NtpMs;

/// Slack, in milliseconds, around A and B and past C (spec F3: the 50 ms the owner confirmed).
pub const SLACK_MS: u64 = skydive_protocol::webrtc::TIMING_FRESHNESS_SLACK_MS;

/// The input context. The id starts at 1 and never takes the value 0.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputContext {
    pub id: u64,
    pub invalid: bool,
    pub a: Option<NtpMs>,
    pub b: Option<NtpMs>,
    pub c: Option<NtpMs>,
}

impl InputContext {
    /// Unarmed, invalid, id 1.
    #[must_use]
    pub const fn new() -> Self {
        Self { id: 1, invalid: true, a: None, b: None, c: None }
    }
}

impl Default for InputContext {
    fn default() -> Self {
        Self::new()
    }
}

/// Is a command captured at `t` fresh? Valid iff the context is not invalidated, A and B are set,
/// `A - 50 <= t <= B + 50`, and (C unset or `t > C + 50`). No capture timestamp is never fresh.
#[must_use]
pub fn fresh(ctx: &InputContext, t: Option<NtpMs>) -> bool {
    let Some(t) = t else { return false };
    if ctx.invalid {
        return false;
    }
    let (Some(a), Some(b)) = (ctx.a, ctx.b) else { return false };
    // `A - 50 <= t` written as `A <= t + 50` so it cannot underflow.
    let after_a = a.0 <= t.0.saturating_add(SLACK_MS);
    let before_b = t.0 <= b.0.saturating_add(SLACK_MS);
    let past_c = ctx.c.is_none_or(|c| t.0 > c.0.saturating_add(SLACK_MS));
    after_a && before_b && past_c
}

#[cfg(test)]
#[allow(clippy::indexing_slicing, clippy::arithmetic_side_effects)]
mod tests {
    use super::*;

    fn armed(a: u64, b: u64, c: Option<u64>) -> InputContext {
        InputContext { id: 1, invalid: false, a: Some(NtpMs(a)), b: Some(NtpMs(b)), c: c.map(NtpMs) }
    }
    fn f(ctx: &InputContext, t: u64) -> bool {
        fresh(ctx, Some(NtpMs(t)))
    }

    #[test]
    fn a_boundary_accepts_minus_50_and_rejects_minus_51() {
        let c = armed(1_000, 2_000, None);
        assert!(f(&c, 950));
        assert!(!f(&c, 949));
        assert!(f(&c, 1_000));
    }

    #[test]
    fn b_boundary_accepts_plus_50_and_rejects_plus_51() {
        let c = armed(1_000, 2_000, None);
        assert!(f(&c, 2_050));
        assert!(!f(&c, 2_051));
    }

    #[test]
    fn c_exclusion_rejects_c_plus_50_and_accepts_c_plus_51() {
        let c = armed(100, 2_000, Some(1_000));
        assert!(!f(&c, 1_000));
        assert!(!f(&c, 1_050));
        assert!(f(&c, 1_051));
        assert!(f(&c, 1_500));
        assert!(!f(&c, 500));
    }

    #[test]
    fn unarmed_a_or_b_unset_is_never_fresh() {
        let mut c = armed(1_000, 2_000, None);
        c.a = None;
        assert!(!f(&c, 1_500));
        let mut c = armed(1_000, 2_000, None);
        c.b = None;
        assert!(!f(&c, 1_500));
        assert!(!f(&InputContext::new(), 1_500));
    }

    #[test]
    fn invalidated_is_never_fresh() {
        let mut c = armed(1_000, 2_000, None);
        c.invalid = true;
        assert!(!f(&c, 1_500));
    }

    #[test]
    fn none_timestamp_is_not_fresh() {
        assert!(!fresh(&armed(1_000, 2_000, None), None));
    }

    #[test]
    fn small_a_does_not_underflow_and_old_timestamps_far_before_b_are_fresh() {
        let c = armed(10, 5_000, None);
        assert!(f(&c, 0));
        // F2: a timestamp far older than the newest frame is accepted while the context holds.
        let c = armed(100, 100_000, None);
        assert!(f(&c, 100));
    }

    #[test]
    fn id_starts_at_one() {
        assert_eq!(InputContext::new().id, 1);
    }
}
