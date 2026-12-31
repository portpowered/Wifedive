//! `perform-actions`: the list of mouse and keyboard actions as callers send
//! it, checked whole before the first one runs. [`crate::run`] performs it.
//!
//! One bad action refuses the list, so a caller never has to work out how
//! much of a list it got wrong was done.

use portos_desktop_contract::keys;
use portos_jsonrpc::{RpcError, error_codes};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};

use crate::backend::{Button, Point};
use crate::fail;

/// Most actions in one list, and the longest one may take: the
/// configuration this computer declares.
pub const MAX_ACTIONS: usize = 50;
pub const MAX_DURATION_MS: u64 = 15_000;
/// The action types, as the configuration lists them.
pub const KINDS: [&str; 11] =
    ["MOVE", "CLICK", "BUTTON_DOWN", "BUTTON_UP", "DRAG", "SCROLL", "KEY_PRESS", "KEY_DOWN", "KEY_UP", "TYPE_TEXT", "WAIT"];
/// Messages of the earlier development builds that `perform-actions` replaced.
pub const RETIRED: [&str; 7] = ["click", "move-pointer", "drag", "scroll", "type-text", "press-key", "wait"];

const MAX_TEXT: usize = 10_000;
/// The longest any one hold, move or pause may take.
const MAX_STEP_MS: u64 = 10_000;
/// The longest input may stay down after a list (`keepHeldMs`).
const MAX_KEEP_MS: u64 = 10_000;
const MAX_DRAG_POINTS: usize = 64;
/// The largest scroll in one action, in notches, on either axis.
const MAX_SCROLL: i32 = 100;
const MAX_CLICKS: u8 = 3;
const MAX_PRESSES: u8 = 50;
/// The pause between presses of a key that is held on each.
pub(crate) const PRESS_GAP_MS: u64 = 30;
/// The least a key press and a typed character take, for the duration check.
const KEY_MS: u64 = 20;
/// A drag with no duration goes at this speed, within these bounds.
const DRAG_PX_PER_MS: f64 = 1.5;
const DRAG_MS: std::ops::RangeInclusive<f64> = 100.0..=1000.0;

/// A mouse button, as the interface names it.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum MouseButton {
    #[default]
    Left,
    Right,
    Middle,
}

impl From<MouseButton> for Button {
    fn from(b: MouseButton) -> Self {
        match b {
            MouseButton::Left => Self::Left,
            MouseButton::Right => Self::Right,
            MouseButton::Middle => Self::Middle,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "UPPERCASE")]
pub(crate) enum Modifier {
    Control,
    Shift,
    Alt,
    Meta,
}

impl Modifier {
    pub(crate) fn key(self) -> Key {
        let (value, name) = match self {
            Self::Control => ("Control", "control"),
            Self::Shift => ("Shift", "shift"),
            Self::Alt => ("Alt", "alt"),
            Self::Meta => ("Meta", "meta"),
        };
        Key { value: value.into(), name: name.into(), shift: false }
    }
}

/// A key: the W3C value the caller wrote, and the name backends know it by.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(try_from = "String")]
pub(crate) struct Key {
    pub value: String,
    pub name: String,
    /// The character needs Shift (`A`, `!`).
    pub shift: bool,
}

impl TryFrom<String> for Key {
    type Error = String;

    fn try_from(value: String) -> Result<Self, String> {
        match keys::web_key(&value) {
            Some((name, shift)) => Ok(Self { value, name, shift }),
            None => Err(format!(
                "{value:?} is not a key this computer can press; use a W3C key value such as \"a\", \"Enter\" or \"ArrowLeft\", or TYPE_TEXT for text"
            )),
        }
    }
}

/// One action, as the interface defines it.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "type", rename_all = "SCREAMING_SNAKE_CASE", rename_all_fields = "camelCase", deny_unknown_fields)]
pub(crate) enum Action {
    Move {
        position: Point,
        #[serde(default)]
        duration_ms: u64,
    },
    Click {
        position: Option<Point>,
        #[serde(default)]
        button: MouseButton,
        #[serde(default = "one")]
        count: u8,
        #[serde(default)]
        hold_ms: u64,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    ButtonDown {
        #[serde(default)]
        button: MouseButton,
    },
    ButtonUp {
        #[serde(default)]
        button: MouseButton,
    },
    Drag {
        path: Vec<Point>,
        #[serde(default)]
        button: MouseButton,
        duration_ms: Option<u64>,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    Scroll {
        position: Option<Point>,
        #[serde(default)]
        delta_x: i32,
        #[serde(default)]
        delta_y: i32,
        #[serde(default)]
        modifiers: Vec<Modifier>,
    },
    KeyPress {
        key: Key,
        #[serde(default)]
        modifiers: Vec<Modifier>,
        #[serde(default = "one")]
        count: u8,
        #[serde(default)]
        hold_ms: u64,
    },
    KeyDown {
        key: Key,
    },
    KeyUp {
        key: Key,
    },
    TypeText {
        text: String,
    },
    Wait {
        duration_ms: u64,
    },
}

const fn one() -> u8 {
    1
}

impl Action {
    /// The least time it takes, in milliseconds.
    fn duration(&self) -> u64 {
        match self {
            Self::Move { duration_ms, .. } | Self::Wait { duration_ms } => *duration_ms,
            Self::Click { hold_ms, .. } => *hold_ms,
            Self::Drag { path, duration_ms, .. } => duration_ms.unwrap_or_else(|| natural_drag(path)),
            Self::KeyPress { count, hold_ms: 0, .. } => u64::from(*count) * KEY_MS,
            Self::KeyPress { count, hold_ms, .. } => u64::from(*count) * hold_ms + u64::from(count.saturating_sub(1)) * PRESS_GAP_MS,
            Self::TypeText { text } => u64::try_from(text.chars().count()).unwrap_or(u64::MAX).saturating_mul(KEY_MS),
            Self::ButtonDown { .. } | Self::ButtonUp { .. } | Self::Scroll { .. } | Self::KeyDown { .. } | Self::KeyUp { .. } => 0,
        }
    }

    /// Checks the limits its type alone does not, against a picture of this size.
    fn check(&self, (width, height): (u32, u32)) -> Result<(), String> {
        let inside = |p: &Point| {
            let ok = p.x < width && p.y < height;
            ok.then_some(()).ok_or_else(|| format!("position ({}, {}) is outside the {width}x{height} picture", p.x, p.y))
        };
        let within = |name: &str, ms: u64| (ms <= MAX_STEP_MS).then_some(()).ok_or_else(|| format!("{name} must be at most {MAX_STEP_MS}"));
        match self {
            Self::Move { position, duration_ms } => inside(position).and_then(|()| within("durationMs", *duration_ms)),
            Self::Click { position, count, hold_ms, .. } => {
                position.as_ref().map_or(Ok(()), inside)?;
                if !(1..=MAX_CLICKS).contains(count) {
                    return Err(format!("count must be 1-{MAX_CLICKS}"));
                }
                within("holdMs", *hold_ms)
            }
            Self::Drag { path, duration_ms, .. } => {
                if !(2..=MAX_DRAG_POINTS).contains(&path.len()) {
                    return Err(format!("path must have 2-{MAX_DRAG_POINTS} points"));
                }
                path.iter().try_for_each(inside)?;
                within("durationMs", duration_ms.unwrap_or(0))
            }
            Self::Scroll { position, delta_x, delta_y, .. } => {
                position.as_ref().map_or(Ok(()), inside)?;
                match (*delta_x, *delta_y) {
                    (0, 0) => Err("deltaX or deltaY is required".into()),
                    (x, y) if [x, y].iter().all(|d| (-MAX_SCROLL..=MAX_SCROLL).contains(d)) => Ok(()),
                    _ => Err(format!("deltaX and deltaY must be from -{MAX_SCROLL} to {MAX_SCROLL}")),
                }
            }
            Self::KeyPress { count, hold_ms, .. } => {
                if !(1..=MAX_PRESSES).contains(count) {
                    return Err(format!("count must be 1-{MAX_PRESSES}"));
                }
                within("holdMs", *hold_ms)
            }
            Self::TypeText { text } => match text.chars().count() {
                0 => Err("text is required".into()),
                n if n > MAX_TEXT => Err(format!("text is longer than {MAX_TEXT} characters")),
                _ => Ok(()),
            },
            Self::Wait { duration_ms: 0 } => Err(format!("durationMs must be 1-{MAX_STEP_MS}")),
            Self::Wait { duration_ms } => within("durationMs", *duration_ms),
            Self::ButtonDown { .. } | Self::ButtonUp { .. } | Self::KeyDown { .. } | Self::KeyUp { .. } => Ok(()),
        }
    }
}

/// The distance between two points, in pixels.
pub(crate) fn distance(a: Point, b: Point) -> f64 {
    (f64::from(a.x) - f64::from(b.x)).hypot(f64::from(a.y) - f64::from(b.y))
}

/// How long a drag with no duration takes: about as long as a hand would.
#[allow(clippy::cast_possible_truncation, clippy::cast_sign_loss)] // clamped to DRAG_MS
pub(crate) fn natural_drag(path: &[Point]) -> u64 {
    let length: f64 = path.windows(2).map(|p| distance(p[0], p[1])).sum();
    (length / DRAG_PX_PER_MS).clamp(*DRAG_MS.start(), *DRAG_MS.end()) as u64
}

/// The whole list, or the first thing wrong with it. `size` is the observed
/// picture's.
pub(crate) fn parse(body: &Value, size: (u32, u32)) -> Result<Vec<Action>, RpcError> {
    let list = body.get("actions").and_then(Value::as_array).filter(|a| !a.is_empty());
    let list = list.ok_or_else(|| RpcError::invalid_params("actions must list at least one action"))?;
    if list.len() > MAX_ACTIONS {
        return Err(too_long(format!("{} actions; the most in one list is {MAX_ACTIONS}", list.len())));
    }
    let actions = list
        .iter()
        .enumerate()
        .map(|(i, v)| {
            let action = Action::deserialize(v).map_err(|e| e.to_string());
            action
                .and_then(|a| a.check(size).map(|()| a))
                .map_err(|e| fail(error_codes::INVALID_PARAMS, "ACTION_INVALID", format!("actions[{i}]: {e}; nothing was sent")))
        })
        .collect::<Result<Vec<_>, _>>()?;
    let total = actions.iter().map(Action::duration).fold(0, u64::saturating_add);
    if total > MAX_DURATION_MS {
        return Err(too_long(format!("the actions take at least {total} ms; the longest one list may take is {MAX_DURATION_MS} ms")));
    }
    Ok(actions)
}

fn too_long(message: String) -> RpcError {
    fail(error_codes::INVALID_PARAMS, "BATCH_TOO_LONG", format!("{message}; send them in several perform-actions. Nothing was sent"))
        .with_data("maxBatchActions", json!(MAX_ACTIONS))
        .with_data("maxBatchDuration", json!(MAX_DURATION_MS))
}

/// `keepHeldMs`: how long what is still down may stay down.
pub(crate) fn keep_held(body: &Value) -> Result<u64, RpcError> {
    match body.get("keepHeldMs") {
        None | Some(Value::Null) => Ok(0),
        Some(v) => v
            .as_u64()
            .filter(|ms| *ms <= MAX_KEEP_MS)
            .ok_or_else(|| RpcError::invalid_params(format!("keepHeldMs must be 0-{MAX_KEEP_MS}"))),
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    const SIZE: (u32, u32) = (160, 100);

    fn check(actions: Value) -> Result<Vec<Action>, RpcError> {
        parse(&json!({ "actions": actions }), SIZE)
    }

    #[test]
    fn every_kind_is_read_with_its_defaults() {
        let at = json!({"x": 1, "y": 2});
        let all = check(json!([
            {"type": "MOVE", "position": at, "durationMs": 100},
            {"type": "CLICK"},
            {"type": "BUTTON_DOWN", "button": "RIGHT"},
            {"type": "BUTTON_UP", "button": "RIGHT"},
            {"type": "DRAG", "path": [at, {"x": 9, "y": 9}]},
            {"type": "SCROLL", "deltaY": -3, "modifiers": ["CONTROL"]},
            {"type": "KEY_PRESS", "key": "A"},
            {"type": "KEY_DOWN", "key": "Shift"},
            {"type": "KEY_UP", "key": "Shift"},
            {"type": "TYPE_TEXT", "text": "hi"},
            {"type": "WAIT", "durationMs": 5},
        ]))
        .unwrap();
        assert_eq!(all.len(), KINDS.len());
        assert_eq!(all[1], Action::Click { position: None, button: MouseButton::Left, count: 1, hold_ms: 0, modifiers: vec![] });
        assert!(matches!(&all[6], Action::KeyPress { key, count: 1, .. } if key.shift && key.name == "a" && key.value == "A"));
    }

    #[test]
    fn one_bad_action_refuses_the_list_and_is_named() {
        let good = json!({"type": "CLICK", "position": {"x": 1, "y": 1}});
        for bad in [
            json!({"type": "TAP"}),
            json!({"type": "CLICK", "position": {"x": 160, "y": 1}}),
            json!({"type": "CLICK", "position": {"x": -1, "y": 1}}),
            json!({"type": "CLICK", "count": 4}),
            json!({"type": "CLICK", "clickCount": 2}),
            json!({"type": "CLICK", "button": "left"}),
            json!({"type": "CLICK", "holdMs": 10_001}),
            json!({"type": "DRAG", "path": [{"x": 1, "y": 1}]}),
            json!({"type": "SCROLL"}),
            json!({"type": "SCROLL", "deltaY": 101}),
            json!({"type": "KEY_PRESS", "key": "ctrl+a"}),
            json!({"type": "KEY_PRESS", "key": "a", "count": 51}),
            json!({"type": "TYPE_TEXT", "text": ""}),
            json!({"type": "WAIT", "durationMs": 0}),
            json!("CLICK"),
        ] {
            let e = check(json!([good, bad])).unwrap_err();
            assert_eq!(
                (e.code, e.data.as_ref().unwrap()["reason"].as_str()),
                (error_codes::INVALID_PARAMS, Some("ACTION_INVALID")),
                "{bad}"
            );
            assert!(e.message.starts_with("actions[1]: "), "{}", e.message);
        }
        assert_eq!(check(json!([])).unwrap_err().code, error_codes::INVALID_PARAMS);
    }

    #[test]
    fn a_list_is_bounded_in_length_and_time() {
        let wait = |ms: u64| json!({"type": "WAIT", "durationMs": ms});
        let reason = |e: RpcError| e.data.unwrap()["reason"].clone();
        assert_eq!(check(json!(vec![wait(1); MAX_ACTIONS])).unwrap().len(), MAX_ACTIONS);
        assert_eq!(reason(check(json!(vec![wait(1); MAX_ACTIONS + 1])).unwrap_err()), "BATCH_TOO_LONG");
        assert!(check(json!([wait(10_000), wait(5000)])).is_ok());
        assert_eq!(reason(check(json!([wait(10_000), wait(5001)])).unwrap_err()), "BATCH_TOO_LONG");
        assert_eq!(reason(check(json!([{"type": "TYPE_TEXT", "text": "x".repeat(751)}])).unwrap_err()), "BATCH_TOO_LONG");
    }

    #[test]
    fn a_drag_without_a_duration_takes_as_long_as_its_path() {
        let p = |x| Point { x, y: 0 };
        assert_eq!(natural_drag(&[p(0), p(10)]), 100);
        assert_eq!(natural_drag(&[p(0), p(600)]), 400);
        assert_eq!(natural_drag(&[p(0), p(9000)]), 1000);
    }
}
