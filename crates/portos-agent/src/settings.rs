//! The instance's `[config]` (`plugin/config.schema.json`).

use std::path::PathBuf;
use std::time::Duration;

use portos_jsonrpc::{ErrorCode, RpcError, error_codes};
use serde_json::{Value, json};

use crate::editable;

pub use crate::editable::GROK_KEY;

/// A typed error: `data.type` from the code, and `data.reason`.
pub(crate) fn typed(code: ErrorCode, reason: &str, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message).with_data("reason", json!(reason))
}

pub(crate) fn invalid_config(reason: &str, message: impl Into<String>) -> RpcError {
    typed(error_codes::INVALID_CONFIG, reason, message)
}

/// A refused setting (`portos agent settings set`): `INVALID_PARAMS`, with
/// `data.type`, `data.reason` and the setting in `data.key`.
#[must_use]
pub fn invalid_setting(e: editable::Invalid) -> RpcError {
    typed(error_codes::INVALID_PARAMS, e.reason, e.message).with_data("type", json!("INVALID_PARAMS")).with_data("key", json!(e.key))
}

/// A text setting checked with [`editable::check`]; blank is not set.
fn checked_text(config: &Value, key: &str) -> Result<Option<String>, RpcError> {
    let Some(value) = config.get(key).filter(|v| !v.is_null()) else { return Ok(None) };
    editable::check(key, value).map_err(|e| invalid_config(e.reason, e.message))?;
    Ok(value.as_str().map(str::trim).filter(|s| !s.is_empty()).map(str::to_owned))
}

/// How the droid talks back.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Voice {
    /// `GPT-Live` (realtime v3) in the `ChatGPT` account's voice.
    Live,
    /// The Realtime API (v2); needs the patched Codex.
    Realtime,
    /// xAI Grok Voice over the shared realtime voice runtime.
    Grok,
    /// No voice call: text turns and captions only.
    Off,
    /// `wifedive`: a call with the Skydive worker (`portos-skydive`), which
    /// sees the screen and acts on it. The droid's window is its face: it
    /// shows in screen capture and never keeps the keyboard. The page
    /// makes no call of its own and Codex is not in it: Talk starts the call
    /// through the local API ([`crate::wifedive`]).
    Wifedive,
}

impl Voice {
    /// Whether the window's page makes the call with Codex (`live`,
    /// `realtime`): the camera, the brain's `end_call` tool and the page's
    /// WebRTC call need one.
    #[must_use]
    pub fn codex_call(self) -> bool {
        matches!(self, Voice::Live | Voice::Realtime)
    }
}

/// The wake-word engine.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WakeEngine {
    /// The enrolled wake word (`portos agent wake-enroll`): a template matcher.
    Template,
    /// Fires on a sustained 1 kHz tone: tests and demos.
    Tone,
    Off,
}

/// Whether the worker opens the avatar window.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AvatarMode {
    Window,
    /// The avatar server only: tests, or another screen showing the page.
    None,
}

#[derive(Debug, Clone)]
#[allow(clippy::struct_excessive_bools)] // one per on/off setting
pub struct Settings {
    pub name: String,
    pub codex_path: Option<PathBuf>,
    pub portos_path: Option<PathBuf>,
    pub model: Option<String>,
    pub voice: Voice,
    /// The voice the droid speaks in (`voice_name`), such as `juniper`;
    /// `None` keeps GPT-Live's account voice (and the Realtime API's `marin`).
    pub voice_name: Option<String>,
    /// Kept separately so changing the voice provider preserves each choice.
    pub delegate_provider: String,
    pub grok_agent_model: Option<String>,
    pub grok_agent_instructions: Option<String>,
    pub grok_local_tools: bool,
    pub grok_camera: bool,
    pub grok_auth: String,
    pub grok_voice: Option<String>,
    pub grok_model: Option<String>,
    pub grok_instructions: Option<String>,
    pub grok_reasoning_effort: Option<String>,
    pub grok_speed: f64,
    pub grok_live_transcript: bool,
    pub grok_resumption: bool,
    pub grok_web_search: bool,
    pub grok_x_search: bool,
    pub wake_engine: WakeEngine,
    pub wake_model: Option<PathBuf>,
    pub wake_threshold: f32,
    /// Read wake audio from this WAV file instead of the microphone.
    pub wake_wav: Option<PathBuf>,
    /// The window's microphone plays this WAV file, once, instead of the
    /// real one: for tests and demos of a voice call (`call_wav`).
    pub call_wav: Option<PathBuf>,
    pub microphone_device: Option<String>,
    pub avatar: AvatarMode,
    /// The avatar server's port; 0 picks a free one.
    pub avatar_port: u16,
    pub vrm: Option<PathBuf>,
    /// A character pack's folder ([`crate::character`]); it comes before
    /// `vrm`.
    pub character: Option<PathBuf>,
    pub session_idle: Duration,
    /// Safeguards off: Codex runs with full access and no approvals.
    pub unattended: bool,
    /// The voice call also opens the camera, and the brain gets the `camera`
    /// tool, which returns what it sees now. On a Realtime API call
    /// (`voice = "realtime"`) the page also shows the model a frame when the
    /// user starts speaking. Off by default. See [`Settings::sees`].
    pub camera: bool,
    /// The droid's window plays short sounds as a call starts, connects
    /// and ends (`sounds`, on by default).
    pub sounds: bool,
    /// The persona and instructions for the voice (`live_instructions`):
    /// GPT-Live's first developer item when a call starts, before the
    /// droid's own rules.
    pub live_instructions: Option<String>,
    /// More instructions for the Codex brain (`codex_instructions`),
    /// appended to its `AGENTS.md`.
    pub codex_instructions: Option<String>,
    /// Codex's reasoning effort (`codex_reasoning_effort`); `None` leaves it
    /// to Codex.
    pub reasoning_effort: Option<String>,
    /// Codex's service tier (`codex_service_tier`), one of
    /// [`SERVICE_TIERS`]; `None` leaves it to Codex.
    pub service_tier: Option<String>,
    /// During a GPT-Live call the brain hears what is said directly
    /// (`direct_speech`): GPT-Live only listens and speaks the brain's
    /// answers. See [`Settings::direct`].
    pub direct_speech: bool,
    /// On a direct call, each line the user says comes to the brain with
    /// the window in front (`direct_screen`).
    pub direct_screen: bool,
    /// A quiet voice call ends after `session_idle` (`hang_up_when_quiet`);
    /// by default it stays up until someone hangs up.
    pub hang_up_when_quiet: bool,
}

/// The service tiers `codex_service_tier` takes: Codex's `service_tier`
/// ids. `priority` is `ChatGPT`'s Fast mode; not every model has every tier.
pub const SERVICE_TIERS: &[&str] = &["default", "priority", "flex", "ultrafast"];

fn text(config: &Value, key: &str) -> Option<String> {
    config.get(key).and_then(Value::as_str).filter(|s| !s.is_empty()).map(str::to_owned)
}

fn path(config: &Value, key: &str) -> Option<PathBuf> {
    text(config, key).map(PathBuf::from)
}

impl Settings {
    /// Resolve the per-call backend independently of the speech provider.
    #[must_use]
    pub fn grok_agent(&self) -> bool {
        match self.voice {
            Voice::Grok => matches!(self.delegate_provider.as_str(), "auto" | "grok"),
            Voice::Live | Voice::Off => self.delegate_provider == "grok",
            Voice::Realtime | Voice::Wifedive => false,
        }
    }

    #[must_use]
    pub fn uses_grok(&self) -> bool {
        self.voice == Voice::Grok || self.grok_agent()
    }

    #[must_use]
    pub fn needs_codex(&self) -> bool {
        match self.voice {
            Voice::Grok => self.delegate_provider == "chatgpt",
            Voice::Off => !self.grok_agent(),
            _ => true,
        }
    }

    /// The call opens the camera and the brain has the `camera` tool:
    /// `camera` with a call the page makes ([`Voice::codex_call`]).
    #[must_use]
    pub fn sees(&self) -> bool {
        if self.grok_agent() { self.grok_camera && self.voice != Voice::Off } else { self.camera && self.voice.codex_call() }
    }

    /// The brain hears the call directly: `direct_speech` on a GPT-Live
    /// call. The Realtime API (`voice = "realtime"`) answers itself.
    #[must_use]
    pub fn direct(&self) -> bool {
        (self.direct_speech || self.grok_agent()) && self.voice == Voice::Live
    }

    /// The page also sends the realtime model camera stills when the user
    /// starts speaking: `camera` on a Realtime API call. GPT-Live
    /// (`voice = "live"`) takes no image items; one ends its call.
    #[must_use]
    pub fn stills(&self) -> bool {
        self.camera && self.voice == Voice::Realtime
    }

    fn voice_config(config: &Value) -> Result<(Voice, Option<String>), RpcError> {
        let voice = match text(config, "voice").as_deref() {
            None | Some("live") => Voice::Live,
            Some("realtime") => Voice::Realtime,
            Some("grok") => Voice::Grok,
            Some("off") => Voice::Off,
            Some("wifedive") => Voice::Wifedive,
            Some(other) => {
                return Err(invalid_config("VOICE_INVALID", format!("voice {other:?} is not live, realtime, grok, wifedive or off")));
            }
        };
        let voice_name = text(config, "voice_name");
        if let Some(name) = &voice_name
            && !(name.len() <= 32 && name.bytes().all(|b| b.is_ascii_lowercase()))
        {
            return Err(invalid_config(
                "VOICE_NAME_INVALID",
                format!("voice_name {name:?} is not a voice name (lowercase letters, such as juniper)"),
            ));
        }
        Ok((voice, voice_name))
    }

    fn wake_config(config: &Value) -> Result<(WakeEngine, Option<PathBuf>, f32), RpcError> {
        let wake_engine = match text(config, "wake_engine").as_deref() {
            None | Some("template") => WakeEngine::Template,
            Some("tone") => WakeEngine::Tone,
            Some("off") => WakeEngine::Off,
            Some(other) => {
                return Err(invalid_config("WAKE_ENGINE_INVALID", format!("wake_engine {other:?} is not template, tone or off")));
            }
        };
        let wake_model = path(config, "wake_model");
        if wake_engine == WakeEngine::Template && wake_model.is_none() {
            return Err(invalid_config(
                "WAKE_MODEL_REQUIRED",
                "wake_engine \"template\" needs wake_model, a file from `portos agent wake-enroll`; or set wake_engine = \"off\"",
            ));
        }
        #[allow(clippy::cast_possible_truncation)]
        let wake_threshold = config.get("wake_threshold").and_then(Value::as_f64).unwrap_or(0.5) as f32;
        if !(0.0..=1.0).contains(&wake_threshold) {
            return Err(invalid_config("WAKE_THRESHOLD_INVALID", "wake_threshold must be from 0 to 1"));
        }
        Ok((wake_engine, wake_model, wake_threshold))
    }

    pub fn from_config(config: &Value) -> Result<Self, RpcError> {
        let (voice, voice_name) = Self::voice_config(config)?;
        let delegate_provider = checked_text(config, "delegate_provider")?.unwrap_or_else(|| "auto".into());
        let supported = match voice {
            Voice::Grok => true,
            Voice::Live | Voice::Off => delegate_provider != "off",
            Voice::Realtime => matches!(delegate_provider.as_str(), "chatgpt" | "auto"),
            Voice::Wifedive => delegate_provider == "auto",
        };
        if !supported {
            return Err(invalid_setting(crate::editable::Invalid {
                key: "delegate_provider".to_owned(),
                reason: "DELEGATE_PROVIDER_INVALID",
                message: "This voice does not support that agent. Set delegate_provider=auto or select Grok Voice.".into(),
            }));
        }
        let (wake_engine, wake_model, wake_threshold) = Self::wake_config(config)?;
        let avatar = match text(config, "avatar").as_deref() {
            None | Some("window") => AvatarMode::Window,
            Some("none") => AvatarMode::None,
            Some(other) => return Err(invalid_config("AVATAR_INVALID", format!("avatar {other:?} is not window or none"))),
        };
        let (idle_key, default_idle) = if voice == Voice::Grok { ("grok_session_idle_seconds", 20) } else { ("session_idle_seconds", 30) };
        let idle = config.get(idle_key).and_then(Value::as_u64).unwrap_or(default_idle);
        if !(5..=3600).contains(&idle) {
            return Err(invalid_config("SESSION_IDLE_INVALID", format!("{idle_key} must be from 5 to 3600")));
        }
        let avatar_port = match config.get("avatar_port").and_then(Value::as_u64) {
            None => 0,
            Some(p) => u16::try_from(p).map_err(|_| invalid_config("AVATAR_PORT_INVALID", "avatar_port must be from 0 to 65535"))?,
        };
        let live_instructions = checked_text(config, "live_instructions")?;
        let codex_instructions = checked_text(config, "codex_instructions")?;
        let reasoning_effort = checked_text(config, "codex_reasoning_effort")?;
        for key in [
            "grok_camera",
            "grok_local_tools",
            "grok_session_idle_seconds",
            "grok_speed",
            "grok_live_transcript",
            "grok_resumption",
            "grok_web_search",
            "grok_x_search",
        ] {
            editable::check(key, &config[key]).map_err(|e| invalid_config(e.reason, e.message))?;
        }
        let service_tier = text(config, "codex_service_tier");
        if let Some(tier) = &service_tier
            && !SERVICE_TIERS.contains(&tier.as_str())
        {
            return Err(invalid_config(
                "SERVICE_TIER_INVALID",
                format!("codex_service_tier {tier:?} is not one of {}", SERVICE_TIERS.join(", ")),
            ));
        }
        Ok(Self {
            name: text(config, "name").unwrap_or_else(|| "Droid".to_owned()),
            codex_path: path(config, "codex_path"),
            portos_path: path(config, "portos_path"),
            model: text(config, "model"),
            voice,
            voice_name,
            delegate_provider,
            grok_agent_model: checked_text(config, "grok_agent_model")?,
            grok_agent_instructions: checked_text(config, "grok_agent_instructions")?,
            grok_local_tools: config["grok_local_tools"].as_bool().unwrap_or(true),
            grok_camera: config["grok_camera"].as_bool().unwrap_or(false),
            grok_auth: checked_text(config, "grok_auth")?.unwrap_or_else(|| "api_key".into()),
            grok_voice: checked_text(config, "grok_voice")?,
            grok_model: checked_text(config, "grok_model")?,
            grok_instructions: checked_text(config, "grok_instructions")?,
            grok_reasoning_effort: checked_text(config, "grok_reasoning_effort")?
                .or_else(|| portos_voice::grok::Config::default().reasoning_effort),
            grok_speed: config["grok_speed"].as_f64().unwrap_or(1.0),
            grok_live_transcript: config["grok_live_transcript"].as_bool().unwrap_or(true),
            grok_resumption: config["grok_resumption"].as_bool().unwrap_or(true),
            grok_web_search: config["grok_web_search"].as_bool().unwrap_or(true),
            grok_x_search: config["grok_x_search"].as_bool().unwrap_or(true),
            wake_engine,
            wake_model,
            wake_threshold,
            wake_wav: path(config, "wake_wav"),
            call_wav: path(config, "call_wav"),
            microphone_device: text(config, "microphone_device"),
            avatar,
            avatar_port,
            vrm: path(config, "vrm"),
            character: path(config, "character"),
            session_idle: Duration::from_secs(idle),
            unattended: config.get("unattended").and_then(Value::as_bool).unwrap_or(true),
            camera: config.get("camera").and_then(Value::as_bool).unwrap_or(false),
            sounds: config.get("sounds").and_then(Value::as_bool).unwrap_or(true),
            live_instructions,
            codex_instructions,
            reasoning_effort,
            service_tier,
            direct_speech: config.get("direct_speech").and_then(Value::as_bool).unwrap_or(false),
            direct_screen: config.get("direct_screen").and_then(Value::as_bool).unwrap_or(false),
            hang_up_when_quiet: voice == Voice::Grok || config.get("hang_up_when_quiet").and_then(Value::as_bool).unwrap_or(false),
        })
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used)]
    use super::*;

    fn reason(e: &RpcError) -> Value {
        e.data.as_ref().and_then(|d| d.get("reason")).cloned().unwrap_or(Value::Null)
    }

    #[test]
    fn settings_defaults() {
        let s = Settings::from_config(&json!({"wake_model": "computer.wake.json"})).unwrap();
        assert_eq!(s.name, "Droid");
        assert_eq!(s.voice, Voice::Live);
        assert!(s.grok_live_transcript && s.grok_resumption && s.grok_web_search && s.grok_x_search);
        assert_eq!(s.grok_auth, "api_key");
        assert_eq!(s.grok_reasoning_effort.as_deref(), Some("none"));
        assert!((s.grok_speed - 1.0).abs() < f64::EPSILON);
        assert_eq!(s.wake_engine, WakeEngine::Template);
        assert_eq!(s.avatar, AvatarMode::Window);
        assert_eq!(s.session_idle, Duration::from_secs(30));
        assert!(s.unattended);
        assert!(!s.camera);
        assert!(s.sounds);
        assert!(!Settings::from_config(&json!({"wake_engine": "off", "sounds": false})).unwrap().sounds);
        assert_eq!(s.voice_name, None, "GPT-Live's account voice");
        let named = Settings::from_config(&json!({"wake_engine": "off", "voice_name": "juniper"})).unwrap();
        assert_eq!(named.voice_name.as_deref(), Some("juniper"));
        let live = Settings::from_config(&json!({"wake_engine": "off", "camera": true})).unwrap();
        assert!(live.sees() && !live.stills(), "GPT-Live sees through the tool only");
        let realtime = Settings::from_config(&json!({"wake_engine": "off", "camera": true, "voice": "realtime"})).unwrap();
        assert!(realtime.sees() && realtime.stills());
        assert!(!Settings::from_config(&json!({"wake_engine": "off", "voice": "realtime"})).unwrap().sees());
        let mute = Settings::from_config(&json!({"wake_engine": "off", "camera": true, "voice": "off"})).unwrap();
        assert!(!mute.sees() && !mute.stills(), "no call, no camera");
        assert!((s.wake_threshold - 0.5).abs() < f32::EPSILON);
        assert_eq!((s.live_instructions, s.codex_instructions, s.reasoning_effort), (None, None, None));
    }

    #[test]
    fn grok_has_its_own_voice_and_never_opens_the_codex_camera() {
        let config = json!({
            "wake_engine": "off", "voice": "grok", "camera": true, "direct_speech": true,
            "voice_name": "juniper", "model": "gpt-test", "live_instructions": "GPT Live only.",
            "grok_voice": "ara", "grok_model": "grok-voice-latest", "grok_instructions": "Speak softly.\n",
            "grok_reasoning_effort": "high", "grok_auth": "account",
            "grok_speed": 1.2, "grok_web_search": false, "grok_x_search": false, "grok_resumption": false, "grok_live_transcript": false,
        });
        let s = Settings::from_config(&config).unwrap();
        assert_eq!(s.voice, Voice::Grok);
        assert_eq!(s.grok_auth, "account");
        assert!(!s.voice.codex_call() && !s.sees() && !s.stills() && !s.direct());
        assert!(s.hang_up_when_quiet);
        assert_eq!(s.session_idle, Duration::from_secs(20));
        assert_eq!(s.grok_voice.as_deref(), Some("ara"));
        assert_eq!(s.grok_model.as_deref(), Some("grok-voice-latest"));
        assert_eq!(s.grok_instructions.as_deref(), Some("Speak softly."));
        assert_eq!(s.grok_reasoning_effort.as_deref(), Some("high"));
        assert!((s.grok_speed - 1.2).abs() < f64::EPSILON);
        assert!(!s.grok_live_transcript && !s.grok_resumption && !s.grok_web_search && !s.grok_x_search);
        assert_eq!(s.voice_name.as_deref(), Some("juniper"));
        assert_eq!(s.model.as_deref(), Some("gpt-test"));
        assert_eq!(s.live_instructions.as_deref(), Some("GPT Live only."));
    }

    #[test]
    fn wifedive_is_a_voice_without_a_codex_call() {
        let s = Settings::from_config(&json!({"wake_engine": "off", "voice": "wifedive", "camera": true})).unwrap();
        assert_eq!(s.voice, Voice::Wifedive);
        assert!(!s.voice.codex_call(), "the page makes no call of its own");
        assert!(!s.sees() && !s.stills(), "no codex call, no camera");
        assert!(Voice::Live.codex_call() && Voice::Realtime.codex_call() && !Voice::Off.codex_call());
        // The internal name is not a voice: only the user-facing one is.
        let e = Settings::from_config(&json!({"wake_engine": "off", "voice": "skydive"})).unwrap_err();
        assert_eq!(reason(&e), json!("VOICE_INVALID"));
        assert!(e.message.contains("wifedive"), "{}", e.message);
    }

    #[test]
    fn instructions_and_effort() {
        let config = json!({
            "wake_engine": "off",
            "live_instructions": "You are a pirate. End every answer with ahoy.\n",
            "codex_instructions": "  ",
            "codex_reasoning_effort": "high",
        });
        let s = Settings::from_config(&config).unwrap();
        assert_eq!(s.live_instructions.as_deref(), Some("You are a pirate. End every answer with ahoy."));
        assert_eq!(s.codex_instructions, None, "blank is not set");
        assert_eq!(s.reasoning_effort.as_deref(), Some("high"));
        let long = "a".repeat(editable::LIVE_INSTRUCTIONS_MAX + 1);
        let e = Settings::from_config(&json!({"wake_engine": "off", "live_instructions": long})).unwrap_err();
        assert_eq!((e.code, reason(&e)), (error_codes::INVALID_CONFIG, json!("LIVE_INSTRUCTIONS_TOO_LONG")));
    }

    #[test]
    fn a_refused_setting_is_invalid_params_with_its_key() {
        let e = invalid_setting(editable::parse("codex_reasoning_effort", "extreme").unwrap_err());
        assert_eq!(e.code, error_codes::INVALID_PARAMS);
        let data = e.data.unwrap();
        assert_eq!(
            (&data["type"], &data["reason"], &data["key"]),
            (&json!("INVALID_PARAMS"), &json!("REASONING_EFFORT_INVALID"), &json!("codex_reasoning_effort"))
        );
    }

    #[test]
    fn template_needs_model() {
        let e = Settings::from_config(&json!({})).unwrap_err();
        assert_eq!(e.code, error_codes::INVALID_CONFIG);
        assert_eq!(reason(&e), json!("WAKE_MODEL_REQUIRED"));
        assert!(Settings::from_config(&json!({"wake_engine": "off"})).is_ok());
    }

    #[test]
    fn bad_values_are_typed() {
        for (config, why) in [
            (json!({"wake_engine": "off", "voice": "loud"}), "VOICE_INVALID"),
            (json!({"wake_engine": "off", "voice_name": "Juniper; rm"}), "VOICE_NAME_INVALID"),
            (json!({"wake_engine": "off", "grok_voice": "juniper"}), "GROK_VOICE_INVALID"),
            (json!({"wake_engine": "off", "grok_auth": "env"}), "GROK_AUTH_INVALID"),
            (json!({"wake_engine": "off", "grok_speed": 1.7}), "GROK_SPEED_INVALID"),
            (json!({"wake_engine": "off", "grok_x_search": "true"}), "SETTING_TYPE_INVALID"),
            (json!({"wake_engine": "off", "grok_model": "gpt-test"}), "GROK_MODEL_INVALID"),
            (json!({"wake_engine": "off", "grok_reasoning_effort": "low"}), "GROK_REASONING_EFFORT_INVALID"),
            (json!({"wake_engine": "off", "grok_instructions": "é".repeat(4001)}), "GROK_INSTRUCTIONS_TOO_LONG"),
            (json!({"wake_engine": "off", "grok_model": 1}), "SETTING_TYPE_INVALID"),
            (json!({"wake_engine": "nope"}), "WAKE_ENGINE_INVALID"),
            (json!({"wake_engine": "off", "avatar": "huge"}), "AVATAR_INVALID"),
            (json!({"wake_engine": "off", "session_idle_seconds": 1}), "SESSION_IDLE_INVALID"),
            (json!({"wake_engine": "off", "wake_threshold": 2.0}), "WAKE_THRESHOLD_INVALID"),
            (json!({"wake_engine": "off", "codex_reasoning_effort": "extreme"}), "REASONING_EFFORT_INVALID"),
            (json!({"wake_engine": "off", "codex_instructions": "a".repeat(8001)}), "CODEX_INSTRUCTIONS_TOO_LONG"),
        ] {
            assert_eq!(reason(&Settings::from_config(&config).unwrap_err()), json!(why));
        }
    }
}
