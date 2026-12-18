//! Shared with the Spotlight integration tests so executor failures exercise the CLI mapping.

pub const FAILURE: u8 = 1;
/// Usage errors (also clap's code).
pub const USAGE: u8 = 2;
pub const INVALID_CONFIG: u8 = 3;
/// The command was sent but its effect is unknown. Check state before retrying.
pub const OUTCOME_UNKNOWN: u8 = 6;
/// No target matched, or the name matched several.
pub const TARGET: u8 = 7;
/// Policy refused the command.
pub const DENIED: u8 = 8;

pub fn by_type(kind: &str) -> Option<u8> {
    match kind {
        "INVALID_PARAMS" => Some(USAGE),
        "INVALID_CONFIG" => Some(INVALID_CONFIG),
        "OUTCOME_UNKNOWN" => Some(OUTCOME_UNKNOWN),
        "NOT_FOUND" | "CONFLICT" => Some(TARGET),
        "DENIED" => Some(DENIED),
        "UNAVAILABLE" => Some(FAILURE),
        _ => None,
    }
}
