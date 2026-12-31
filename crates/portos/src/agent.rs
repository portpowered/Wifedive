//! `portos agent`: set up the droid (the bundled `agent` plugin).

use std::path::{Path, PathBuf};

use portos_agent::doctor::{self, DoctorInput, PluginCheck};
use portos_agent::voices;
use portos_config::{Home, Trust, TrustState, read_plugin};
use serde_json::{Map, Value, json};

use crate::client::{Client, Need};
use crate::exit::{self, Failure};
use crate::output::Out;
use crate::{AgentCmd, AgentSettingsCmd};

mod computer;
mod usage;

/// The droid's instance ID.
pub const INSTANCE: &str = "agent";
const PLUGIN: &str = "agent";

pub async fn run(home: &Home, ne: bool, cmd: AgentCmd, out: Out) -> Result<(), Failure> {
    match cmd {
        AgentCmd::Usage => usage::run(home, out).await,
        AgentCmd::ComputerAccess { apps, off } => computer::run(home, ne, apps, off, out).await,
        AgentCmd::GrokAsk { task } => grok_ask(home, ne, task, out).await,
        AgentCmd::GrokLogin => grok_login(home, ne, out).await,
        AgentCmd::GrokLogout => {
            portos_voice::grok::profile::sign_out(&home.private_dir()).map_err(grok_error)?;
            if out.json {
                out.value(&json!({"signedOut":true}));
            } else {
                println!("Removed the Grok account from this profile.");
            }
            Ok(())
        }
        AgentCmd::Doctor { grok } => {
            let d = if grok {
                let selected = current_config(home)?.as_ref().map(choice).transpose()?;
                let account = selected.as_ref().map_or_else(
                    || portos_voice::grok::profile::client_id().is_some() || portos_voice::grok::profile::account_set(&home.private_dir()),
                    |s| s.grok_auth == "account",
                );
                let mut report = grok_doctor(home, account);
                if selected.is_none() {
                    report.instance = false;
                    report.ready = false;
                    report.advice.clear();
                    report.advice.push("Run `wifedive grok` or `portos agent setup --grok-default` to set up your droid.".into());
                }
                report
            } else {
                doctor_for(home)
            };
            print_doctor(&d, out);
            if d.ready { Ok(()) } else { Err(Failure::silent(exit::UNAVAILABLE)) }
        }
        AgentCmd::Setup { from, codex, copy_codex_auth, force, wifedive_default, grok_default } => {
            setup(
                home,
                ne,
                from,
                codex,
                SetupOptions {
                    copy_auth: copy_codex_auth,
                    force,
                    default_voice: if grok_default {
                        Some("grok")
                    } else if wifedive_default {
                        Some("wifedive")
                    } else {
                        None
                    },
                },
                out,
            )
            .await
        }
        AgentCmd::Avatar { path, trust } => avatar(home, ne, &path, trust, out).await,
        AgentCmd::WakeEnroll { wavs } => {
            let model = portos_agent::wake::template::enroll(&wavs)?;
            let dest = data_dir(home)?.join("wake.json");
            model.save(&dest).map_err(|e| Failure::new(exit::FAILURE, format!("cannot write {}: {e}", dest.display())))?;
            set_config(home, ne, &[("wake_engine", json!("template")), ("wake_model", json!(dest.display().to_string()))], out).await
        }
        AgentCmd::Settings { cmd: None | Some(AgentSettingsCmd::Show) } => {
            let config = current_config(home)?.ok_or_else(no_droid)?;
            if choice(&config)?.needs_codex() && voices::current(&home.instance_data_dir(INSTANCE)).stale() {
                refresh_voices(home).await;
            }
            print_settings(&settings_view(home, &config), out);
            Ok(())
        }
        AgentCmd::Settings { cmd: Some(AgentSettingsCmd::Set { pairs }) } => set_settings(home, ne, &pairs, out).await,
    }
}

fn grok_error(error: portos_voice::Error) -> portos_jsonrpc::RpcError {
    use portos_jsonrpc::error_codes;
    use portos_voice::Error;
    let code = match error {
        Error::CallActive => error_codes::CONFLICT,
        Error::AgentOutcomeUnknown => error_codes::OUTCOME_UNKNOWN,
        Error::InvalidInput => error_codes::INVALID_PARAMS,
        Error::Timeout => error_codes::TIMEOUT,
        _ => error_codes::UNAVAILABLE,
    };
    let rpc = portos_jsonrpc::RpcError::new(code, error.to_string()).with_data("reason", json!(error.reason()));
    if code == error_codes::INVALID_PARAMS { rpc.with_data("type", json!("INVALID_PARAMS")) } else { rpc }
}

async fn grok_ask(home: &Home, ne: bool, task: Option<String>, out: Out) -> Result<(), Failure> {
    use portos_plugin_host::SecretResolver;
    use portos_voice::{Error, MAX_TEXT_BYTES, grok::agent::Source};
    use std::io::Read as _;
    let config = current_config(home)?.ok_or_else(no_droid)?;
    let settings = portos_agent::settings::Settings::from_config(&Value::Object(config))?;
    let task = if let Some(task) = task {
        task
    } else {
        let mut text = String::new();
        std::io::stdin().take(MAX_TEXT_BYTES as u64 + 1).read_to_string(&mut text)?;
        text
    };
    if task.trim().is_empty() || task.len() > MAX_TEXT_BYTES {
        return Err(portos_jsonrpc::RpcError::new(
            portos_jsonrpc::error_codes::INVALID_PARAMS,
            "Give a nonempty task of at most 65536 bytes.",
        )
        .with_data("type", json!("INVALID_PARAMS"))
        .with_data("reason", json!("GROK_TASK_INVALID"))
        .into());
    }
    let source = if settings.grok_auth == "account" {
        Source::Account(home.private_dir())
    } else {
        Source::Key(
            portos_runtime::FileSecrets::new(home)
                .get(INSTANCE, portos_agent::settings::GROK_KEY)
                .map_err(|_| grok_error(Error::Credential))?,
        )
    };
    if ne && settings.grok_local_tools {
        Client::connect(home, true, Need::Nothing).await?.close().await;
    }
    let mut agent =
        portos_agent::delegate::Grok::new(source, &settings, std::env::current_exe()?, home.root().to_owned()).map_err(grok_error)?;
    if !ne {
        agent.allow_ephemeral();
    }
    let answer = tokio::select! {
        result = agent.task(task) => result,
        () = crate::serve::terminate_signal() => Err(Error::AgentOutcomeUnknown),
    };
    agent.close().await;
    let answer = answer.map_err(grok_error)?;
    if out.json {
        out.value(&json!({"answer":answer}));
    } else {
        println!("{answer}");
    }
    Ok(())
}

async fn grok_login(home: &Home, ne: bool, out: Out) -> Result<(), Failure> {
    use portos_voice::grok::{account, profile};
    let settings = choice(&current_config(home)?.ok_or_else(no_droid)?)?;
    let model = settings.grok_agent_model.as_deref().unwrap_or(portos_voice::grok::agent::DEFAULT_MODEL);
    let access = portos_voice::grok::Access::Both(model.to_owned());
    let client_id = profile::client_id().ok_or_else(|| {
        portos_jsonrpc::RpcError::new(
            portos_jsonrpc::error_codes::UNAVAILABLE,
            "This build has no xAI account client configured. Use an xAI API key or a build with account sign-in enabled.",
        )
        .with_data("reason", json!("GROK_ACCOUNT_UNAVAILABLE"))
    })?;
    let device = account::begin(client_id).await.map_err(grok_error)?;
    eprintln!("Open {} and enter {}. Do not share this code.", device.url, device.user_code);
    let grant = device.poll().await.map_err(grok_error)?;
    let (grant, _) = profile::verify_grant(grant, &access).await.map_err(grok_error)?;
    profile::save(&home.private_dir(), &grant).map_err(grok_error)?;
    set_settings(home, ne, &["voice=grok".into(), "grok_auth=account".into(), "delegate_provider=auto".into()], out).await
}

/// The longest `portos agent settings` waits for the droid to list Codex's
/// voices again: the settings window waits for it as it opens.
const VOICES_WITHIN: std::time::Duration = std::time::Duration::from_secs(4);

/// Asks the running droid (through the daemon, never a temporary runtime)
/// for Codex's voices again: it asks Codex and keeps them in its data
/// folder ([`voices::FILE`]). Without a daemon, a running droid or an answer
/// in time, the list already kept, or the built-in one, is shown.
async fn refresh_voices(home: &Home) {
    let ask = async {
        let client = Client::connect(home, true, Need::Nothing).await.ok()?;
        let params = json!({
            "target": format!("{INSTANCE}/{}", portos_agent::plugin::ROUTE_ID),
            "message": "assistant-session/list-voices",
            "timeoutMs": VOICES_WITHIN.as_millis(),
        });
        let r = client.call("message/dispatch", params).await;
        client.close().await;
        r.ok()
    };
    if tokio::time::timeout(VOICES_WITHIN + std::time::Duration::from_secs(1), ask).await.ok().flatten().is_none() {
        tracing::debug!("the droid did not list codex's voices; showing the ones kept");
    }
}

fn no_droid() -> Failure {
    Failure::new(exit::TARGET, "there is no droid yet; run `portos agent setup` first")
}

/// `portos agent settings`: the settings people change
/// ([`portos_agent::editable`]), each with its value (`null` when not set)
/// and default; what the window offers for them (the voices as the droid's
/// Codex lists them, [`voices`], or the built-in ones, with `voicesFrom`
/// saying which); and the `AGENTS.md` the droid's Codex gets before the
/// person's own instructions.
fn settings_view(home: &Home, config: &Map<String, Value>) -> Value {
    use portos_agent::editable::{self, SETTINGS};
    let settings: Map<String, Value> =
        SETTINGS.iter().map(|s| (s.key.to_owned(), config.get(s.key).cloned().unwrap_or(Value::Null))).collect();
    let defaults: Map<String, Value> = SETTINGS.iter().map(|s| (s.key.to_owned(), editable::default(s.key))).collect();
    let voice = config.get("voice").and_then(Value::as_str).unwrap_or("live");
    let (voice_list, voices_from) = voices::current(&home.instance_data_dir(INSTANCE)).view();
    let spec = portos_agent::codex::home::HomeSpec {
        portos: PathBuf::new(),
        portos_home: home.root().to_owned(),
        model: None,
        unattended: true,
        name: config.get("name").and_then(Value::as_str).filter(|n| !n.is_empty()).unwrap_or("Droid").to_owned(),
        // Only a Codex voice call needs Codex's camera and call tools.
        camera: config.get("camera") == Some(&Value::Bool(true)) && matches!(voice, "live" | "realtime"),
        voice: matches!(voice, "live" | "realtime"),
        effort: None,
        service_tier: None,
        direct: config.get("direct_speech") == Some(&Value::Bool(true)) && voice == "live",
        instructions: None,
    };
    json!({
        "settings": settings,
        "defaults": defaults,
        "limits": {
            "live_instructions": editable::LIVE_INSTRUCTIONS_MAX,
            "grok_instructions": editable::GROK_INSTRUCTIONS_MAX,
            "grok_agent_instructions": editable::GROK_INSTRUCTIONS_MAX,
            "grok_speed": [editable::GROK_SPEED_MIN, editable::GROK_SPEED_MAX],
            "codex_instructions": editable::CODEX_INSTRUCTIONS_MAX,
            "grok_session_idle_seconds": [editable::SESSION_IDLE_MIN, editable::SESSION_IDLE_MAX],
            "session_idle_seconds": [editable::SESSION_IDLE_MIN, editable::SESSION_IDLE_MAX],
        },
        "voice": voice,
        "voices": voice_list,
        "voicesFrom": voices_from,
        "grokModels": editable::GROK_MODELS,
        "grokVoiceUsage": portos_agent::grok_usage::current(&home.instance_data_dir(INSTANCE)),
        "delegateProviders": editable::DELEGATES,
        "grokEfforts": editable::GROK_EFFORTS,
        "grokAccountAvailable": portos_voice::grok::profile::client_id().is_some(),
        "grokAccountSet": portos_voice::grok::profile::account_set(&home.private_dir()),
        "grokKeySet": portos_runtime::FileSecrets::new(home).is_set(INSTANCE, portos_agent::settings::GROK_KEY),
        "efforts": editable::REASONING_EFFORTS,
        "models": codex_models(&home.instance_data_dir(INSTANCE).join("codex").join("models_cache.json")),
        "codexBase": portos_agent::codex::home::base_agents_md(&spec),
    })
}

/// The models the droid's Codex lists (its `models_cache.json`, written once
/// it has signed in), each `{slug, name, efforts}`; none before that.
fn codex_models(cache: &Path) -> Vec<Value> {
    let Ok(text) = std::fs::read_to_string(cache) else { return Vec::new() };
    let Ok(v) = serde_json::from_str::<Value>(&text) else { return Vec::new() };
    let models = v.get("models").and_then(Value::as_array).cloned().unwrap_or_default();
    models
        .iter()
        .filter(|m| m["visibility"].as_str().is_none_or(|v| v == "list"))
        .filter_map(|m| {
            let slug = m["slug"].as_str()?;
            let efforts: Vec<&str> =
                m["supported_reasoning_levels"].as_array().into_iter().flatten().filter_map(|e| e["effort"].as_str()).collect();
            Some(json!({"slug": slug, "name": m["display_name"].as_str().unwrap_or(slug), "efforts": efforts}))
        })
        .collect()
}

fn print_settings(v: &Value, out: Out) {
    if out.json {
        return out.value(v);
    }
    for key in portos_agent::editable::SETTINGS.iter().map(|s| s.key) {
        let shown = match &v["settings"][key] {
            Value::Null => match &v["defaults"][key] {
                Value::Null => "(not set: provider decides)".to_owned(),
                d => format!("(not set: {})", if d == "" { "none".to_owned() } else { d.to_string() }),
            },
            Value::String(text) => {
                let first = text.lines().next().unwrap_or_default();
                let n = text.chars().count();
                if text.contains('\n') || n > 60 {
                    format!("{}... ({n} characters)", first.chars().take(60).collect::<String>())
                } else {
                    text.clone()
                }
            }
            other => other.to_string(),
        };
        println!("{key:<24}{shown}");
    }
}

/// `portos agent settings set KEY=VALUE...`: each checked
/// ([`portos_agent::editable::parse`]) before anything is written, then set
/// (or, empty, removed) in one `instances/update`.
async fn set_settings(home: &Home, ne: bool, pairs: &[String], out: Out) -> Result<(), Failure> {
    let mut set: Vec<(String, Value)> = Vec::new();
    let mut remove: Vec<String> = Vec::new();
    let mut seen = std::collections::BTreeSet::new();
    for pair in pairs {
        let (key, text) = pair
            .split_once('=')
            .ok_or_else(|| Failure::new(exit::USAGE, format!("{pair:?} is not KEY=VALUE (an empty VALUE puts the default back)")))?;
        if !seen.insert(key.trim()) {
            return Err(portos_agent::settings::invalid_setting(portos_agent::editable::Invalid {
                key: key.trim().to_owned(),
                reason: "SETTING_DUPLICATE",
                message: "Give each setting only once.".into(),
            })
            .into());
        }
        match portos_agent::editable::parse(key.trim(), text).map_err(portos_agent::settings::invalid_setting)? {
            Some(value) => set.push((key.trim().to_owned(), value)),
            None => remove.push(key.trim().to_owned()),
        }
    }
    let set: Vec<(&str, Value)> = set.iter().map(|(k, v)| (k.as_str(), v.clone())).collect();
    let remove: Vec<&str> = remove.iter().map(String::as_str).collect();
    if seen.iter().any(|key| key.starts_with("grok_") || matches!(*key, "voice" | "voice_name" | "delegate_provider")) {
        let old = current_config(home)?.ok_or_else(no_droid)?;
        let mut next = old.clone();
        for key in &remove {
            next.remove(*key);
        }
        for &(key, ref value) in &set {
            next.insert(key.to_owned(), value.clone());
        }
        let before = choice(&old)?;
        let after = choice(&next)?;
        if old != next {
            check_switch(home, &next, &before, &after).await?;
        }
    }
    edit_config(home, ne, &set, &remove, out).await
}

fn choice(config: &Map<String, Value>) -> Result<portos_agent::settings::Settings, Failure> {
    // Ignore unrelated fields while checking the transition. The full config
    // goes through the plugin's own validation before the instance restarts.
    let mut only_runtime: Map<_, _> = ["voice", "grok_auth", "delegate_provider", "grok_agent_model"]
        .into_iter()
        .filter_map(|k| config.get(k).map(|v| (k.to_owned(), v.clone())))
        .collect();
    only_runtime.insert("wake_engine".into(), json!("off"));
    Ok(portos_agent::settings::Settings::from_config(&Value::Object(only_runtime))?)
}

/// Check before writing any part of the patch. A failed sign-in must leave
/// the working runtime and all of its settings intact.
async fn check_switch(
    home: &Home,
    config: &Map<String, Value>,
    previous: &portos_agent::settings::Settings,
    target: &portos_agent::settings::Settings,
) -> Result<(), Failure> {
    use portos_agent::settings::Voice;
    use portos_jsonrpc::{RpcError, error_codes};
    use portos_plugin_host::SecretResolver;
    use portos_voice::Error;
    let to_skydive = target.voice == Voice::Wifedive;
    if to_skydive {
        crate::wifedive::require_route(home)?;
    }
    if target.uses_grok()
        && (!previous.uses_grok()
            || previous.grok_auth != target.grok_auth
            || (target.voice == Voice::Grok && previous.voice != Voice::Grok)
            || (target.grok_agent() && (!previous.grok_agent() || target.grok_agent_model != previous.grok_agent_model)))
    {
        let refused = |e: Error| {
            let message = if e == Error::Credential {
                "Save an xAI API key in Droid settings or with `portos secrets set agent xai-api-key` first.".to_string()
            } else {
                e.to_string()
            };
            RpcError::new(error_codes::UNAVAILABLE, message).with_data("reason", json!(e.reason()))
        };
        let agent_model = target.grok_agent_model.as_deref().unwrap_or(portos_voice::grok::agent::DEFAULT_MODEL);
        let voice = (target.voice == Voice::Grok).then_some(None);
        let agent = target.grok_agent().then_some(Some(agent_model));
        let key = if target.grok_auth == "account" {
            None
        } else {
            Some(
                portos_runtime::FileSecrets::new(home)
                    .get(INSTANCE, portos_agent::settings::GROK_KEY)
                    .map_err(|_| refused(Error::Credential))?,
            )
        };
        // A typed agent or a GPT Live delegate needs no voice permission.
        // Both checks are read-only. Never send a paid test prompt.
        for model in voice.into_iter().chain(agent) {
            if let Some(key) = key.as_ref() {
                portos_voice::grok::validate_for_async(key, model).await.map_err(refused)?;
            } else {
                portos_voice::grok::profile::validate_account_for(&home.private_dir(), model).await.map_err(refused)?;
            }
        }
    }
    let different_home = to_skydive != (previous.voice == Voice::Wifedive);
    if target.needs_codex()
        && (different_home || !previous.needs_codex() || previous.voice == Voice::Grok && target.voice.codex_call())
        && !codex_ready(home, config, to_skydive).await
    {
        let message = if to_skydive {
            "Sign in to Codex on this computer before switching to Skydive."
        } else {
            "Sign in to Codex and run `portos agent setup --copy-codex-auth` for this profile before switching to ChatGPT."
        };
        return Err(RpcError::new(error_codes::UNAVAILABLE, message).with_data("reason", json!("CODEX_SIGN_IN_REQUIRED")).into());
    }
    // Skydive runs independently. Losing its controls would leave capture
    // running even after the droid restarts with the new provider.
    let client = match Client::connect(home, true, Need::Nothing).await {
        Ok(client) => client,
        Err(e) if e.code == exit::NO_DAEMON => return Ok(()),
        Err(e) => return Err(e),
    };
    if to_skydive {
        let route = client.call("message/dispatch", json!({"target":"wifedive/wifedive","message":"wifedive/get-status","body":{}})).await;
        if let Err(e) = route {
            client.close().await;
            return Err(e.into());
        }
    }
    let in_call = if previous.voice == Voice::Wifedive {
        client
            .call("message/dispatch", json!({"target":"wifedive/wifedive","message":"wifedive/get-status","body":{}}))
            .await
            .map(|v| v["response"]["body"]["callState"] != "idle")
    } else {
        client
            .call("attributes/query", json!({"target":format!("{INSTANCE}/{}",portos_agent::plugin::ROUTE_ID)}))
            .await
            .map(|v| !v["attributes"]["session-id"].is_null())
    };
    client.close().await;
    match in_call {
        Ok(false) => Ok(()),
        Err(e) if e.code == error_codes::NOT_FOUND => Ok(()),
        Err(e) => Err(e.into()),
        Ok(true) => Err(RpcError::new(error_codes::CONFLICT, "End the current session before changing voice or agent settings.")
            .with_data("reason", json!("VOICE_CALL_ACTIVE"))
            .into()),
    }
}

/// Ask the bundled or configured app-server about the target profile without
/// starting a thread, writing a new profile or replacing the running droid.
async fn codex_ready(home: &Home, old: &Map<String, Value>, skydive: bool) -> bool {
    let profile =
        skydive.then(portos_agent::plugin::own_codex_sign_in).flatten().unwrap_or_else(|| home.instance_data_dir(INSTANCE).join("codex"));
    if !profile.join("auth.json").is_file() {
        return false;
    }
    let configured = old.get("codex_path").and_then(Value::as_str).map(Path::new);
    let Some(program) = portos_agent::plugin::find_codex(configured, installed_bin_dir(home).as_deref()) else {
        return false;
    };
    let (tx, _rx) = tokio::sync::mpsc::channel(8);
    let Ok(brain) = portos_agent::codex::CodexBrain::start(&program, &profile, tx, None, None, None, false).await else {
        return false;
    };
    let signed_in = brain.signed_in().await.unwrap_or(false);
    brain.stop().await;
    signed_in
}

/// The instance's `[config]`, or `None` when there is no instance.
fn current_config(home: &Home) -> Result<Option<Map<String, Value>>, Failure> {
    let invalid = |message| portos_jsonrpc::RpcError::new(portos_jsonrpc::error_codes::INVALID_CONFIG, message);
    let Some(file) = portos_config::find_instance(home, INSTANCE).map_err(|e| invalid(e.to_string()))? else { return Ok(None) };
    let text = std::fs::read_to_string(&file).map_err(|e| invalid(format!("{}: {e}", file.display())))?;
    let doc: toml::Value = toml::from_str(&text).map_err(|e| invalid(format!("{}: {}", file.display(), e.message())))?;
    let config = doc.get("config").map(|c| serde_json::to_value(c).unwrap_or(Value::Null));
    Ok(Some(match config {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }))
}

/// The droid's data directory, which must exist only once there is an instance.
fn data_dir(home: &Home) -> Result<PathBuf, Failure> {
    if current_config(home)?.is_none() {
        return Err(Failure::new(exit::TARGET, "there is no droid yet; run `portos agent setup` first"));
    }
    let dir = home.instance_data_dir(INSTANCE);
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

/// `portos agent avatar`: a VRM model, or a character pack (its folder or
/// its `character.json`). A pack's files are checked against its manifest;
/// a `"script"` pack runs code in the droid's window, so it is installed only
/// with `--trust`. Either is copied into the droid's data directory and
/// replaces the other.
async fn avatar(home: &Home, ne: bool, path: &Path, trust: bool, out: Out) -> Result<(), Failure> {
    let is_pack = path.is_dir() || path.file_name().is_some_and(|n| n == portos_agent::character::MANIFEST);
    if !is_pack {
        portos_agent::vrm::check(path)?;
        let dest = data_dir(home)?.join("avatar.vrm");
        std::fs::copy(path, &dest).map_err(|e| Failure::new(exit::FAILURE, format!("cannot copy {}: {e}", path.display())))?;
        return edit_config(home, ne, &[("vrm", json!(dest.display().to_string()))], &["character"], out).await;
    }
    let pack = portos_agent::character::check(path)?;
    if pack.manifest.kind == "script" && !trust {
        return Err(portos_agent::character::untrusted(&pack).into());
    }
    let dest = data_dir(home)?.join(portos_agent::character::DATA_DIR);
    portos_agent::character::install(&pack, &dest)
        .map_err(|e| Failure::new(exit::FAILURE, format!("cannot copy {} to {}: {e}", pack.dir.display(), dest.display())))?;
    edit_config(home, ne, &[("character", json!(dest.display().to_string()))], &["vrm"], out).await
}

async fn set_config(home: &Home, ne: bool, pairs: &[(&str, Value)], out: Out) -> Result<(), Failure> {
    edit_config(home, ne, pairs, &[], out).await
}

/// Sets `pairs` and removes `remove` in the droid's `[config]`.
async fn edit_config(home: &Home, ne: bool, pairs: &[(&str, Value)], remove: &[&str], out: Out) -> Result<(), Failure> {
    let set: Map<String, Value> = pairs.iter().map(|(key, value)| ((*key).to_owned(), value.clone())).collect();
    call(home, ne, "instances/update", json!({"instance": INSTANCE, "set": set, "remove": remove}), out).await
}

async fn call(home: &Home, ne: bool, method: &str, params: Value, out: Out) -> Result<(), Failure> {
    let client = Client::connect(home, ne, Need::Nothing).await?;
    let r = client.call(method, params).await;
    client.close().await;
    let v = r?;
    out.instance_edited(if method == "instances/create" { "Created" } else { "Updated" }, &v);
    Ok(())
}

fn grok_doctor(home: &Home, account: bool) -> doctor::Doctor {
    let set = if account {
        portos_voice::grok::profile::account_set(&home.private_dir())
    } else {
        portos_runtime::FileSecrets::new(home).is_set(INSTANCE, portos_agent::settings::GROK_KEY)
    };
    doctor::grok(set, account, plugin_check(home))
}

fn doctor_for(home: &Home) -> doctor::Doctor {
    let config = current_config(home).ok().flatten();
    let selected = config.as_ref().and_then(|config| choice(config).ok());
    let grok = selected.as_ref().filter(|s| s.uses_grok()).map(|s| grok_doctor(home, s.grok_auth == "account"));
    if let Some(grok) = &grok
        && selected.as_ref().is_some_and(|s| !s.needs_codex())
    {
        return grok.clone();
    }
    let codex_path = config.as_ref().and_then(|c| c.get("codex_path")).and_then(Value::as_str).map(PathBuf::from);
    let beside = installed_bin_dir(home);
    let realtime = config.as_ref().and_then(|c| c.get("voice")).and_then(Value::as_str) == Some("realtime");
    let data = Some(home.instance_data_dir(INSTANCE));
    let mut report =
        doctor::run(&DoctorInput { codex_path, beside, instance: config.is_some(), plugin: plugin_check(home), realtime, data });
    if let Some(grok) = grok {
        report.grok_account_set = grok.grok_account_set;
        report.grok_key_set = grok.grok_key_set;
        report.ready &= grok.ready;
        for message in grok.advice {
            if !report.advice.contains(&message) {
                report.advice.push(message);
            }
        }
    }
    report
}

/// The release the instance names (the newest installed one before there is
/// an instance), as the trust check sees it.
fn plugin_check(home: &Home) -> Option<PluginCheck> {
    let named = portos_config::find_instance(home, INSTANCE)
        .ok()?
        .and_then(|file| std::fs::read_to_string(file).ok())
        .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
        .and_then(|v| v.get("instance")?.get("version")?.as_str().map(str::to_owned));
    let dir = match named {
        Some(version) => home.plugin_dir(PLUGIN, &version),
        None => installed_bin_dir(home)?.parent()?.to_owned(),
    };
    let trust = Trust::of_home(home);
    let version = dir.file_name()?.to_string_lossy().into_owned();
    Some(match read_plugin(&dir, &trust.keys) {
        Ok(plugin) => {
            let state = trust.state(&plugin);
            let refusal = if state == TrustState::Refused { trust.refusal(&plugin) } else { None };
            PluginCheck { version, trust: state.label().to_owned(), refusal }
        }
        Err(e) => PluginCheck { version, trust: TrustState::Refused.label().to_owned(), refusal: Some(format!("plugin {PLUGIN}: {e}")) },
    })
}

/// Whether two plugin release folders hold the same files.
fn same_release(a: &Path, b: &Path) -> bool {
    use portos_config::signing::statement;
    matches!((statement(a), statement(b)), (Ok(x), Ok(y)) if x == y)
}

/// The `bin` folder of the newest installed agent release.
fn installed_bin_dir(home: &Home) -> Option<PathBuf> {
    let versions = home.plugin_dir(PLUGIN, "x").parent()?.to_owned();
    let mut found: Vec<PathBuf> =
        std::fs::read_dir(versions).ok()?.filter_map(Result::ok).map(|e| e.path().join("bin")).filter(|p| p.is_dir()).collect();
    found.sort();
    found.pop()
}

fn print_doctor(d: &doctor::Doctor, out: Out) {
    if out.json {
        out.value(&serde_json::to_value(d).unwrap_or(Value::Null));
        return;
    }
    if let Some(set) = d.grok_account_set {
        println!("Grok account: {}", if set { "stored (not verified)" } else { "sign-in needed" });
    } else if let Some(set) = d.grok_key_set {
        println!("Grok Voice API key: {}", if set { "stored (not verified)" } else { "missing" });
    }
    if d.codex.is_some() || (d.grok_key_set.is_none() && d.grok_account_set.is_none()) {
        match &d.codex {
            Some(c) => {
                let version = c.version.as_deref().unwrap_or("does not run");
                let source = match c.source {
                    doctor::CodexSource::Bundled => "bundled with Port OS",
                    doctor::CodexSource::Configured => "codex_path",
                    doctor::CodexSource::Path => "from PATH",
                };
                println!("Codex:   {} {version} ({source})", c.path.display());
            }
            None => println!("Codex:   not found"),
        }
        println!("Claude:  {}", d.claude.as_ref().map_or_else(|| "not found".to_owned(), |p| p.display().to_string()));
    }
    println!("Droid:   {}", if d.instance { "set up" } else { "not set up" });
    if let Some(p) = &d.plugin {
        println!("Plugin:  agent {} ({})", p.version, p.trust);
    }
    if let Some(r) = &d.realtime {
        match (r.state.as_str(), &r.refusal) {
            ("works", _) => println!("Realtime: works (the last call went through with this Codex)"),
            ("refused", Some(why)) => println!("Realtime: refused by this Codex ({why})"),
            ("refused", None) => println!("Realtime: refused by this Codex"),
            _ => println!("Realtime: unknown until a realtime call is tried"),
        }
    }
    if let Some(host) = d.codex.as_ref().and_then(|c| c.code_mode_host) {
        let file = doctor::code_mode_host_file();
        if host {
            println!("Code mode: {file} beside Codex");
        } else {
            println!("Code mode: missing ({file} is not beside Codex; the droid's brain tools fail without it)");
        }
    }
    for a in &d.advice {
        println!("- {a}");
    }
}

struct SetupOptions {
    copy_auth: bool,
    force: bool,
    default_voice: Option<&'static str>,
}

async fn setup(
    home: &Home,
    ne: bool,
    from: Option<PathBuf>,
    codex: Option<PathBuf>,
    options: SetupOptions,
    out: Out,
) -> Result<(), Failure> {
    home.init()?;
    // Resolve the instance before installing anything. A damaged file is
    // not permission to replace an existing release or create a new droid.
    let existing = !portos_config::needs_droid_setup(home)
        .map_err(|e| portos_jsonrpc::RpcError::new(portos_jsonrpc::error_codes::INVALID_CONFIG, e.to_string()))?;
    let from = from
        .or_else(|| portos_config::bundled_plugin(PLUGIN))
        .ok_or_else(|| Failure::new(exit::FAILURE, "the agent plugin is not bundled with this portos; pass --from <plugin dir>"))?;
    let plugin = read_plugin(&from, &[]).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", from.display())))?;
    let version = plugin.manifest.plugin.version.clone();
    // A copy of the same version with other files (left by an earlier
    // build, before an upgrade) is replaced: only the bundled files load
    // without `allow_unsigned`.
    let installed = home.plugin_dir(PLUGIN, &version);
    remove_stray_webview_data(&installed);
    if options.force || !installed.join("plugin.toml").is_file() || !same_release(&from, &installed) {
        portos_config::install_plugin(home, &from, true).map_err(|e| Failure::new(exit::FAILURE, e.to_string()))?;
    }
    let portos = std::env::current_exe()?;
    let mut set = vec![("portos_path", json!(portos.display().to_string()))];
    if let Some(c) = &codex {
        set.push(("codex_path", json!(c.display().to_string())));
    }
    if existing {
        set_config(home, ne, &set, out).await?;
    } else {
        let mut config: Map<String, Value> = set.iter().map(|(k, v)| ((*k).to_owned(), v.clone())).collect();
        // No wake word until `portos agent wake-enroll` makes one, so the
        // droid starts (click the character to talk).
        config.insert("wake_engine".into(), json!("off"));
        if let Some(voice) = options.default_voice {
            config.insert("voice".into(), json!(voice));
            if voice == "grok" {
                config.insert("unattended".into(), json!(false));
                if portos_voice::grok::profile::client_id().is_some() || portos_voice::grok::profile::account_set(&home.private_dir()) {
                    config.insert("grok_auth".into(), json!("account"));
                }
            }
        }
        // A new droid is the first agent Port OS ships (Claudia), when its
        // character is installed beside this portos; a development build
        // has none and keeps the droid's own face.
        if let Some((agent, key, path)) = default_agent(&portos) {
            config.insert(key.into(), json!(path.display().to_string()));
            config.insert("voice_name".into(), json!(agent.voice));
        }
        let params = json!({"instance": INSTANCE, "plugin": PLUGIN, "version": version, "config": config});
        call(home, ne, "instances/create", params, out).await?;
        if options.default_voice == Some("wifedive") {
            crate::wifedive::finish_voice_default(home)?;
        }
    }
    if options.copy_auth {
        copy_codex_auth(home)?;
    }
    let d = doctor_for(home);
    print_doctor(&d, out);
    if d.ready { Ok(()) } else { Err(Failure::silent(exit::UNAVAILABLE)) }
}

/// The first agent in Port OS's list, with the config key and path of its
/// character, when that is installed beside `portos`.
fn default_agent(portos: &Path) -> Option<(portos_agent::agents::Agent, &'static str, PathBuf)> {
    let dir = portos_agent::agents::installed_dir(portos.parent()?)?;
    let agent = portos_agent::agents::catalog().into_iter().next()?;
    let (key, path) = portos_agent::agents::config_value(&dir, &agent)?;
    Some((agent, key, path))
}

/// The avatar window's webview data folder that Port OS 0.5.0 left inside
/// the installed release on Windows (`bin/portos-avatar.exe.WebView2`, the
/// `WebView2` default), which made the release differ from the bundled one.
/// The window now keeps it under the droid's data. Best effort: the folder
/// is moved aside first, which fails, changing nothing, while a 0.5.0 window
/// still has it open.
fn remove_stray_webview_data(installed: &Path) {
    let stray = installed.join("bin").join("portos-avatar.exe.WebView2");
    if !stray.is_dir() {
        return;
    }
    let aside = installed.join("bin").join(".portos-avatar.exe.WebView2.removing");
    let _ = std::fs::remove_dir_all(&aside);
    if std::fs::rename(&stray, &aside).is_ok() {
        let _ = std::fs::remove_dir_all(&aside);
    }
}

/// Copies the user's Codex sign-in (`~/.codex/auth.json`) into the droid's
/// own Codex home, so it needs no sign-in of its own. Opt-in.
fn copy_codex_auth(home: &Home) -> Result<(), Failure> {
    let user_home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from);
    let codex_home = std::env::var_os("CODEX_HOME").map(PathBuf::from).or_else(|| user_home.map(|h| h.join(".codex")));
    let src = codex_home.map(|h| h.join("auth.json")).filter(|p| p.is_file()).ok_or_else(|| {
        Failure::new(
            exit::FAILURE,
            "no Codex sign-in to copy (~/.codex/auth.json); sign in with `codex login`, or let the droid show a code",
        )
    })?;
    let dest_dir = home.instance_data_dir(INSTANCE).join("codex");
    std::fs::create_dir_all(&dest_dir)?;
    copy_private(&src, &dest_dir.join("auth.json"))
}

fn copy_private(src: &Path, dest: &Path) -> Result<(), Failure> {
    let _ = std::fs::remove_file(dest);
    let bytes = std::fs::read(src).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", src.display())))?;
    crate::commands::write_private(dest, &bytes).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", dest.display())))
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A new droid is Claudia (the first agent) when her pack is installed
    /// beside `portos`, with her voice; without it, the droid's own face.
    #[test]
    fn a_new_droid_is_the_first_agent_when_it_is_installed() {
        let dir = tempfile::tempdir().unwrap();
        let portos = dir.path().join("bin").join("portos");
        std::fs::create_dir_all(portos.parent().unwrap()).unwrap();
        assert!(default_agent(&portos).is_none(), "no agents folder");
        let claudia = dir.path().join("bin").join("agents").join("claudia");
        std::fs::create_dir_all(&claudia).unwrap();
        assert!(default_agent(&portos).is_none(), "her character is not installed");
        std::fs::write(claudia.join("character.json"), "{}").unwrap();
        let (agent, key, path) = default_agent(&portos).unwrap();
        assert_eq!((agent.id.as_str(), agent.voice.as_str(), key), ("claudia", "vale", "character"));
        assert_eq!(path, claudia);
    }
}
