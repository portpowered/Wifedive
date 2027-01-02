//! What an app may tell a device: what the Devices tab has buttons for, and no more.

use serde_json::{Value, json};

/// Messages without a body.
const PLAIN: [&str; 11] = [
    "power/turn-on",
    "power/turn-off",
    "media-player/play",
    "media-player/pause",
    "media-player/next",
    "media-player/previous",
    "robotic-vacuum-cleaner/start",
    "robotic-vacuum-cleaner/pause",
    "robotic-vacuum-cleaner/return-to-dock",
    "lock/lock",
    "barrier-control/close",
];

/// The body to send with `message`: what it takes out of `body`, and nothing else.
///
/// # Errors
/// Why it is refused, in words for who writes the app.
pub fn allowed(message: &str, body: &Value) -> Result<Value, String> {
    let number = |value: &Value, from: f64, to: f64| value.as_f64().filter(|n| (from..=to).contains(n)).map(|_| value.clone());
    let wrong = |takes: &str| format!("{message} takes {takes}, not {body}");
    match message {
        _ if PLAIN.contains(&message) => Ok(json!({})),
        "brightness/set-brightness" => {
            #[allow(clippy::cast_possible_truncation)] // 0 to 100
            let whole = |n: Value| n.as_f64().map(|n| json!({ "brightness": n.round() as i64 }));
            number(&body["brightness"], 0.0, 100.0).and_then(whole).ok_or_else(|| wrong("{brightness: 0 to 100}"))
        }
        "speaker/set-volume" => {
            number(&body["volume"], 0.0, 100.0).map(|n| json!({ "volume": n })).ok_or_else(|| wrong("{volume: 0 to 100}"))
        }
        "speaker/adjust-volume" => {
            let by = number(&body["volumeDelta"], -100.0, 100.0);
            by.map(|n| json!({ "volumeDelta": n })).ok_or_else(|| wrong("{volumeDelta: -100 to 100}"))
        }
        "speaker/set-mute" => body["mute"].as_bool().map(|yes| json!({ "mute": yes })).ok_or_else(|| wrong("{mute: true or false}")),
        "thermostat/set-target-temperature" => {
            let target = &body["targetSetpoint"];
            let value = match target["scale"].as_str() {
                Some("FAHRENHEIT") => number(&target["value"], 45.0, 90.0),
                Some("CELSIUS") => number(&target["value"], 7.0, 32.0),
                _ => None,
            };
            value
                .map(|n| json!({ "targetSetpoint": { "value": n, "scale": target["scale"] } }))
                .ok_or_else(|| wrong("{targetSetpoint: {value, scale}}, 45 to 90 FAHRENHEIT or 7 to 32 CELSIUS"))
        }
        _ => Err(format!("an app cannot send {message}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_what_is_listed_passes_and_only_with_values_in_range() {
        for (message, body, sent) in [
            ("power/turn-on", json!({ "x": 1 }), Some(json!({}))),
            ("power/turn-on", json!(null), Some(json!({}))),
            ("brightness/set-brightness", json!({ "brightness": 49.6, "x": 1 }), Some(json!({ "brightness": 50 }))),
            ("brightness/set-brightness", json!({ "brightness": 101 }), None),
            ("brightness/set-brightness", json!({ "brightness": "50" }), None),
            ("brightness/set-brightness", json!(null), None),
            ("speaker/set-volume", json!({ "volume": -1 }), None),
            ("speaker/set-mute", json!({ "mute": 1 }), None),
            (
                "thermostat/set-target-temperature",
                json!({ "targetSetpoint": { "value": 20.5, "scale": "CELSIUS" }, "lowerSetpoint": {} }),
                Some(json!({ "targetSetpoint": { "value": 20.5, "scale": "CELSIUS" } })),
            ),
            ("thermostat/set-target-temperature", json!({ "targetSetpoint": { "value": 68, "scale": "CELSIUS" } }), None),
            ("thermostat/set-target-temperature", json!({ "targetSetpoint": { "value": 20 } }), None),
            ("lock/unlock", json!({}), None),
            ("barrier-control/open", json!({}), None),
            ("security-panel/disarm", json!({}), None),
            ("power/turn-on/../turn-off", json!({}), None),
        ] {
            assert_eq!(allowed(message, &body).ok(), sent, "{message} {body}");
        }
    }
}
