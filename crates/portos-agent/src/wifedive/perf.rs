//! The performance panel under the droid (`assets/perfpanel.js`): with the wifedive instance's
//! `performance_stats` on and a call open, the call's numbers from the route's `perf` attribute,
//! which the Skydive worker publishes about once a second (`portos_skydive_session::perf`). Whole-call
//! figures, as a clicker benchmark shows them: clicks a second, clicks a minute, the mean reaction
//! and its split (the agent's part, and ours: command received to input landed). A number the
//! worker has not given yet is `None`, which the page shows as a dash.

use serde_json::Value;

/// What the panel shows ([`crate::avatar::Frame::perf`]).
#[derive(Debug, Clone, Default, PartialEq, serde::Serialize)]
pub struct Panel {
    /// Since the call started: the panel's "Live · m:ss".
    pub elapsed_ms: Option<u64>,
    pub clicks: Option<u64>,
    pub actions: Option<u64>,
    /// Whole call, two decimals.
    pub clicks_per_sec: Option<f64>,
    pub clicks_per_min: Option<u64>,
    /// The mean reaction over the call, and its parts (`agent + us = reaction`).
    pub reaction_ms: Option<u64>,
    pub agent_ms: Option<u64>,
    pub us_ms: Option<u64>,
}

impl Panel {
    /// From the route's `perf` attribute; all dashes with none.
    #[must_use]
    pub fn of(perf: Option<&Value>) -> Panel {
        let Some(perf) = perf.filter(|p| p.is_object()) else { return Panel::default() };
        let call = &perf["call"];
        let reaction = &call["reactionMs"];
        Panel {
            elapsed_ms: perf["elapsedMs"].as_u64(),
            clicks: perf["clicks"].as_u64(),
            actions: perf["actions"].as_u64(),
            clicks_per_sec: call["clicksPerSec"].as_f64().filter(|v| v.is_finite() && *v >= 0.0),
            clicks_per_min: call["clicksPerMin"].as_u64(),
            reaction_ms: reaction["mean"].as_u64(),
            agent_ms: reaction["agent"].as_u64(),
            us_ms: reaction["us"].as_u64(),
        }
    }
}

/// Whether the wifedive instance's settings (`get-status`'s `settings`) turn the panel on.
#[must_use]
pub fn enabled(settings: Option<&Value>) -> bool {
    settings.and_then(|s| s.get("performance_stats")).and_then(Value::as_bool) == Some(true)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use serde_json::json;

    use super::*;

    #[test]
    fn the_panel_takes_the_whole_call_figures() {
        let perf = json!({"elapsedMs": 65_000, "clicks": 130, "actions": 200, "clicksPerMin": 118, "actionsPerMin": 180,
            "reactionMs": {"median": 400, "agent": 300, "us": 100, "samples": 20},
            "call": {"clicksPerSec": 2.0, "clicksPerMin": 120, "reactionMs": {"mean": 484, "agent": 410, "us": 74, "samples": 90}}});
        assert_eq!(
            Panel::of(Some(&perf)),
            Panel {
                elapsed_ms: Some(65_000),
                clicks: Some(130),
                actions: Some(200),
                clicks_per_sec: Some(2.0),
                clicks_per_min: Some(120),
                reaction_ms: Some(484),
                agent_ms: Some(410),
                us_ms: Some(74),
            }
        );
    }

    #[test]
    fn missing_numbers_are_dashes() {
        assert_eq!(Panel::of(None), Panel::default());
        assert_eq!(Panel::of(Some(&json!("nonsense"))), Panel::default());
        let early = json!({"elapsedMs": 900, "clicks": 0, "actions": 0, "clicksPerMin": null,
            "call": {"clicksPerSec": null, "clicksPerMin": null, "reactionMs": null}});
        assert_eq!(Panel::of(Some(&early)), Panel { elapsed_ms: Some(900), clicks: Some(0), actions: Some(0), ..Panel::default() });
        assert_eq!(serde_json::to_value(Panel::default()).unwrap()["reaction_ms"], Value::Null);
    }

    #[test]
    fn only_the_setting_turns_it_on() {
        assert!(enabled(Some(&json!({"performance_stats": true, "hotkey": "off"}))));
        for off in [json!({"performance_stats": false}), json!({"hotkey": "off"}), json!({"performance_stats": "yes"})] {
            assert!(!enabled(Some(&off)), "{off}");
        }
        assert!(!enabled(None));
    }
}
