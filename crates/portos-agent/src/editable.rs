//! The droid's settings that people change: from the tray's Droid
//! settings window and `portos agent settings`. Each key's kind and
//! default, the limits, the voices and reasoning efforts offered, and the
//! check made before a value is written.
//!
//! Plain data, the shared voice catalogue and `serde_json`: the tray compiles this file too
//! (`#[path]`), so it checks a change field by field without linking the
//! droid's crate. `Settings::from_config` makes the same
//! checks on what it reads.
//!
//! Every key here is in the instance's `[config]`, so changing one
//! restarts the droid (the daemon replaces an instance whose config
//! changed): it applies from the next call, thread or turn. A call that is
//! up when it changes ends.

use portos_voice::grok;
use serde_json::{Value, json};

/// This credential is an instance secret, never an editable setting.
pub const GROK_KEY: &str = "xai-api-key";

/// The Grok Voice models and reasoning levels offered in Droid settings.
pub const GROK_MODELS: &[&str] = grok::MODELS;
pub const DELEGATES: &[&str] = &["auto", "grok", "chatgpt", "off"];
pub const GROK_AUTH: &[&str] = &["account", "api_key"];
pub const GROK_EFFORTS: &[&str] = &["none", "high"];
pub const GROK_INSTRUCTIONS_MAX: usize = 4000;
pub const GROK_SPEED_MIN: f64 = 0.7;
pub const GROK_SPEED_MAX: f64 = 1.5;

/// The most characters `live_instructions` may have.
pub const LIVE_INSTRUCTIONS_MAX: usize = 4000;
/// The most characters `codex_instructions` may have.
pub const CODEX_INSTRUCTIONS_MAX: usize = 8000;
/// The longest `model` name.
pub const MODEL_MAX: usize = 64;
/// `session_idle_seconds`' range.
pub const SESSION_IDLE_MIN: u64 = 5;
pub const SESSION_IDLE_MAX: u64 = 3600;

/// The reasoning efforts `codex_reasoning_effort` takes: Codex's
/// `model_reasoning_effort` levels. Not every model has every level.
pub const REASONING_EFFORTS: &[&str] = &["minimal", "low", "medium", "high", "xhigh", "max", "ultra"];

/// FALLBACK ONLY. GPT-Live's voices (`voice = "live"`) when the droid's
/// Codex cannot be asked for them. The droid asks Codex
/// (`thread/realtime/listVoices`, its `v3` list) and offers what it lists
/// (`portos_agent::voices`); this is that list as Codex 0.171 answers it.
pub const FALLBACK_LIVE_VOICES: &[&str] = &[
    "juniper", "maple", "spruce", "ember", "vale", "breeze", "arbor", "sol", "cove", "marin", "aube", "bubbie", "haetsal", "hanul",
    "himari", "leher", "miko", "neer", "porto", "rindo", "rio", "rivage", "selva", "sonna", "tinta", "viola",
];

/// FALLBACK ONLY. The Realtime API's voices (`voice = "realtime"`) when
/// the droid's Codex cannot be asked for them (Codex's `v2` list, as 0.171
/// answers it). A name in neither this nor Codex's list falls back to
/// `marin`.
pub const FALLBACK_REALTIME_VOICES: &[&str] = &["alloy", "ash", "ballad", "coral", "echo", "sage", "shimmer", "verse", "marin", "cedar"];

/// What a setting's value is.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Kind {
    Text,
    Bool,
    Number,
    /// A whole number of seconds.
    Seconds,
}

/// One setting people change.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Setting {
    pub key: &'static str,
    pub kind: Kind,
}

/// The settings, in the order the window and `portos agent settings` show
/// them.
pub const SETTINGS: &[Setting] = &[
    Setting { key: "voice", kind: Kind::Text },
    Setting { key: "voice_name", kind: Kind::Text },
    Setting { key: "live_instructions", kind: Kind::Text },
    Setting { key: "delegate_provider", kind: Kind::Text },
    Setting { key: "grok_agent_model", kind: Kind::Text },
    Setting { key: "grok_agent_instructions", kind: Kind::Text },
    Setting { key: "grok_local_tools", kind: Kind::Bool },
    Setting { key: "grok_camera", kind: Kind::Bool },
    Setting { key: "grok_auth", kind: Kind::Text },
    Setting { key: "grok_model", kind: Kind::Text },
    Setting { key: "grok_voice", kind: Kind::Text },
    Setting { key: "grok_reasoning_effort", kind: Kind::Text },
    Setting { key: "grok_instructions", kind: Kind::Text },
    Setting { key: "grok_speed", kind: Kind::Number },
    Setting { key: "grok_live_transcript", kind: Kind::Bool },
    Setting { key: "grok_resumption", kind: Kind::Bool },
    Setting { key: "grok_web_search", kind: Kind::Bool },
    Setting { key: "grok_x_search", kind: Kind::Bool },
    Setting { key: "codex_instructions", kind: Kind::Text },
    Setting { key: "model", kind: Kind::Text },
    Setting { key: "codex_reasoning_effort", kind: Kind::Text },
    Setting { key: "camera", kind: Kind::Bool },
    Setting { key: "sounds", kind: Kind::Bool },
    Setting { key: "grok_session_idle_seconds", kind: Kind::Seconds },
    Setting { key: "session_idle_seconds", kind: Kind::Seconds },
];

/// The setting called `key`, if people change it.
#[must_use]
pub fn setting(key: &str) -> Option<Setting> {
    SETTINGS.iter().copied().find(|s| s.key == key)
}

/// What the droid does when `key` is not set: `null` where Codex or
/// GPT-Live decides (the account's voice, Codex's model and effort).
#[must_use]
pub fn default(key: &str) -> Value {
    match key {
        "voice" => json!("live"),
        "delegate_provider" => json!("auto"),
        "grok_agent_model" => json!(grok::agent::DEFAULT_MODEL),
        "grok_agent_instructions" => json!(""),
        "grok_local_tools" => json!(true),
        "grok_camera" => json!(false),
        "grok_auth" => json!("api_key"),
        "grok_model" => json!(grok::DEFAULT_MODEL),
        "grok_voice" => json!(grok::DEFAULT_VOICE),
        "grok_reasoning_effort" => json!("none"),
        "grok_speed" => json!(1.0),
        "live_instructions" | "grok_instructions" | "codex_instructions" => json!(""),
        "camera" => json!(false),
        "sounds" | "grok_live_transcript" | "grok_resumption" | "grok_web_search" | "grok_x_search" => json!(true),
        "grok_session_idle_seconds" => json!(20),
        "session_idle_seconds" => json!(30),
        _ => Value::Null,
    }
}

/// Why a value was refused: the setting, a reason such as
/// `LIVE_INSTRUCTIONS_TOO_LONG`, and a message that says what is allowed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Invalid {
    pub key: String,
    pub reason: &'static str,
    pub message: String,
}

fn invalid(key: &str, reason: &'static str, message: impl Into<String>) -> Invalid {
    Invalid { key: key.to_owned(), reason, message: message.into() }
}

/// A voice name: lowercase letters, at most 32. Only the shape is
/// checked here, so any voice Codex lists (`himari`, `hanul`, ...) is taken;
/// the droid checks the name against Codex's list when a call starts.
#[must_use]
pub fn is_voice_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase())
}

fn too_long(key: &str, reason: &'static str, text: &str, max: usize) -> Result<(), Invalid> {
    let n = text.chars().count();
    if n > max {
        return Err(invalid(key, reason, format!("{key} is {n} characters; it may have at most {max}")));
    }
    Ok(())
}

/// Checks `value` for the setting `key`. `null` (not set) is always
/// allowed.
///
/// # Errors
/// [`Invalid`]: `SETTING_UNKNOWN` for a key people do not change here,
/// `SETTING_TYPE_INVALID` for a value of the wrong type, or the key's own
/// reason.
pub fn check(key: &str, value: &Value) -> Result<(), Invalid> {
    let Some(setting) = setting(key) else {
        let keys: Vec<&str> = SETTINGS.iter().map(|s| s.key).collect();
        return Err(invalid(key, "SETTING_UNKNOWN", format!("{key:?} is not a droid setting; the settings are {}", keys.join(", "))));
    };
    if value.is_null() {
        return Ok(());
    }
    match setting.kind {
        Kind::Text if !value.is_string() => return Err(invalid(key, "SETTING_TYPE_INVALID", format!("{key} must be text"))),
        Kind::Bool if !value.is_boolean() => return Err(invalid(key, "SETTING_TYPE_INVALID", format!("{key} must be true or false"))),
        Kind::Number if !value.is_number() => return Err(invalid(key, "SETTING_TYPE_INVALID", format!("{key} must be a number"))),
        Kind::Seconds if !value.is_u64() => {
            return Err(invalid(key, "SETTING_TYPE_INVALID", format!("{key} must be a whole number of seconds")));
        }
        _ => {}
    }
    let text = value.as_str().unwrap_or_default();
    match key {
        "voice" if !matches!(text, "live" | "realtime" | "grok" | "wifedive" | "off") => {
            Err(invalid(key, "VOICE_INVALID", format!("voice {text:?} is not live, realtime, grok, wifedive or off")))
        }
        "delegate_provider" if !DELEGATES.contains(&text) => {
            Err(invalid(key, "DELEGATE_PROVIDER_INVALID", "Choose auto, grok, chatgpt or off for the background agent."))
        }
        "grok_agent_model" if !grok::agent::valid_model(text) => {
            Err(invalid(key, "GROK_AGENT_MODEL_INVALID", "Enter a Grok text and vision model such as grok-4.7."))
        }
        "grok_agent_instructions" => too_long(key, "GROK_AGENT_INSTRUCTIONS_TOO_LONG", text, GROK_INSTRUCTIONS_MAX),
        "grok_auth" if !GROK_AUTH.contains(&text) => {
            Err(invalid(key, "GROK_AUTH_INVALID", "Choose account or api_key for Grok authentication."))
        }
        "grok_model" if !GROK_MODELS.contains(&text) => {
            Err(invalid(key, "GROK_MODEL_INVALID", format!("Choose a Grok Voice model from {}.", GROK_MODELS.join(", "))))
        }
        "grok_voice" if !grok::valid_voice(text) => {
            Err(invalid(key, "GROK_VOICE_INVALID", "Choose a Grok voice or enter a valid custom voice ID."))
        }
        "grok_speed" if !(GROK_SPEED_MIN..=GROK_SPEED_MAX).contains(&value.as_f64().unwrap_or_default()) => {
            Err(invalid(key, "GROK_SPEED_INVALID", format!("Grok speed must be from {GROK_SPEED_MIN} to {GROK_SPEED_MAX}.")))
        }
        "grok_reasoning_effort" if !GROK_EFFORTS.contains(&text) => {
            Err(invalid(key, "GROK_REASONING_EFFORT_INVALID", "Choose none or high for Grok reasoning effort."))
        }
        "grok_instructions" => too_long(key, "GROK_INSTRUCTIONS_TOO_LONG", text, GROK_INSTRUCTIONS_MAX),
        "voice_name" if !is_voice_name(text) => {
            Err(invalid(key, "VOICE_NAME_INVALID", format!("voice_name {text:?} is not a voice name (lowercase letters, such as juniper)")))
        }
        "live_instructions" => too_long(key, "LIVE_INSTRUCTIONS_TOO_LONG", text, LIVE_INSTRUCTIONS_MAX),
        "codex_instructions" => too_long(key, "CODEX_INSTRUCTIONS_TOO_LONG", text, CODEX_INSTRUCTIONS_MAX),
        "model" if text.is_empty() || text.chars().count() > MODEL_MAX || text.chars().any(|c| c.is_whitespace() || c.is_control()) => {
            Err(invalid(key, "MODEL_INVALID", format!("model {text:?} is not a model name (at most {MODEL_MAX} characters, no spaces)")))
        }
        "codex_reasoning_effort" if !REASONING_EFFORTS.contains(&text) => Err(invalid(
            key,
            "REASONING_EFFORT_INVALID",
            format!("codex_reasoning_effort {text:?} is not one of {}", REASONING_EFFORTS.join(", ")),
        )),
        "session_idle_seconds" | "grok_session_idle_seconds"
            if !(SESSION_IDLE_MIN..=SESSION_IDLE_MAX).contains(&value.as_u64().unwrap_or(0)) =>
        {
            Err(invalid(key, "SESSION_IDLE_INVALID", format!("{key} must be from {SESSION_IDLE_MIN} to {SESSION_IDLE_MAX}")))
        }
        _ => Ok(()),
    }
}

/// `text` (as typed on a command line) as the value of `key`, checked:
/// `None` for an empty text, which puts the default back.
///
/// # Errors
/// [`Invalid`], as [`check`]; `SETTING_TYPE_INVALID` for text that is not
/// the key's kind.
pub fn parse(key: &str, text: &str) -> Result<Option<Value>, Invalid> {
    let Some(setting) = setting(key) else {
        check(key, &Value::Null)?;
        return Ok(None);
    };
    if text.trim().is_empty() {
        return Ok(None);
    }
    let value = match setting.kind {
        Kind::Text => json!(text),
        Kind::Number => json!(text.trim().parse::<f64>().ok().filter(|n| n.is_finite()).ok_or_else(|| invalid(
            key,
            "SETTING_TYPE_INVALID",
            format!("{key} must be a number")
        ))?),
        Kind::Bool => match text.trim() {
            "true" | "on" | "yes" => json!(true),
            "false" | "off" | "no" => json!(false),
            _ => return Err(invalid(key, "SETTING_TYPE_INVALID", format!("{key} must be true or false"))),
        },
        Kind::Seconds => json!(text.trim().parse::<u64>().map_err(|_| invalid(
            key,
            "SETTING_TYPE_INVALID",
            format!("{key} must be a whole number of seconds")
        ))?),
    };
    check(key, &value)?;
    Ok(Some(value))
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    #[test]
    fn settings_parse_and_check() {
        assert_eq!(parse("camera", "on").unwrap(), Some(json!(true)));
        assert_eq!(parse("camera", "false").unwrap(), Some(json!(false)));
        assert_eq!(parse("session_idle_seconds", "90").unwrap(), Some(json!(90)));
        assert_eq!(parse("live_instructions", "You are a pirate.\nSay ahoy.").unwrap(), Some(json!("You are a pirate.\nSay ahoy.")));
        assert_eq!(parse("codex_reasoning_effort", "high").unwrap(), Some(json!("high")));
        assert_eq!(parse("model", "gpt-6.2-sol").unwrap(), Some(json!("gpt-6.2-sol")));
        assert_eq!(parse("live_instructions", "").unwrap(), None, "empty is the default");
        assert_eq!(parse("voice_name", "  ").unwrap(), None);
        assert_eq!(parse("voice", "").unwrap(), None);
        assert_eq!(parse("voice", "wifedive").unwrap(), Some(json!("wifedive")));
        assert_eq!(parse("voice", "grok").unwrap(), Some(json!("grok")));
        assert_eq!(parse("grok_auth", "account").unwrap(), Some(json!("account")));
        assert_eq!(default("grok_auth"), "api_key");
        assert_eq!(parse("grok_voice", "ara").unwrap(), Some(json!("ara")));
        assert_eq!(parse("grok_voice", "custom_A1Bb98").unwrap(), Some(json!("custom_A1Bb98")));
        assert_eq!(parse("grok_speed", "0.7").unwrap(), Some(json!(0.7)));
        assert_eq!(parse("grok_speed", "1.5").unwrap(), Some(json!(1.5)));
        assert_eq!(parse("grok_x_search", "off").unwrap(), Some(json!(false)));
        assert_eq!(parse("grok_model", "").unwrap(), None);
        assert_eq!(parse("grok_reasoning_effort", "none").unwrap(), Some(json!("none")));
        assert!(check("live_instructions", &json!("a".repeat(LIVE_INSTRUCTIONS_MAX))).is_ok());
        // Characters, not bytes.
        assert!(check("codex_instructions", &json!("é".repeat(CODEX_INSTRUCTIONS_MAX))).is_ok());
        assert!(check("model", &Value::Null).is_ok(), "not set");
        for s in SETTINGS {
            assert_eq!(check(s.key, &default(s.key)).map_err(|e| e.reason), Ok(()), "{}", s.key);
        }
    }

    #[test]
    fn bad_settings_say_why() {
        for (key, text, reason) in [
            ("codex_reasoning_effort", "extreme", "REASONING_EFFORT_INVALID"),
            ("voice_name", "Juniper", "VOICE_NAME_INVALID"),
            ("voice", "unsupported", "VOICE_INVALID"),
            ("grok_model", "gpt-live", "GROK_MODEL_INVALID"),
            ("grok_auth", "auto", "GROK_AUTH_INVALID"),
            ("grok_voice", "juniper", "GROK_VOICE_INVALID"),
            ("grok_speed", "1.51", "GROK_SPEED_INVALID"),
            ("grok_speed", "0.69", "GROK_SPEED_INVALID"),
            ("grok_speed", "NaN", "SETTING_TYPE_INVALID"),
            ("grok_reasoning_effort", "medium", "GROK_REASONING_EFFORT_INVALID"),
            ("grok_api_key", "secret", "SETTING_UNKNOWN"),
            ("model", "gpt 6", "MODEL_INVALID"),
            ("session_idle_seconds", "1", "SESSION_IDLE_INVALID"),
            ("session_idle_seconds", "soon", "SETTING_TYPE_INVALID"),
            ("camera", "maybe", "SETTING_TYPE_INVALID"),
            ("wake_model", "x.json", "SETTING_UNKNOWN"),
        ] {
            let e = parse(key, text).unwrap_err();
            assert_eq!((e.key.as_str(), e.reason), (key, reason), "{key}={text}");
        }
        let long = check("live_instructions", &json!("a".repeat(LIVE_INSTRUCTIONS_MAX + 1))).unwrap_err();
        assert_eq!(long.reason, "LIVE_INSTRUCTIONS_TOO_LONG");
        assert_eq!(long.message, "live_instructions is 4001 characters; it may have at most 4000");
        let long = check("codex_instructions", &json!("a".repeat(CODEX_INSTRUCTIONS_MAX + 1))).unwrap_err();
        assert_eq!(long.reason, "CODEX_INSTRUCTIONS_TOO_LONG");
        assert_eq!(check("camera", &json!("yes")).unwrap_err().reason, "SETTING_TYPE_INVALID");
    }

    /// The plugin's schema says the same: each setting is in it, with these
    /// limits, so the daemon refuses what the window and the CLI refuse.
    #[test]
    fn the_schema_agrees() {
        let schema: Value = serde_json::from_str(include_str!("../plugin/config.schema.json")).unwrap();
        let p = &schema["properties"];
        for s in SETTINGS {
            let kind = match s.kind {
                Kind::Text => "string",
                Kind::Bool => "boolean",
                Kind::Number => "number",
                Kind::Seconds => "integer",
            };
            assert_eq!(p[s.key]["type"], kind, "{}", s.key);
        }
        assert_eq!(p["live_instructions"]["maxLength"], LIVE_INSTRUCTIONS_MAX);
        assert!(p["voice"]["enum"].as_array().unwrap().contains(&json!("grok")));
        assert_eq!(p["grok_model"]["enum"], json!(GROK_MODELS));
        assert_eq!(p["grok_auth"]["enum"], json!(GROK_AUTH));
        assert_eq!(p["grok_speed"]["minimum"], GROK_SPEED_MIN);
        assert_eq!(p["grok_speed"]["maximum"], GROK_SPEED_MAX);
        assert!(grok::VOICES.iter().all(|name| grok::valid_voice(name)));
        assert_eq!(p["grok_reasoning_effort"]["enum"], json!(GROK_EFFORTS));
        assert_eq!(p["grok_instructions"]["maxLength"], GROK_INSTRUCTIONS_MAX);
        assert_eq!(p["codex_instructions"]["maxLength"], CODEX_INSTRUCTIONS_MAX);
        assert_eq!(p["codex_reasoning_effort"]["enum"], json!(REASONING_EFFORTS));
        assert_eq!(p["session_idle_seconds"]["minimum"], SESSION_IDLE_MIN);
        assert_eq!(p["session_idle_seconds"]["maximum"], SESSION_IDLE_MAX);
        assert!(FALLBACK_LIVE_VOICES.iter().chain(FALLBACK_REALTIME_VOICES).all(|v| is_voice_name(v)));
    }
}
