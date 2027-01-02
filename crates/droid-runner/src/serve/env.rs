//! What a run is told when its container starts: everything, in environment variables, and nothing
//! later. No value of a secret one is ever printed.

use std::net::IpAddr;
use std::path::PathBuf;
use std::time::Duration;

use droid_model::Effort;
use portos_cloud::Endpoints;
use portos_voice::grok;
use serde::Deserialize;
use time::OffsetDateTime;

use crate::relay::{RelayConfig, TurnCredentials, resolve};
use crate::serve::folder::last_part;
use crate::serve::instructions::Replaced;
use crate::serve::time::parse;

/// Why the environment cannot be used. Names the variable, never its value.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("{variable} {problem}")]
pub struct EnvError {
    pub variable: &'static str,
    pub problem: String,
}

fn wrong(variable: &'static str, problem: impl Into<String>) -> EnvError {
    EnvError { variable, problem: problem.into() }
}

/// The runtime whose calls Port OS places.
pub const GPT_LIVE: &str = portos_inference::runtime::GPT_LIVE.id;
/// An audio-only session authenticated by the runner.
pub const GROK_VOICE: &str = portos_inference::runtime::GROK_VOICE.id;
/// One visit with voice, on-demand camera images and bounded controls.
pub const GROK_AGENT: &str = portos_inference::runtime::GROK_AGENT.id;

#[derive(Clone)]
pub struct GrokSettings {
    pub(super) auth: GrokAuth,
    pub(super) config: grok::Config,
    pub(super) agent: Option<String>,
}

#[derive(Clone)]
pub(super) enum GrokAuth {
    ApiKey(String),
    Account(PathBuf),
}

impl GrokAuth {
    fn read(get: impl Fn(&str) -> Option<String>) -> Result<Self, EnvError> {
        let key = get("XAI_API_KEY").filter(|v| !v.trim().is_empty());
        let dir = get("GROK_ACCOUNT_DIR").filter(|v| !v.trim().is_empty());
        match get("GROK_AUTH").as_deref().map(str::trim) {
            None | Some("" | "api_key") => {
                if dir.is_some() {
                    return Err(wrong("GROK_ACCOUNT_DIR", "requires GROK_AUTH=account"));
                }
                key.map(Self::ApiKey).ok_or_else(|| wrong("XAI_API_KEY", "is not set"))
            }
            Some("account") => {
                if key.is_some() {
                    return Err(wrong("XAI_API_KEY", "must be unset with GROK_AUTH=account"));
                }
                let private = PathBuf::from(dir.ok_or_else(|| wrong("GROK_ACCOUNT_DIR", "is not set"))?);
                if !private.is_absolute() || !grok::profile::account_set(&private) {
                    return Err(wrong("GROK_ACCOUNT_DIR", "must be an absolute path to a signed-in Grok profile"));
                }
                Ok(Self::Account(private))
            }
            _ => Err(wrong("GROK_AUTH", "must be api_key or account")),
        }
    }
}

fn switch(value: Option<String>, variable: &'static str, default: bool) -> Result<bool, EnvError> {
    match value.as_deref().map(str::trim) {
        None | Some("") => Ok(default),
        Some("on") => Ok(true),
        Some("off") => Ok(false),
        Some(_) => Err(wrong(variable, "must be on or off")),
    }
}

impl GrokSettings {
    fn read(get: impl Fn(&str) -> Option<String>, with_agent: bool) -> Result<Self, EnvError> {
        let choice = |name, valid: fn(&str) -> bool, default: &str| {
            let value = get(name).map(|s| s.trim().to_owned()).filter(|s| !s.is_empty()).unwrap_or_else(|| default.to_owned());
            if valid(&value) { Ok(value) } else { Err(wrong(name, "is not a supported Grok option")) }
        };
        let auth = GrokAuth::read(&get)?;
        let speed = get("GROK_SPEED")
            .filter(|s| !s.trim().is_empty())
            .map_or(Some(1.0), |s| s.trim().parse::<f64>().ok())
            .filter(|v| (0.7..=1.5).contains(v))
            .ok_or_else(|| wrong("GROK_SPEED", "must be between 0.7 and 1.5"))?;
        let config = grok::Config {
            model: Some(choice("GROK_MODEL", |v| grok::MODELS.contains(&v), grok::DEFAULT_MODEL)?),
            voice: Some(choice("GROK_VOICE", grok::valid_voice, grok::DEFAULT_VOICE)?),
            reasoning_effort: Some(choice("GROK_REASONING_EFFORT", |v| matches!(v, "none" | "high"), "none")?),
            speed,
            // Each visit is one call. Search may send visitor details out of the conversation.
            resumption: false,
            web_search: switch(get("GROK_WEB_SEARCH"), "GROK_WEB_SEARCH", false)?,
            x_search: switch(get("GROK_X_SEARCH"), "GROK_X_SEARCH", false)?,
            live_transcript: switch(get("GROK_LIVE_TRANSCRIPT"), "GROK_LIVE_TRANSCRIPT", true)?,
            ..grok::Config::default()
        };
        let agent = with_agent.then(|| choice("GROK_AGENT_MODEL", grok::agent::valid_model, grok::agent::DEFAULT_MODEL)).transpose()?;
        Ok(Self { auth, config, agent })
    }
}

/// `RUN_CONFIG`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawConfig {
    #[serde(default)]
    name: String,
    #[serde(default)]
    standing_instructions: Option<String>,
    session_expires_at: String,
    #[serde(default)]
    ask_for_name: bool,
    #[serde(default)]
    camera_instructions: Option<String>,
    #[serde(default)]
    vacuum_instructions: Option<String>,
    #[serde(default)]
    behavior_instructions: Option<String>,
    #[serde(default)]
    effort: Option<String>,
    #[serde(default)]
    apps: Option<Vec<String>>,
    #[serde(default)]
    started_by_flow: bool,
    #[serde(default)]
    input: Option<serde_json::Value>,
    #[serde(default)]
    max_seconds: Option<u64>,
    #[serde(default)]
    greeting: Option<String>,
    #[serde(flatten)]
    voice: VoicePermissions,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "camelCase")]
struct VoicePermissions {
    #[serde(default)]
    allow_movement: bool,
    #[serde(default)]
    allow_talkback: bool,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct RawRelay {
    ice_servers: Vec<RawServer>,
}

#[derive(Deserialize)]
struct RawServer {
    urls: Urls,
    #[serde(default)]
    username: String,
    #[serde(default)]
    credential: String,
}

/// WebRTC allows one address or a list.
#[derive(Deserialize)]
#[serde(untagged)]
enum Urls {
    One(String),
    Many(Vec<String>),
}

/// A run's settings and keys.
#[derive(Clone)]
#[allow(clippy::struct_excessive_bools, reason = "independent facts about one run, not one state")]
pub struct RunEnv {
    pub run_id: String,
    pub run_number: u64,
    /// The session's ID. Its folder is named after the last part.
    pub session: String,
    pub endpoint_id: String,
    /// When the first of the run's keys runs out.
    pub run_expires_at: OffsetDateTime,
    pub session_expires_at: OffsetDateTime,
    /// The agent's name; empty when it has none of its own.
    pub name: String,
    pub standing_instructions: String,
    /// What the owner put in place of the built-in instructions.
    pub replaced: Replaced,
    /// How hard the model thinks before each step; `None` for the default.
    pub effort: Option<Effort>,
    /// The names of the apps that are on, as they were sent; `None` from a Port OS that cannot turn any off.
    pub apps: Option<Vec<String>>,
    /// A flow started the session, and nobody steers it. Otherwise a person did.
    pub started_by_flow: bool,
    /// The message that caused the session, as JSON on one line: information for the agent.
    pub input: Option<String>,
    /// How long the agent may work.
    pub max_time: Option<Duration>,
    /// What an agent that talks says first.
    pub greeting: Option<String>,
    /// The agent has no name of its own yet.
    pub ask_for_name: bool,
    pub api_url: String,
    pub model_runtime: String,
    pub model_url: String,
    pub folder: PathBuf,
    pub portos_token: String,
    pub report_token: String,
    pub chatgpt_token: String,
    pub chatgpt_account: String,
    pub grok: Option<GrokSettings>,
    /// Owner permission for this Grok agent visit to move the selected device.
    pub allow_movement: bool,
    /// Also play on the negotiated RTC speaker of a fixed camera.
    pub allow_talkback: bool,
    pub relay: Option<RelayConfig>,
    /// Where the droid's voice is ([`super::pocket`]). Without one it is silent.
    pub voice_folder: Option<PathBuf>,
    /// Where the builder of the agent's own apps is ([`super::builder`]): the program `codex-app-server`, and in `root`
    /// what its commands find. Without one none are built.
    pub builder_folder: Option<PathBuf>,
    /// Whether the model hears the device's microphone, as it does unless that is turned off.
    pub microphone: bool,
    /// Whether what the model sees and hears is kept in the agent's folder, as it is unless that is
    /// turned off.
    pub recording: bool,
    /// A test: the addresses are on this machine and the keys are made up. Media goes from this one
    /// of the machine's addresses.
    pub loopback: Option<IpAddr>,
}

impl std::fmt::Debug for RunEnv {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("RunEnv")
            .field("run_number", &self.run_number)
            .field("model_runtime", &self.model_runtime)
            .field("relay", &self.relay.is_some())
            .field("loopback", &self.loopback)
            .finish_non_exhaustive()
    }
}

/// Whether an address is plain HTTP on this machine.
fn is_loopback(url: &str) -> bool {
    url.starts_with("http://") && Endpoints::new(url, url).is_ok()
}

impl RunEnv {
    /// Reads the variables `get` gives. `loopback` (a test) takes plain-HTTP addresses on this
    /// machine, and those only; without it every address must be HTTPS.
    ///
    /// # Errors
    /// A variable is missing or cannot be used.
    pub fn read(get: impl Fn(&str) -> Option<String>, loopback: Option<IpAddr>) -> Result<RunEnv, EnvError> {
        let need = |variable: &'static str| get(variable).filter(|v| !v.trim().is_empty()).ok_or_else(|| wrong(variable, "is not set"));
        let time = |variable: &'static str, text: &str| parse(text).ok_or_else(|| wrong(variable, "holds a time that is not RFC 3339"));
        let address = |variable: &'static str| {
            let url = need(variable)?;
            let fine = if loopback.is_some() { is_loopback(&url) } else { url.starts_with("https://") };
            match (fine, loopback.is_some()) {
                (true, _) => Ok(url),
                (false, true) => Err(wrong(variable, "must be plain HTTP on this machine in a loopback test")),
                (false, false) => Err(wrong(variable, "must be an https address")),
            }
        };
        let on = |variable: &'static str| switch(get(variable), variable, true);
        let config: RawConfig =
            serde_json::from_str(&need("RUN_CONFIG")?).map_err(|e| wrong("RUN_CONFIG", format!("is not readable ({:?})", e.classify())))?;
        let effort = match config.effort.as_deref().filter(|name| !name.is_empty()) {
            None => None,
            // The service refuses calls with the lowest one.
            Some(name) => Some(
                Effort::named(&name.to_ascii_lowercase())
                    .filter(|e| *e != Effort::Minimal)
                    .ok_or_else(|| wrong("RUN_CONFIG", "names an effort that is not LOW, MEDIUM, HIGH or XHIGH"))?,
            ),
        };
        let written = |text: Option<String>| text.map(|t| t.trim().to_owned()).filter(|t| !t.is_empty());
        let session = need("SESSION_ID")?;
        if !file_name(last_part(&session)) {
            return Err(wrong("SESSION_ID", "does not end in an ID"));
        }
        let endpoint_id = need("ENDPOINT_ID")?;
        if !file_name(last_part(&endpoint_id)) {
            return Err(wrong("ENDPOINT_ID", "does not end in an ID"));
        }
        let model_runtime = need("MODEL_RUNTIME")?;
        if !file_name(&model_runtime) {
            return Err(wrong("MODEL_RUNTIME", "is not a model's name"));
        }
        let talks = matches!(model_runtime.as_str(), GPT_LIVE | GROK_VOICE | GROK_AGENT);
        let sign_in = |variable| if talks { Ok(String::new()) } else { need(variable) };
        let grok = if matches!(model_runtime.as_str(), GROK_VOICE | GROK_AGENT) {
            if loopback.is_some() {
                return Err(wrong("MODEL_RUNTIME", "would contact an external voice service in a loopback test"));
            }
            Some(GrokSettings::read(&get, model_runtime == GROK_AGENT)?)
        } else {
            None
        };
        Ok(RunEnv {
            run_id: need("RUN_ID")?,
            run_number: need("RUN_NUMBER")?.parse().map_err(|_| wrong("RUN_NUMBER", "is not a number"))?,
            session,
            endpoint_id,
            run_expires_at: time("RUN_EXPIRES_AT", &need("RUN_EXPIRES_AT")?)?,
            session_expires_at: time("RUN_CONFIG", &config.session_expires_at)?,
            name: config.name.trim().to_owned(),
            standing_instructions: config.standing_instructions.unwrap_or_default(),
            replaced: Replaced {
                camera: written(config.camera_instructions),
                vacuum: written(config.vacuum_instructions),
                behavior: written(config.behavior_instructions),
            },
            effort,
            apps: config.apps,
            started_by_flow: config.started_by_flow,
            input: config.input.and_then(one_line),
            max_time: config.max_seconds.map(Duration::from_secs),
            greeting: written(config.greeting),
            ask_for_name: config.ask_for_name,
            api_url: address("PORTOS_API_URL")?,
            model_url: if talks { String::new() } else { address("MODEL_URL")? },
            allow_movement: model_runtime == GROK_AGENT && config.voice.allow_movement,
            allow_talkback: model_runtime == GROK_AGENT || model_runtime == GROK_VOICE && config.voice.allow_talkback,
            model_runtime,
            folder: need("AGENT_FOLDER")?.into(),
            portos_token: need("PORTOS_TOKEN")?,
            report_token: need("PORTOS_REPORT_TOKEN")?,
            chatgpt_token: sign_in("CHATGPT_ACCESS_TOKEN")?,
            chatgpt_account: sign_in("CHATGPT_ACCOUNT_ID")?,
            grok,
            // The service omits the variable when there is no viewer relay.
            relay: get("RELAY_CREDENTIALS").as_deref().map(relay).transpose()?.flatten(),
            voice_folder: get("VOICE_FOLDER").filter(|v| !matches!(v.trim(), "" | "off")).map(PathBuf::from),
            builder_folder: get("BUILDER_FOLDER").filter(|v| !matches!(v.trim(), "" | "off")).map(PathBuf::from),
            microphone: on("MICROPHONE")?,
            // What a visitor says and does is not kept.
            recording: on("RECORDING")? && !talks,
            loopback,
        })
    }

    /// A direct voice visit cannot renew its access in another container.
    /// Its relay or device credential can expire before the requested end.
    #[must_use]
    pub(super) fn visit_deadline(&self) -> OffsetDateTime {
        if matches!(self.model_runtime.as_str(), GROK_AGENT | GROK_VOICE) {
            self.session_expires_at.min(self.run_expires_at)
        } else {
            self.session_expires_at
        }
    }

    /// The values that must never be written to a log.
    #[must_use]
    pub fn secrets(&self) -> Vec<&str> {
        let mut all = vec![
            self.portos_token.as_str(),
            self.report_token.as_str(),
            self.chatgpt_token.as_str(),
            self.chatgpt_account.as_str(),
            self.endpoint_id.as_str(),
            self.run_id.as_str(),
        ];
        if let Some(relay) = &self.relay {
            all.extend([relay.credentials.username.as_str(), relay.credentials.password.as_str()]);
        }
        if let Some(settings) = &self.grok {
            match &settings.auth {
                GrokAuth::ApiKey(key) => all.push(key),
                GrokAuth::Account(private) => all.extend(private.to_str()),
            }
        }
        // One that this run was not given.
        all.retain(|secret| !secret.is_empty());
        all
    }
}

/// The session's input, which is sent as JSON text, without the line breaks that text may have. What is not JSON
/// becomes a JSON string.
fn one_line(input: serde_json::Value) -> Option<String> {
    match input {
        serde_json::Value::Null => None,
        serde_json::Value::String(text) if text.trim().is_empty() => None,
        serde_json::Value::String(text) => Some(serde_json::from_str(&text).unwrap_or(serde_json::Value::String(text)).to_string()),
        sent_as_it_is => Some(sent_as_it_is.to_string()),
    }
}

/// Whether `name` can be one part of a path in the agent's folder.
fn file_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 100 && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

/// The first server in the relay's list that can be used, preferring one over TCP: the network the
/// container is on may carry nothing else. `None` when the list has no relay, or its name does not
/// resolve now: the run goes on, and nobody can watch it.
fn relay(text: &str) -> Result<Option<RelayConfig>, EnvError> {
    let raw: RawRelay =
        serde_json::from_str(text).map_err(|e| wrong("RELAY_CREDENTIALS", format!("is not readable ({:?})", e.classify())))?;
    let mut found: Vec<(String, TurnCredentials)> = Vec::new();
    for server in raw.ice_servers {
        let urls = match server.urls {
            Urls::One(url) => vec![url],
            Urls::Many(urls) => urls,
        };
        let credentials = TurnCredentials { username: server.username, password: server.credential };
        found.extend(urls.into_iter().filter(|u| u.starts_with("turn:")).map(|u| (u, credentials.clone())));
    }
    found.sort_by_key(|(url, _)| !url.ends_with("transport=tcp"));
    for (url, credentials) in found {
        match resolve(&url) {
            Ok((server, transport)) => return Ok(Some(RelayConfig { server, transport, credentials })),
            Err(e) => tracing::warn!(error = %e, "a relay cannot be used"),
        }
    }
    Ok(None)
}

#[cfg(test)]
mod tests {
    use std::collections::HashMap;
    use std::net::Ipv4Addr;

    use super::*;
    use crate::relay::RelayTransport;

    fn variables() -> HashMap<&'static str, String> {
        let relay = r#"{"iceServers":[{"urls":"stun:127.0.0.1:3478"},{"urls":["turn:127.0.0.1:3478","turn:127.0.0.1:443?transport=tcp"],"username":"SECRETuser","credential":"SECRETpass"}],"expiresAt":"2026-12-25T06:05:00Z"}"#;
        HashMap::from([
            ("RUN_ID", "run-31".to_owned()),
            ("RUN_NUMBER", "31".into()),
            ("SESSION_ID", "port1/principals/p/agent-sessions/4f0d".into()),
            ("AGENT_ID", "port1/principals/p/agents/91c2".into()),
            ("ENDPOINT_ID", "port1/principals/p/endpoints/SECRETendpoint".into()),
            ("RUN_EXPIRES_AT", "2026-12-25T06:05:00Z".into()),
            ("PORTOS_API_URL", "https://api.example.test".into()),
            ("MODEL_RUNTIME", "SKYDIVE".into()),
            ("MODEL_URL", "https://model.example.test/call".into()),
            ("RUN_CONFIG", r#"{"standingInstructions":"Be kind.","sessionExpiresAt":"2026-12-25T18:05:00Z","askForName":true}"#.into()),
            ("AGENT_FOLDER", "/agents/91c2".into()),
            ("PORTOS_TOKEN", "SECRETtoken".into()),
            ("PORTOS_REPORT_TOKEN", "SECRETreport".into()),
            ("CHATGPT_ACCESS_TOKEN", "SECRETchatgpt".into()),
            ("CHATGPT_ACCOUNT_ID", "SECRETaccount".into()),
            ("RELAY_CREDENTIALS", relay.into()),
        ])
    }

    fn read(vars: &HashMap<&'static str, String>, loopback: bool) -> Result<RunEnv, EnvError> {
        RunEnv::read(|k| vars.get(k).cloned(), loopback.then_some(Ipv4Addr::LOCALHOST.into()))
    }

    #[test]
    fn a_whole_environment_is_read_and_shows_no_secret() {
        let env = read(&variables(), false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((env.run_number, env.session.as_str(), env.ask_for_name), (31, "port1/principals/p/agent-sessions/4f0d", true));
        assert_eq!((env.name.as_str(), env.standing_instructions.as_str()), ("", "Be kind."));
        assert_eq!(env.replaced, Replaced::default(), "the built-in ones, unless the owner replaced them");
        assert_eq!((env.effort, &env.apps), (None, &None));
        assert_eq!(env.session_expires_at - env.run_expires_at, time::Duration::hours(12));
        let relay = env.relay.clone().unwrap_or_else(|| unreachable!("a relay"));
        assert_eq!((relay.server.port(), relay.transport), (443, RelayTransport::Tcp), "TCP first");
        assert!(!format!("{env:?}").contains("SECRET"));
        assert_eq!(env.secrets().iter().filter(|s| s.contains("SECRET")).count(), 7);
    }

    #[test]
    fn the_owner_may_replace_the_instructions_and_the_effort() {
        let with = |more: &str| {
            let mut vars = variables();
            vars.insert("RUN_CONFIG", format!(r#"{{"sessionExpiresAt":"2026-12-25T18:05:00Z",{more}}}"#));
            read(&vars, false)
        };
        let env = with(r#""name":"Rover","cameraInstructions":" You are an owl. ","vacuumInstructions":"","behaviorInstructions":"Hoot.","effort":"LOW""#)
            .unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!(env.replaced, Replaced { camera: Some("You are an owl.".into()), vacuum: None, behavior: Some("Hoot.".into()) });
        assert_eq!((env.name.as_str(), env.effort), ("Rover", Some(Effort::Low)));
        let apps = |more| with(more).unwrap_or_else(|e| unreachable!("{e}")).apps;
        assert_eq!(
            (apps(r#""apps":null"#), apps(r#""apps":[]"#), apps(r#""apps":["MIDI"]"#)),
            (None, Some(vec![]), Some(vec!["MIDI".into()]))
        );
        for effort in ["MINIMAL", "TURBO"] {
            let error = with(&format!(r#""effort":"{effort}""#)).err().unwrap_or_else(|| unreachable!("{effort} was taken"));
            assert!(error.variable == "RUN_CONFIG" && !error.to_string().contains(effort), "{error}");
        }
    }

    #[test]
    fn a_run_knows_whether_a_flow_started_it_and_with_what() {
        let with = |more: &str| {
            let mut vars = variables();
            vars.insert("RUN_CONFIG", format!(r#"{{"sessionExpiresAt":"2026-12-25T18:05:00Z"{more}}}"#));
            let env = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
            (env.started_by_flow, env.input)
        };
        assert_eq!(with(""), (false, None), "a Port OS that does not say so");
        let sent = r#","startedByFlow":true,"input":"{\n \"body\": {\"value\": \"a\\nb\"}\n}","somethingNew":1"#;
        assert_eq!(with(sent), (true, Some(r#"{"body":{"value":"a\nb"}}"#.into())), "on one line");
        assert_eq!(with(r#","input":"not\nJSON""#).1.as_deref(), Some(r#""not\nJSON""#));
        assert_eq!(with(r#","input":" ""#).1, None);
    }

    #[test]
    fn a_run_whose_calls_port_os_places_has_no_sign_in_and_records_nothing() {
        let mut vars = variables();
        let config = r#"{"sessionExpiresAt":"2026-12-25T18:05:00Z","maxSeconds":180,"greeting":" Hi, an automated assistant. "}"#;
        vars.extend([("MODEL_RUNTIME", GPT_LIVE.to_owned()), ("RUN_CONFIG", config.into()), ("RECORDING", "on".into())]);
        for name in ["MODEL_URL", "CHATGPT_ACCESS_TOKEN", "CHATGPT_ACCOUNT_ID"] {
            vars.remove(name);
        }
        let env = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert_eq!((env.max_time, env.greeting.as_deref()), (Some(Duration::from_mins(3)), Some("Hi, an automated assistant.")));
        assert!(!env.recording && env.chatgpt_token.is_empty());
        vars.insert("MODEL_RUNTIME", "SKYDIVE".into());
        assert!(read(&vars, false).is_err(), "another one needs them");
    }

    #[test]
    fn grok_uses_only_its_own_credentials_and_voice_settings() {
        let mut vars = variables();
        for name in ["MODEL_URL", "CHATGPT_ACCESS_TOKEN", "CHATGPT_ACCOUNT_ID"] {
            vars.remove(name);
        }
        vars.extend([("MODEL_RUNTIME", GROK_VOICE.into()), ("RECORDING", "on".into())]);
        assert_eq!(read(&vars, false).unwrap_err().variable, "XAI_API_KEY");
        vars.insert("XAI_API_KEY", "SECRETvoice".into());
        let env = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(env.secrets().contains(&"SECRETvoice") && !format!("{env:?}").contains("SECRET"));
        assert!(!env.recording && env.model_url.is_empty() && env.chatgpt_token.is_empty() && env.chatgpt_account.is_empty());
        let selected = |env: RunEnv| env.grok.unwrap_or_else(|| unreachable!("no Grok config")).config;
        let config = selected(env);
        assert_eq!(config.model.as_deref(), Some(grok::DEFAULT_MODEL));
        assert_eq!(config.voice.as_deref(), Some(grok::DEFAULT_VOICE));
        assert!(config.live_transcript && !config.resumption && !config.web_search && !config.x_search);
        vars.extend([
            ("GROK_AUTH", "api_key".into()),
            ("GROK_VOICE", "ara".into()),
            ("GROK_MODEL", "grok-voice-3.0".into()),
            ("GROK_SPEED", "0.75".into()),
            ("GROK_WEB_SEARCH", "on".into()),
            ("GROK_REASONING_EFFORT", "high".into()),
            ("GROK_LIVE_TRANSCRIPT", "off".into()),
        ]);
        let config = selected(read(&vars, false).unwrap_or_else(|e| unreachable!("{e}")));
        assert_eq!(config.voice.as_deref(), Some("ara"));
        assert_eq!(config.model.as_deref(), Some("grok-voice-3.0"));
        assert_eq!(config.reasoning_effort.as_deref(), Some("high"));
        assert!(!config.live_transcript && config.web_search && !config.x_search);
        assert_eq!(config.speed.to_bits(), 0.75f64.to_bits());
        assert_eq!(read(&vars, true).unwrap_err().variable, "MODEL_RUNTIME");
        for variable in ["GROK_AUTH", "GROK_MODEL", "GROK_VOICE", "GROK_SPEED", "GROK_REASONING_EFFORT", "GROK_X_SEARCH"] {
            let mut bad = vars.clone();
            bad.insert(variable, "SECRET".into());
            let error = read(&bad, false).unwrap_err();
            assert!(error.variable == variable && !error.to_string().contains("SECRET"));
        }
    }

    #[test]
    fn only_the_explicit_agent_runtime_grants_device_tools() {
        let mut vars = variables();
        for name in ["MODEL_URL", "CHATGPT_ACCESS_TOKEN", "CHATGPT_ACCOUNT_ID"] {
            vars.remove(name);
        }
        vars.extend([("MODEL_RUNTIME", GROK_AGENT.into()), ("RECORDING", "on".into())]);
        assert_eq!(read(&vars, false).unwrap_err().variable, "XAI_API_KEY");
        vars.insert("XAI_API_KEY", "SECRETagent".into());
        let env = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(env.secrets().contains(&"SECRETagent") && !format!("{env:?}").contains("SECRET"));
        assert!(!env.recording && env.model_url.is_empty() && env.chatgpt_token.is_empty() && env.chatgpt_account.is_empty());
        assert!(!env.allow_movement && env.allow_talkback);
        assert_eq!(env.grok.and_then(|s| s.agent).as_deref(), Some(grok::agent::DEFAULT_MODEL));
        vars.insert("RUN_CONFIG", r#"{"sessionExpiresAt":"2026-12-25T18:05:00Z","allowMovement":true}"#.into());
        assert!(read(&vars, false).unwrap_or_else(|e| unreachable!("{e}")).allow_movement);
        assert_eq!(read(&vars, true).unwrap_err().variable, "MODEL_RUNTIME");
        vars.insert("GROK_AGENT_MODEL", "grok-4.7-test".into());
        let selected =
            |vars: &HashMap<&'static str, String>| read(vars, false).unwrap_or_else(|e| unreachable!("{e}")).grok.and_then(|s| s.agent);
        assert_eq!(selected(&vars).as_deref(), Some("grok-4.7-test"));
        vars.insert("GROK_AGENT_MODEL", "SECRET invalid".into());
        let error = read(&vars, false).unwrap_err();
        assert!(error.variable == "GROK_AGENT_MODEL" && !error.to_string().contains("SECRET"));
        vars.insert("MODEL_RUNTIME", GROK_VOICE.into());
        assert_eq!(selected(&vars), None);
        let audio = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(!audio.allow_movement && !audio.allow_talkback);
        vars.insert("RUN_CONFIG", r#"{"sessionExpiresAt":"2026-12-25T18:05:00Z","allowTalkback":true,"allowMovement":true}"#.into());
        let audio = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(audio.allow_talkback && !audio.allow_movement);
    }

    #[test]
    fn a_grok_account_requires_an_explicit_profile_and_never_falls_back_to_a_key() {
        let mut vars = variables();
        vars.extend([("MODEL_RUNTIME", GROK_VOICE.into()), ("GROK_AUTH", "account".into())]);
        assert_eq!(read(&vars, false).unwrap_err().variable, "GROK_ACCOUNT_DIR");
        let root = tempfile::tempdir().unwrap_or_else(|e| unreachable!("{e}"));
        let private = root.path().join("SECRETprofile");
        let path = private.to_str().unwrap_or_else(|| unreachable!("profile path"));
        vars.insert("GROK_ACCOUNT_DIR", path.into());
        let missing = read(&vars, false).unwrap_err();
        assert!(missing.variable == "GROK_ACCOUNT_DIR" && !missing.to_string().contains("SECRET"));
        let grant = grok::account::Account {
            id: "test".into(),
            client_id: "test-client".into(),
            access_token: "SECRETaccess".into(),
            refresh_token: "SECRETrefresh".into(),
            expires_at: u64::MAX,
        };
        grok::profile::save(&private, &grant).unwrap_or_else(|e| unreachable!("{e}"));
        let env = read(&vars, false).unwrap_or_else(|e| unreachable!("{e}"));
        assert!(env.secrets().contains(&path) && !format!("{env:?}").contains("SECRET"));
        assert!(matches!(env.grok.map(|s| s.auth), Some(GrokAuth::Account(dir)) if dir == private));
        vars.insert("XAI_API_KEY", "SECRETkey".into());
        let conflict = read(&vars, false).unwrap_err();
        assert!(conflict.variable == "XAI_API_KEY" && !conflict.to_string().contains("SECRET"));
        vars.remove("GROK_AUTH");
        assert_eq!(read(&vars, false).unwrap_err().variable, "GROK_ACCOUNT_DIR");
        vars.remove("XAI_API_KEY");
        assert_eq!(read(&vars, false).unwrap_err().variable, "GROK_ACCOUNT_DIR");
    }

    #[test]
    fn what_is_missing_or_wrong_is_named_without_its_value() {
        for name in variables().into_keys().filter(|k| *k != "AGENT_ID") {
            for value in ["", "SECRET://"] {
                let mut vars = variables();
                vars.insert(name, value.into());
                match read(&vars, false) {
                    Err(e) => assert!(e.variable == name && !e.to_string().contains("SECRET"), "{e}"),
                    // Any text can be an ID, a token or a folder.
                    Ok(_) => assert!(!value.is_empty(), "{name} may not be empty"),
                }
            }
        }
    }

    #[test]
    fn plain_http_is_for_a_loopback_test_and_nothing_else_is_then() {
        let with = |url: &str| {
            let mut vars = variables();
            vars.insert("PORTOS_API_URL", url.into());
            vars.insert("MODEL_URL", url.into());
            vars
        };
        assert!(read(&with("http://127.0.0.1:8080"), true).is_ok());
        assert!(read(&with("http://127.0.0.1:8080"), false).is_err());
        assert!(read(&with("http://10.0.0.2:8080"), true).is_err());
        assert!(read(&with("https://api.example.test"), true).is_err(), "a test never reaches the real service");
    }

    #[test]
    fn a_droid_without_a_voice_folder_or_with_it_off_is_silent() {
        let mut vars = variables();
        assert!(read(&vars, false).is_ok_and(|e| e.voice_folder.is_none()));
        for (value, folder) in [("", None), ("off", None), ("/opt/voice", Some(PathBuf::from("/opt/voice")))] {
            vars.insert("VOICE_FOLDER", value.into());
            assert!(read(&vars, false).is_ok_and(|e| e.voice_folder == folder), "{value:?}");
        }
    }

    #[test]
    fn the_microphone_and_the_recording_are_on_unless_they_are_turned_off() {
        type Get = fn(&RunEnv) -> bool;
        let both: [(&str, Get); 2] = [("MICROPHONE", |e| e.microphone), ("RECORDING", |e| e.recording)];
        for (variable, get) in both {
            let mut vars = variables();
            assert!(read(&vars, false).is_ok_and(|e| get(&e)));
            for (value, on) in [("", true), ("on", true), ("off", false)] {
                vars.insert(variable, value.into());
                assert!(read(&vars, false).is_ok_and(|e| get(&e) == on), "{variable} {value:?}");
            }
            vars.insert(variable, "of".into());
            assert!(read(&vars, false).is_err_and(|e| e.variable == variable), "a typo is not taken for on");
        }
    }

    #[test]
    fn no_relay_is_no_reason_to_stop() {
        let mut vars = variables();
        vars.insert("RELAY_CREDENTIALS", r#"{"iceServers":[]}"#.into());
        assert!(read(&vars, false).is_ok_and(|e| e.relay.is_none()));
        vars.remove("RELAY_CREDENTIALS");
        for name in ["MODEL_URL", "CHATGPT_ACCESS_TOKEN", "CHATGPT_ACCOUNT_ID"] {
            vars.remove(name);
        }
        vars.insert("XAI_API_KEY", "SECRETvoice".into());
        for runtime in [GROK_AGENT, GROK_VOICE] {
            vars.insert("MODEL_RUNTIME", runtime.into());
            assert!(read(&vars, false).is_ok_and(|e| e.relay.is_none() && e.grok.is_some()));
        }
    }
}
