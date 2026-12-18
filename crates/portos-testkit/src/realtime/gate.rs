use std::time::Instant;

use super::{SYNC_WAIT, Step};

#[derive(Debug, PartialEq, Eq)]
pub(super) enum Gate {
    Received(Instant),
    Waiting,
    RequiredTimeout,
    OptionalTimeout(Instant),
}

impl Gate {
    pub(super) fn check(step: &Step, zero: Instant, receipt: Option<Instant>, now: Instant) -> Self {
        let deadline = zero + step.at + SYNC_WAIT;
        let required = step.event["required"] == true;
        if let Some(received) = receipt
            && (!required || received < deadline)
        {
            return Self::Received(received);
        }
        if now < deadline {
            return Self::Waiting;
        }
        if required { Self::RequiredTimeout } else { Self::OptionalTimeout(now) }
    }
}

#[cfg(test)]
mod tests {
    use std::time::Duration;

    use super::*;
    use crate::realtime::{CUT_READ_TYPE, GESTURE_READ_TYPE, READ_TYPE, gated_barge_in_script};

    #[test]
    fn barge_in_gates_require_timely_peer_receipt() {
        let zero = Instant::now();
        let cases: [(bool, &[&str]); 2] = [(false, &[READ_TYPE, CUT_READ_TYPE]), (true, &[READ_TYPE, GESTURE_READ_TYPE, CUT_READ_TYPE])];
        for (gesture, expected) in cases {
            let gates: Vec<_> = gated_barge_in_script(gesture).into_iter().filter(Step::is_sync).collect();
            assert_eq!(gates.iter().filter_map(|step| step.event["ack"].as_str()).collect::<Vec<_>>(), expected);
            for step in gates {
                let deadline = zero + step.at + SYNC_WAIT;
                let before = zero + step.at + SYNC_WAIT.saturating_sub(Duration::from_millis(1));
                assert_eq!(Gate::check(&step, zero, None, before), Gate::Waiting);
                assert_eq!(Gate::check(&step, zero, None, deadline), Gate::RequiredTimeout);
                assert_eq!(Gate::check(&step, zero, Some(deadline), deadline), Gate::RequiredTimeout);
                assert_eq!(Gate::check(&step, zero, Some(before), deadline), Gate::Received(before));
            }
        }
    }

    #[test]
    fn an_ungated_script_can_continue_without_the_browser_probe() {
        let step = Step::sync(Duration::ZERO);
        let zero = Instant::now();
        let deadline = zero + SYNC_WAIT;
        assert_eq!(Gate::check(&step, zero, None, deadline), Gate::OptionalTimeout(deadline));
    }
}
