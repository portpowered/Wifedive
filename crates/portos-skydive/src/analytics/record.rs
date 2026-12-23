//! What callers tell W21: the `record` message (the tray's install and update pings, setup steps,
//! error cards and menu items) and `start-call`'s and `say`'s `trigger` and `analytics`. Each is
//! read into the closed vocabulary of [`super::event`]; a name or a value it does not declare is
//! refused (`INVALID_PARAMS`, `ANALYTICS_EVENT_INVALID`), never passed on.

use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_session::session::Refusal;
use serde_json::{Map, Value};

use super::Launch;
use super::event::{ErrorCode, Event, Feature, Input, Step, StepOutcome, Trigger, Version};

/// A `record` body, `trigger` or `analytics` that is not one this version declares.
pub(crate) const ANALYTICS_INVALID: Refusal = Refusal {
    code: error_codes::INVALID_PARAMS,
    reason: "ANALYTICS_EVENT_INVALID",
    message: "not a usage statistics event, parameter or value this version declares",
};

fn invalid() -> RpcError {
    ANALYTICS_INVALID.to_rpc_error()
}

/// The keys `event` may have besides `event`.
fn allowed_keys(event: &str) -> Option<&'static [&'static str]> {
    Some(match event {
        "wd_install" => &[],
        "wd_update" => &["from_version"],
        "wd_setup_step" => &["step", "outcome", "error_code"],
        "wd_error" => &["error_code"],
        "wd_feature" => &["name"],
        _ => return None,
    })
}

/// `record`'s body: `{"event": "wd_install"}`, `{"event": "wd_update", "from_version":
/// "0.3.1"}`, `{"event": "wd_setup_step", "step": 4, "outcome": "failed", "error_code":
/// "MICROPHONE_UNAVAILABLE"}`, `{"event": "wd_error", "error_code": "..."}` or `{"event":
/// "wd_feature", "name": "screen"}`. An error code this version does not list is sent as `OTHER`.
///
/// # Errors
/// `ANALYTICS_EVENT_INVALID` for any other body.
pub fn parse_record(body: &Value) -> Result<Event, RpcError> {
    let o = body.as_object().ok_or_else(invalid)?;
    let name = o.get("event").and_then(Value::as_str).ok_or_else(invalid)?;
    let keys = allowed_keys(name).ok_or_else(invalid)?;
    if o.keys().any(|k| k != "event" && !keys.contains(&k.as_str())) {
        return Err(invalid());
    }
    let text = |k: &str| o.get(k).and_then(Value::as_str);
    let code = |o: &Map<String, Value>| match o.get("error_code") {
        None | Some(Value::Null) => Ok(None),
        Some(Value::String(c)) => Ok(Some(ErrorCode::or_other(c))),
        Some(_) => Err(invalid()),
    };
    Ok(match name {
        "wd_install" => Event::Install,
        "wd_update" => Event::Update { from: text("from_version").and_then(Version::parse).ok_or_else(invalid)? },
        "wd_setup_step" => Event::SetupStep {
            step: o.get("step").and_then(Value::as_u64).and_then(Step::new).ok_or_else(invalid)?,
            outcome: text("outcome").and_then(StepOutcome::parse).ok_or_else(invalid)?,
            error_code: code(o)?,
        },
        "wd_error" => Event::Error { code: code(o)?.ok_or_else(invalid)? },
        _ => Event::Feature { name: text("name").and_then(Feature::parse).ok_or_else(invalid)? },
    })
}

/// How a `start-call` (`input` voice) or a `say` (text) asks for its call: `trigger` (`click`,
/// `talk`, `wake_word`, `hotkey` or `cli`; `cli` when absent) and `analytics` (false: no
/// statistics for this call).
///
/// # Errors
/// `ANALYTICS_EVENT_INVALID` for a `trigger` or `analytics` of another kind.
pub fn launch(body: &Value, input: Input) -> Result<Launch, RpcError> {
    let trigger = match body.get("trigger") {
        None | Some(Value::Null) => Trigger::Cli,
        Some(Value::String(t)) => Trigger::parse(t).ok_or_else(invalid)?,
        Some(_) => return Err(invalid()),
    };
    let allowed = match body.get("analytics") {
        None | Some(Value::Null) => true,
        Some(Value::Bool(b)) => *b,
        Some(_) => return Err(invalid()),
    };
    Ok(Launch { trigger, input, allowed })
}
