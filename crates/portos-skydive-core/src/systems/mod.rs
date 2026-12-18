//! Systems. A system module never uses another system or the schedule.
pub mod batches;
pub mod commands;
pub mod context;
pub mod guard;
pub mod history;
pub mod inspect;
pub mod lifecycle;
pub mod memory;
pub mod review;
pub mod safety;
pub mod text_input;
pub mod tools;
