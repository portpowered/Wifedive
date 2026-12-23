use super::Measurement;
use portos_skydive_core::time::{NS_PER_S, TICK_NS};
use portos_skydive_media::CONTEXT_FPS;

pub const DECISION: u64 = 100_000_000;
pub const FRAME: u64 = NS_PER_S.div_ceil(CONTEXT_FPS as u64);

pub fn within(m: Measurement) -> (bool, bool, bool) {
    let local = (TICK_NS + FRAME) / 1000;
    // The exact fixture phase leaves 28.333 ms of the first frame after injection.
    let tick_ok = m.decision_to_input_us.unwrap() <= TICK_NS / 1000;
    let server = DECISION / 1000;
    (
        m.request_to_decision_us.unwrap() <= server,
        tick_ok && m.decision_to_visible_us.unwrap() <= local,
        m.request_to_visible_us.unwrap() <= local + server,
    )
}
