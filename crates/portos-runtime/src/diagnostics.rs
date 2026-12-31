//! Installation checks shared by `portos doctor` and the local API's
//! `daemon/diagnostics`. Each check is `{check, status, message}`, with
//! `status` one of `ok`, `warn` or `fail`. None of them makes a network
//! connection or prints a secret value.

use portos_config::{DesiredState, Home, load_snapshot};
use serde_json::{Value, json};

use crate::{FileSecrets, read_installation_id};

/// One check result.
#[must_use]
pub fn check(check: &str, status: &str, message: impl Into<String>) -> Value {
    json!({"check": check, "status": status, "message": message.into()})
}

/// Whether no check failed (`warn` is still ok).
#[must_use]
pub fn all_ok(checks: &[Value]) -> bool {
    !checks.iter().any(|c| c["status"] == "fail")
}

/// Grok can also run tasks with speech off or behind GPT Live. Account
/// sign-in stores a separate grant and never needs the instance API key.
fn needs_grok_key(config: &Value) -> bool {
    config["grok_auth"] != "account"
        && (config["voice"] == "grok"
            || (matches!(config["voice"].as_str(), None | Some("live" | "off")) && config["delegate_provider"] == "grok"))
}

/// The checks that read only the home: configuration, the secrets enabled
/// instances need, the installation identity, the Port OS Cloud link and
/// unreadable plugin releases. Blocking; it reads files.
#[must_use]
pub fn offline_checks(home: &Home) -> Vec<Value> {
    let mut checks = Vec::new();
    let snapshot = load_snapshot(home);
    match &snapshot {
        Ok(desired) => {
            checks.push(check("config", "ok", format!("valid, {} instance(s)", desired.instances.len())));
            let secrets = FileSecrets::new(home);
            for (id, inst) in desired.instances.iter().filter(|(_, i)| i.spec.instance.enabled) {
                for name in &inst.plugin.manifest.permissions.secrets {
                    if inst.plugin.manifest.plugin.id == "agent" && name == "xai-api-key" && !needs_grok_key(&inst.config) {
                        continue;
                    }
                    if secrets.is_set(id, name) {
                        checks.push(check("secrets", "ok", format!("{id}: {name} is set")));
                    } else {
                        checks.push(check(
                            "secrets",
                            "fail",
                            format!("{id}: {name} is not set; store it with `portos secrets set {id} {name}`"),
                        ));
                    }
                }
            }
        }
        Err(issues) => {
            for i in &issues.0 {
                checks.push(check("config", "fail", format!("{}: {}", i.file.display(), i.message)));
            }
        }
    }
    match read_installation_id(home) {
        Ok(Some(_)) => checks.push(check("identity", "ok", "installation identity present")),
        Ok(None) => checks.push(check("identity", "ok", "no installation identity yet; the first run creates it")),
        Err(e) => checks.push(check("identity", "fail", e.to_string())),
    }
    if let Ok(desired) = &snapshot {
        for (status, message) in cloud_checks(home, desired) {
            checks.push(check("cloud", status, message));
        }
    }
    for p in portos_config::installed_plugins(home).iter().filter(|p| p.get("error").is_some()) {
        checks.push(check("plugins", "warn", format!("{} {}: {}", s(&p["id"]), s(&p["version"]), s(&p["error"]))));
    }
    checks
}

/// The Port OS Cloud link, checked offline: the token service settings, the
/// stored link, and whether Port OS Cloud could reach any device through
/// it. Never includes a token.
fn cloud_checks(home: &Home, desired: &DesiredState) -> Vec<(&'static str, String)> {
    let mut checks = Vec::new();
    let client = &desired.config.device_client;
    if let Err(e) = portos_cloud::Endpoints::from_config(client) {
        checks.push(("fail", e.message));
    }
    let status = match portos_cloud::stored_status(home) {
        Ok(status) => status,
        Err(e) => {
            checks.push(("fail", format!("the stored link cannot be read ({}); remove it with `portos cloud unlink`", e.message)));
            return checks;
        }
    };
    if status["linked"] != true {
        checks.push(("ok", "not linked to Port OS Cloud".to_owned()));
        return checks;
    }
    checks.push(("ok", format!("linked to Port OS Cloud ({})", s(&status["scope"]))));
    if !client.enabled {
        checks.push(("warn", "linked, but [device_client] enabled = false, so Port OS Cloud cannot reach this computer".to_owned()));
    }
    if !desired.instances.values().any(|i| i.spec.instance.enabled && i.spec.cloud.publish) {
        checks.push(("warn", "linked, but no instance is shared; share one with `portos cloud publish <instance>`".to_owned()));
    }
    checks
}

fn s(v: &Value) -> String {
    v.as_str().map_or_else(|| v.to_string(), str::to_owned)
}

#[test]
fn grok_key_requirement_follows_the_voice_and_delegate() {
    for (voice, delegate, required) in [
        ("grok", "off", true),
        ("grok", "chatgpt", true),
        ("live", "grok", true),
        ("off", "grok", true),
        ("wifedive", "grok", false),
        ("realtime", "grok", false),
        ("live", "auto", false),
        ("off", "chatgpt", false),
    ] {
        let mut config = json!({"voice":voice,"delegate_provider":delegate});
        assert_eq!(needs_grok_key(&config), required, "{voice} / {delegate}");
        config["grok_auth"] = json!("account");
        assert!(!needs_grok_key(&config));
    }
}
