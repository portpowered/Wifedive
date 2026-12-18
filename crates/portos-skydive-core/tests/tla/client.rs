//! `SkydiveClient.tla`: the combined model. Its invariants are the other three models' (session
//! close and receipts, memory acknowledgements, batch order, inspect outcomes), so the client walk
//! interleaves all their actions over one session and checks all their invariants after each tick.
//! It also drives review cards (`computer.confirm`), which no reference model covers; see
//! [`super::review`].

use super::Model;
use super::common::Common;
use super::inspect::Inspect;
use super::memory::Memory;
use super::review::Review;
use super::session::Session;

pub fn models() -> Vec<Box<dyn Model>> {
    vec![
        Box::new(Common::default()),
        Box::new(Session::new()),
        Box::new(Memory::default()),
        Box::new(Inspect::default()),
        Box::new(Review::default()),
    ]
}
