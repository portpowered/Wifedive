//! Command dispatch.

mod self_update;

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use portos_config::{Home, load_snapshot, plan, read_plugin, signing};
use portos_runtime::ipc;
use serde_json::{Value, json};

use crate::client::{Client, Need};
use crate::exit::{self, Failure};
use crate::output::Out;
use crate::{Cli, CloudCmd, Command, ConfigCmd, DevicesCmd, InstancesCmd, PluginCmd, SecretsCmd, ServiceCmd, UpdateCmd, serve};

mod system;
use system::{service_install, service_uninstall};

pub async fn run(cli: Cli) -> Result<(), Failure> {
    let home = Home::resolve(cli.home.clone()).map_err(exit::layout)?;
    portos_config::statement_cache::enable(&home.cache_dir());
    let out = Out { json: cli.json };
    let ne = cli.no_ephemeral;
    match cli.command {
        Command::Init => {
            let created = home.init()?;
            out.init(&home, created);
            Ok(())
        }
        Command::Daemon { service } => serve::daemon(home, service).await,
        Command::Stop => request_stop(&home, out).await,
        Command::AppServer { listen } => serve::app_server(home, &listen).await,
        Command::Mcp => serve::mcp(home, ne).await,
        Command::Status => one_shot(&home, ne, Need::Nothing, "daemon/status", Value::Null, |v, daemon| out.status(v, daemon)).await,
        Command::Config(cmd) => config(&home, cmd, out).await,
        Command::Instances(cmd) => instances(&home, ne, cmd, out).await,
        Command::Devices(cmd) => devices(&home, ne, cmd, out).await,
        Command::Plugin(PluginCmd::List) => {
            out.plugins(&portos_config::installed_plugins(&home));
            Ok(())
        }
        Command::Plugin(PluginCmd::Install { from, force }) => install_plugin(&home, &from, force, out),
        Command::Plugin(PluginCmd::Remove { id, version }) => remove_plugin(&home, &id, &version, out),
        Command::Plugin(PluginCmd::Keygen { out: file }) => keygen(&file, out),
        Command::Plugin(PluginCmd::Sign { key, dir }) => sign_plugin(&key, &dir, out),
        Command::Doctor => doctor(&home, out).await,
        Command::Agent(cmd) => crate::agent::run(&home, ne, cmd, out).await,
        Command::Wifedive(cmd) => crate::wifedive::run(&home, cmd, out).await,
        Command::Events { types, count } => crate::events::run(&home, types, count, out).await,
        Command::Logs { count } => crate::events::logs(&home, count, out).await,
        Command::Secrets(SecretsCmd::Set { instance, name }) => set_secret(&home, &instance, &name, out),
        Command::Cloud(cmd) => cloud(&home, ne, cmd, out).await,
        Command::Service(ServiceCmd::Install { dry_run }) => service_install(&home, out, dry_run).await,
        Command::Service(ServiceCmd::Uninstall { dry_run }) => service_uninstall(&home, out, dry_run).await,
        Command::Update { check: Some(UpdateCmd::Check { url }), .. } => self_update::update_check(&home, &out, url).await,
        Command::Update { check: None, rollback: true, dry_run, .. } => self_update::update_rollback(&home, &out, dry_run).await,
        Command::Update { check: None, from, url, dry_run, .. } => self_update::self_update(&home, out, from, url, dry_run).await,
    }
}

async fn cloud(home: &Home, no_ephemeral: bool, cmd: CloudCmd, out: Out) -> Result<(), Failure> {
    match cmd {
        CloudCmd::Status => one_shot(home, no_ephemeral, Need::Nothing, "cloud/status", Value::Null, |v, _| out.value(v)).await,
        // The daemon runs the link and waits for approval (the setup window).
        CloudCmd::Link { no_wait: true, .. } => one_shot(home, true, Need::Nothing, "cloud/link", Value::Null, |v, _| out.value(v)).await,
        CloudCmd::Link { no_browser, .. } => link(home, out, no_browser).await,
        CloudCmd::Token { .. } => token_export(home).await,
        CloudCmd::Unlink => one_shot(home, no_ephemeral, Need::Nothing, "cloud/unlink", Value::Null, |v, _| out.value(v)).await,
        CloudCmd::Publish { instance } => publication(home, no_ephemeral, &out, &instance, true).await,
        CloudCmd::Unpublish { instance } => publication(home, no_ephemeral, &out, &instance, false).await,
    }
}

/// How much life an exported token must have: whatever it is injected into never refreshes it.
const EXPORT_MIN_LIFETIME: std::time::Duration = std::time::Duration::from_mins(10);

/// `portos cloud token --export`: the access token and a newline, nothing else (not even in
/// `--json` mode), read from the stored link without a daemon. Never the refresh token.
async fn token_export(home: &Home) -> Result<(), Failure> {
    use std::io::Write as _;
    let config = portos_config::load_config(home).map_err(|e| Failure::new(exit::INVALID_CONFIG, format!("portos.toml: {e}")))?;
    let endpoints = portos_cloud::Endpoints::from_config(&config.device_client)?;
    let tokens = portos_cloud::Tokens::open(portos_cloud::HttpsClient::new()?, endpoints, portos_cloud::FileGrantStore::new(home))?;
    let (token, stale) = tokens.access_token_for(EXPORT_MIN_LIFETIME).await?;
    if let Some(left) = stale {
        eprintln!("warning: Port OS Cloud could not be reached to refresh the token; exporting the stored one, which has {left} s left");
    }
    writeln!(std::io::stdout().lock(), "{token}")
        .map_err(|e| Failure::new(exit::FAILURE, format!("cannot write the token to stdout: {e}")))?;
    Ok(())
}

async fn config(home: &Home, cmd: ConfigCmd, out: Out) -> Result<(), Failure> {
    match cmd {
        ConfigCmd::Validate => validate(home, out),
        ConfigCmd::EnableDevPlugins => portos_config::enable_dev_plugin_trust(home).map_err(exit::dev_trust),
        ConfigCmd::Plan => config_plan(home, out).await,
        ConfigCmd::Apply => {
            let client = Client::connect(home, true, Need::Nothing).await.map_err(|f| {
                if f.code == exit::NO_DAEMON {
                    Failure::new(exit::NO_DAEMON, "no daemon is running; the configuration applies when `portos daemon` starts (check it with `portos config validate`)")
                } else {
                    f
                }
            })?;
            let r = client.call("config/apply", Value::Null).await;
            client.close().await;
            out.plan_or_report(&r?);
            Ok(())
        }
    }
}

async fn devices(home: &Home, ne: bool, cmd: DevicesCmd, out: Out) -> Result<(), Failure> {
    match cmd {
        DevicesCmd::List { query, interface } => {
            let params = json!({"query": query, "interface": interface});
            one_shot(home, ne, Need::All, "endpoints/query", strip_nulls(params), |v, _| out.devices(v)).await
        }
        DevicesCmd::Show { target } => {
            let need = need_for(home, &target);
            one_shot(home, ne, need, "attributes/query", json!({"target": target}), |v, _| out.attributes(v)).await
        }
        DevicesCmd::Control { target, capability, message, body, body_file, timeout_ms } => {
            let body = control_body(body, body_file)?;
            let need = need_for(home, &target);
            let params = strip_nulls(json!({
                "target": target,
                "message": format!("{capability}/{message}"),
                "body": body,
                "timeoutMs": timeout_ms,
            }));
            one_shot(home, ne, need, "message/dispatch", params, |v, _| out.dispatch(v)).await
        }
        DevicesCmd::Commands { dispatch_id } => {
            let client = Client::connect(home, true, Need::Nothing).await.map_err(|f| {
                if f.code == exit::NO_DAEMON {
                    Failure::new(exit::NO_DAEMON, "no daemon is running; only a daemon keeps its recent commands")
                } else {
                    f
                }
            })?;
            let r = client.call("messages/status", strip_nulls(json!({"dispatchId": dispatch_id}))).await;
            client.close().await;
            out.commands(&r?);
            Ok(())
        }
    }
}

/// `portos stop`: asks the running daemon to stop.
async fn request_stop(home: &Home, out: Out) -> Result<(), Failure> {
    let client = Client::connect(home, true, Need::Nothing).await?;
    let r = client.call("daemon/stop", Value::Null).await;
    client.close().await;
    r?;
    if !out.json {
        println!("Stop requested.");
    }
    Ok(())
}

/// The body of `devices control`: `--body`, or the JSON in `--body-file`
/// (`-`: standard input, so the body is never on the command line).
/// A UTF-8 byte order mark, which Windows PowerShell 5 writes, is skipped.
fn control_body(body: Option<String>, body_file: Option<PathBuf>) -> Result<Option<Value>, Failure> {
    match (body, body_file) {
        (Some(b), _) => {
            Ok(Some(serde_json::from_str(&b).map_err(|e| Failure::new(exit::USAGE, format!("--body is not valid JSON: {e}")))?))
        }
        (None, Some(path)) => {
            let text = if path.as_os_str() == "-" { std::io::read_to_string(std::io::stdin()) } else { std::fs::read_to_string(&path) }
                .map_err(|e| Failure::new(exit::USAGE, format!("cannot read --body-file {}: {e}", path.display())))?;
            let value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| Failure::new(exit::USAGE, format!("--body-file {} is not valid JSON: {e}", path.display())))?;
            Ok(Some(value))
        }
        (None, None) => Ok(None),
    }
}

async fn one_shot(
    home: &Home,
    no_ephemeral: bool,
    need: Need,
    method: &str,
    params: Value,
    print: impl FnOnce(&Value, bool),
) -> Result<(), Failure> {
    let client = Client::connect(home, no_ephemeral, need).await?;
    let result = client.call(method, params).await;
    let daemon = client.is_daemon();
    client.close().await;
    print(&result?, daemon);
    Ok(())
}

async fn publication(home: &Home, ne: bool, out: &Out, instance: &str, publish: bool) -> Result<(), Failure> {
    let params = json!({"instance": instance, "publish": publish});
    one_shot(home, ne, Need::Nothing, "cloud/publication/update", params, |v, _| out.value(v)).await
}

/// The device-code link runs here, in the terminal the user is at: the
/// code is shown on stderr and the result printed on stdout.
async fn link(home: &Home, out: Out, no_browser: bool) -> Result<(), Failure> {
    let config = portos_config::load_config(home).map_err(|e| Failure::new(exit::INVALID_CONFIG, format!("portos.toml: {e}")))?;
    let endpoints = portos_cloud::Endpoints::from_config(&config.device_client)?;
    let tokens = portos_cloud::Tokens::open(portos_cloud::HttpsClient::new()?, endpoints, portos_cloud::FileGrantStore::new(home))?;
    if tokens.is_linked().await {
        return Err(portos_jsonrpc::RpcError::new(
            portos_jsonrpc::error_codes::CONFLICT,
            "this computer is already linked to Port OS Cloud; run `portos cloud unlink` first to link it again",
        )
        .with_data("reason", json!("ALREADY_LINKED"))
        .into());
    }
    tokens
        .link(|auth| {
            eprintln!("To link this computer to Port OS Cloud, open {} and enter the code {}", auth.verification_uri, auth.user_code);
            if let Some(complete) = &auth.verification_uri_complete {
                eprintln!("(or open {complete})");
            }
            // The complete address carries the code, so nothing is typed.
            let page = auth.verification_uri_complete.as_deref().unwrap_or(&auth.verification_uri);
            if crate::browser::open(page, crate::browser::Context::current(no_browser)) {
                eprintln!("Opened the page in your browser.");
            }
            eprintln!("Waiting for approval...");
        })
        .await?;
    if !config.device_client.enabled {
        eprintln!("Linked. Port OS Cloud cannot reach your devices until you set [device_client] enabled = true in portos.toml.");
    }
    out.value(&tokens.status().await);
    Ok(())
}

/// A temporary runtime starts only the instance a target names, when it
/// names one (`instance/native-id` or a local route ID); otherwise all.
fn need_for(home: &Home, target: &str) -> Need {
    let named =
        if let Some(rest) = target.strip_prefix("local:") { rest.split(':').nth(1) } else { target.split_once('/').map(|(i, _)| i) };
    match (named, load_snapshot(home)) {
        (Some(i), Ok(d)) if d.instances.contains_key(i) => Need::Instances(BTreeSet::from([i.to_owned()])),
        _ => Need::All,
    }
}

fn strip_nulls(mut v: Value) -> Value {
    if let Value::Object(m) = &mut v {
        m.retain(|_, x| !x.is_null());
    }
    v
}

fn validate(home: &Home, out: Out) -> Result<(), Failure> {
    match load_snapshot(home) {
        Ok(d) => {
            out.valid(&d.instances.keys().cloned().collect::<Vec<_>>());
            Ok(())
        }
        Err(issues) => {
            out.invalid(&issues);
            Err(Failure::silent(exit::INVALID_CONFIG))
        }
    }
}

async fn config_plan(home: &Home, out: Out) -> Result<(), Failure> {
    // Against the daemon's running state when there is one; otherwise
    // against nothing running (what `portos daemon` would do at start).
    let client = Client::connect(home, true, Need::Nothing).await;
    if let Ok(client) = client {
        let r = client.call("config/plan", Value::Null).await;
        client.close().await;
        out.plan_or_report(&r?);
        return Ok(());
    }
    match load_snapshot(home) {
        Ok(d) => {
            out.plan_or_report(&json!(plan(&d, &BTreeMap::new(), None)));
            Ok(())
        }
        Err(issues) => {
            out.invalid(&issues);
            Err(Failure::silent(exit::INVALID_CONFIG))
        }
    }
}

/// `portos instances ...`, each one local API call.
async fn instances(home: &Home, ne: bool, cmd: InstancesCmd, out: Out) -> Result<(), Failure> {
    match cmd {
        InstancesCmd::List => one_shot(home, ne, Need::Nothing, "instances/list", Value::Null, |v, _| out.instances(v)).await,
        InstancesCmd::Enable { instance } => {
            one_shot(home, ne, Need::Nothing, "instances/enable", json!({"instance": instance}), |v, _| out.enabled(v)).await
        }
        InstancesCmd::Disable { instance } => {
            one_shot(home, ne, Need::Nothing, "instances/disable", json!({"instance": instance}), |v, _| out.enabled(v)).await
        }
        InstancesCmd::Create { instance, plugin, version, config } => {
            let config = config.as_deref().map(json_object).transpose()?.unwrap_or(Value::Null);
            let params = json!({"instance": instance, "plugin": plugin, "version": version, "config": config});
            one_shot(home, ne, Need::Nothing, "instances/create", params, |v, _| out.instance_edited("Created", v)).await
        }
        InstancesCmd::Update { instance, config, set, remove, merge } => {
            let params = if let Some(config) = config {
                let mut params = json!({"instance": instance, "config": json_object(&config)?});
                if merge {
                    params["merge"] = json!(true);
                }
                params
            } else {
                let set = set.as_deref().map(json_object).transpose()?.unwrap_or_else(|| json!({}));
                json!({"instance": instance, "set": set, "remove": remove})
            };
            one_shot(home, ne, Need::Nothing, "instances/update", params, |v, _| out.instance_edited("Updated", v)).await
        }
        InstancesCmd::Delete { instance } => {
            let params = json!({"instance": instance});
            one_shot(home, ne, Need::Nothing, "instances/delete", params, |v, _| out.instance_edited("Deleted", v)).await
        }
        // Restarting in a one-shot runtime would stop it again at once.
        InstancesCmd::Restart { instance } => {
            let params = json!({"instance": instance});
            one_shot(home, true, Need::Nothing, "instances/restart", params, |v, _| out.restarted(v)).await
        }
    }
}

/// `--config`: a JSON object.
fn json_object(text: &str) -> Result<Value, Failure> {
    match serde_json::from_str(text) {
        Ok(v @ Value::Object(_)) => Ok(v),
        Ok(_) => Err(Failure::new(exit::USAGE, "--config must be a JSON object, e.g. '{\"level\": 3}'")),
        Err(e) => Err(Failure::new(exit::USAGE, format!("--config is not valid JSON: {e}"))),
    }
}

fn keygen(file: &Path, out: Out) -> Result<(), Failure> {
    let key = signing::generate_key().map_err(|e| Failure::new(exit::FAILURE, e))?;
    write_private(file, signing::format_secret_key(&key).as_bytes())
        .map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", file.display())))?;
    out.keygen(file, &signing::format_public_key(&key.verifying_key()));
    Ok(())
}

/// Creates `file` (never overwriting), readable only by the owner on Unix.
pub(crate) fn write_private(file: &Path, bytes: &[u8]) -> std::io::Result<()> {
    use std::io::Write as _;
    let mut options = std::fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    options.open(file)?.write_all(bytes)
}

/// Offline checks of what commands and the daemon need: valid
/// configuration (which includes plugin trust and the Python opt-in),
/// every secret an enabled instance's plugin declares, readable plugin
/// releases, and whether a daemon is running. Never prints secret values.
/// Exits 1 when a check fails.
async fn doctor(home: &Home, out: Out) -> Result<(), Failure> {
    use portos_runtime::diagnostics;
    let mut checks = diagnostics::offline_checks(home);
    let mut add = |check: &str, status: &str, message: String| checks.push(diagnostics::check(check, status, message));
    match ipc::connect(home).await {
        Ok(Some(peer)) => {
            peer.close().await;
            add("daemon", "ok", "running".to_owned());
        }
        Ok(None) => add("daemon", "ok", "not running; commands start a temporary runtime".to_owned()),
        Err(e) => add("daemon", "warn", format!("cannot check: {e}")),
    }
    let ok = diagnostics::all_ok(&checks);
    out.doctor(&checks, ok);
    if ok { Ok(()) } else { Err(Failure::silent(exit::FAILURE)) }
}

/// Writes `private/secrets/<instance>/<name>` (the interim store that
/// `FileSecrets` reads) from stdin, replacing any old value atomically.
fn set_secret(home: &Home, instance: &str, name: &str, out: Out) -> Result<(), Failure> {
    use std::io::Read as _;
    portos_domain::validate_name("instance id", instance).map_err(|e| Failure::new(exit::USAGE, e.to_string()))?;
    portos_domain::validate_name("secret name", name).map_err(|e| Failure::new(exit::USAGE, e.to_string()))?;
    let mut value = String::new();
    std::io::stdin()
        .read_to_string(&mut value)
        .map_err(|e| Failure::new(exit::USAGE, format!("cannot read the secret from stdin: {e}")))?;
    let value = value.trim_end_matches(['\r', '\n']);
    if value.is_empty() {
        return Err(Failure::new(
            exit::USAGE,
            "no secret on stdin; pipe the value in, e.g. `python pair.py <bridge> | portos secrets set ...`",
        ));
    }
    home.init()?;
    let dir = home.private_dir().join("secrets").join(instance);
    std::fs::create_dir_all(&dir)?;
    let staging = dir.join(format!(".{name}.new"));
    let _ = std::fs::remove_file(&staging);
    write_private(&staging, value.as_bytes()).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", staging.display())))?;
    std::fs::rename(&staging, dir.join(name))?;
    out.secret_set(instance, name);
    Ok(())
}

fn sign_plugin(key_file: &Path, dir: &Path, out: Out) -> Result<(), Failure> {
    let text = std::fs::read_to_string(key_file).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", key_file.display())))?;
    let key = signing::parse_secret_key(&text).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", key_file.display())))?;
    // Re-signing replaces the old signature; the release must be valid first.
    match std::fs::remove_file(dir.join(signing::SIGNATURE_FILE)) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => return Err(e.into()),
        _ => {}
    }
    let plugin = read_plugin(dir, &[]).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", dir.display())))?;
    let public = signing::sign(dir, &key).map_err(|e| Failure::new(exit::FAILURE, format!("{}: {e}", dir.display())))?;
    out.signed(&plugin.manifest.plugin.id, &plugin.manifest.plugin.version, &public);
    Ok(())
}

fn install_plugin(home: &Home, from: &Path, force: bool, out: Out) -> Result<(), Failure> {
    let r = portos_config::install_plugin(home, from, force).map_err(|e| match e {
        portos_config::InstallPluginError::Exists { .. } => Failure::new(exit::FAILURE, format!("{e}; pass --force to replace it")),
        e => Failure::new(exit::FAILURE, e.to_string()),
    })?;
    out.installed(&r.id, &r.version, &r.path, r.signature.label(), r.trust.label());
    Ok(())
}

fn remove_plugin(home: &Home, id: &str, version: &str, out: Out) -> Result<(), Failure> {
    use portos_config::RemovePluginError as E;
    let dir = portos_config::remove_plugin(home, id, version).map_err(|e| {
        let code = match &e {
            E::InvalidName(_) => exit::USAGE,
            E::NotInstalled { .. } | E::InUse { .. } => exit::TARGET,
            E::Unreadable { .. } => exit::INVALID_CONFIG,
            E::Io { .. } => exit::FAILURE,
        };
        Failure::new(code, e.to_string())
    })?;
    out.removed(id, version, &dir);
    Ok(())
}
