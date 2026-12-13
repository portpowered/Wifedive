//! Command dispatch.

use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};

use portos_config::{Home, load_snapshot, plan, read_plugin, signing};
use portos_runtime::ipc;
use serde_json::{Value, json};

use crate::client::{Client, Need};
use crate::exit::{self, Failure};
use crate::output::Out;
use crate::{
    Cli, CloudCmd, Command, ConfigCmd, DevicesCmd, InstancesCmd, PluginCmd, SecretsCmd, ServiceCmd, UpdateCmd, serve, service, update,
};

pub async fn run(cli: Cli) -> Result<(), Failure> {
    let home = Home::resolve(cli.home.clone()).map_err(exit::layout)?;
    let out = Out { json: cli.json };
    let ne = cli.no_ephemeral;
    match cli.command {
        Command::Init => {
            let created = home.init()?;
            out.init(&home, created);
            Ok(())
        }
        Command::Daemon { service } => serve::daemon(home, service).await,
        Command::Stop => {
            let client = Client::connect(&home, true, Need::Nothing).await?;
            let r = client.call("daemon/stop", Value::Null).await;
            client.close().await;
            r?;
            if !out.json {
                println!("Stop requested.");
            }
            Ok(())
        }
        Command::AppServer { listen } => serve::app_server(home, &listen).await,
        Command::Mcp => serve::mcp(home, ne).await,
        Command::Status => one_shot(&home, ne, Need::Nothing, "daemon/status", Value::Null, |v, daemon| out.status(v, daemon)).await,
        Command::Config(ConfigCmd::Validate) => validate(&home, out),
        Command::Config(ConfigCmd::Plan) => config_plan(&home, out).await,
        Command::Config(ConfigCmd::Apply) => {
            let client = Client::connect(&home, true, Need::Nothing).await.map_err(|f| {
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
        Command::Instances(cmd) => instances(&home, ne, cmd, out).await,
        Command::Devices(DevicesCmd::List { query, interface }) => {
            let params = json!({"query": query, "interface": interface});
            one_shot(&home, ne, Need::All, "endpoints/query", strip_nulls(params), |v, _| out.devices(v)).await
        }
        Command::Devices(DevicesCmd::Show { target }) => {
            let need = need_for(&home, &target);
            one_shot(&home, ne, need, "attributes/query", json!({"target": target}), |v, _| out.attributes(v)).await
        }
        Command::Devices(DevicesCmd::Control { target, capability, message, body, body_file, timeout_ms }) => {
            let body = control_body(body, body_file)?;
            let need = need_for(&home, &target);
            let params = strip_nulls(json!({
                "target": target,
                "message": format!("{capability}/{message}"),
                "body": body,
                "timeoutMs": timeout_ms,
            }));
            one_shot(&home, ne, need, "message/dispatch", params, |v, _| out.dispatch(v)).await
        }
        Command::Devices(DevicesCmd::Commands { dispatch_id }) => {
            let client = Client::connect(&home, true, Need::Nothing).await.map_err(|f| {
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
        Command::Events { types, count } => crate::events::run(&home, types, count, out).await,
        Command::Logs { count } => crate::events::logs(&home, count, out).await,
        Command::Secrets(SecretsCmd::Set { instance, name }) => set_secret(&home, &instance, &name, out),
        Command::Cloud(CloudCmd::Status) => one_shot(&home, ne, Need::Nothing, "cloud/status", Value::Null, |v, _| out.value(v)).await,
        Command::Cloud(link @ CloudCmd::Link { .. }) => cloud_link(&home, ne, out, link).await,
        Command::Cloud(CloudCmd::Unlink) => one_shot(&home, ne, Need::Nothing, "cloud/unlink", Value::Null, |v, _| out.value(v)).await,
        Command::Service(ServiceCmd::Install { dry_run }) => service_install(&home, out, dry_run).await,
        Command::Service(ServiceCmd::Uninstall { dry_run }) => service_uninstall(&home, out, dry_run).await,
        Command::Cloud(CloudCmd::Publish { instance }) => publication(&home, ne, &out, &instance, true).await,
        Command::Cloud(CloudCmd::Unpublish { instance }) => publication(&home, ne, &out, &instance, false).await,
        Command::Update { check: Some(UpdateCmd::Check { url }), .. } => update_check(&home, &out, url).await,
        Command::Update { check: None, rollback: true, dry_run, .. } => update_rollback(&home, &out, dry_run).await,
        Command::Update { check: None, from, url, dry_run, .. } => self_update(&home, out, from, url, dry_run).await,
    }
}

/// The trusted release keys, saying so when they are the development test trust.
/// The body of `devices control`: `--body`, or the JSON in `--body-file`.
/// A UTF-8 byte order mark, which Windows PowerShell 5 writes, is skipped.
fn control_body(body: Option<String>, body_file: Option<std::path::PathBuf>) -> Result<Option<Value>, Failure> {
    match (body, body_file) {
        (Some(b), _) => {
            Ok(Some(serde_json::from_str(&b).map_err(|e| Failure::new(exit::USAGE, format!("--body is not valid JSON: {e}")))?))
        }
        (None, Some(path)) => {
            let text = std::fs::read_to_string(&path)
                .map_err(|e| Failure::new(exit::USAGE, format!("cannot read --body-file {}: {e}", path.display())))?;
            let value = serde_json::from_str(text.trim_start_matches('\u{feff}'))
                .map_err(|e| Failure::new(exit::USAGE, format!("--body-file {} is not valid JSON: {e}", path.display())))?;
            Ok(Some(value))
        }
        (None, None) => Ok(None),
    }
}

fn update_keys() -> Result<(Vec<ed25519_dalek::VerifyingKey>, bool), Failure> {
    let (keys, test_trust) = update::trusted_keys()?;
    if test_trust {
        eprintln!("warning: development build; verifying with the test key in {}", update::TEST_KEY_VAR);
    }
    Ok((keys, test_trust))
}

/// `--url`, or `[update] url` in portos.toml.
fn update_channel(home: &Home, url: Option<String>) -> Result<update::Channel, Failure> {
    let url = match url {
        Some(u) => u,
        None => portos_config::load_config(home)
            .map_err(|e| Failure::new(exit::INVALID_CONFIG, format!("portos.toml: {e}")))?
            .update
            .url
            .ok_or_else(|| {
            portos_jsonrpc::RpcError::new(
                portos_jsonrpc::error_codes::INVALID_PARAMS,
                "no update channel: pass --from <dir> or --url <url>, or set [update] url in portos.toml",
            )
            .with_data("reason", json!("UPDATE_NO_SOURCE"))
        })?,
    };
    Ok(update::Channel::new(&url)?)
}

async fn update_check(home: &Home, out: &Out, url: Option<String>) -> Result<(), Failure> {
    let (keys, test_trust) = update_keys()?;
    let channel = update_channel(home, url)?;
    let (metadata, signature) = channel.metadata().await?;
    let running = env!("CARGO_PKG_VERSION");
    let release = update::verify_metadata(&metadata, &signature, &keys, running, &update::platform(), update::now_secs())?;
    let available = release.order == std::cmp::Ordering::Greater;
    let managed = std::env::current_exe().ok().and_then(|exe| update::managed_by(&exe));
    if out.json {
        out.value(&json!({
            "running": running,
            "latest": release.version,
            "updateAvailable": available,
            "archive": release.name,
            "channel": channel.url(),
            "testTrust": test_trust,
            "managedBy": managed,
        }));
    } else if available {
        let how = managed.as_deref().map_or("`portos update`", update::managed_update_hint);
        println!("portos {} is available; this is {running}. Update with {how}.", release.version);
    } else if release.order == std::cmp::Ordering::Less {
        println!("The channel's release, {}, is older than this {running}; there is nothing to update.", release.version);
    } else {
        println!("portos {running} is up to date.");
    }
    Ok(())
}

/// After the binary was swapped: a registered per-user service for this
/// home and binary restarts on the new one; anything else keeps running
/// the old one. Returns (restarted, a daemon still runs the old binary).
async fn restart_after_swap(home: &Home, done: &str) -> Result<(bool, bool), Failure> {
    let restart = match service_definition(home) {
        Ok(d) if std::fs::read(&d.path).is_ok_and(|c| c == d.bytes()) => Some(d),
        _ => None,
    };
    let restarted = match &restart {
        Some(d) => {
            let failed =
                |e: String| Failure::new(exit::FAILURE, format!("{done}, but restarting the service failed: {e}; restart it yourself"));
            if cfg!(windows) {
                stop_daemon(home).await.map_err(|f| failed(f.message))?;
            }
            // Unloading a service that is not running may fail; loading must not.
            for c in &d.unload {
                if let Err(e) = service::run(c) {
                    tracing::warn!("{e}");
                }
            }
            d.load.iter().try_for_each(|c| service::run(c)).map_err(failed)?;
            true
        }
        None => false,
    };
    let daemon_running = !restarted && matches!(ipc::connect(home).await, Ok(Some(_)));
    Ok((restarted, daemon_running))
}

async fn update_rollback(home: &Home, out: &Out, dry_run: bool) -> Result<(), Failure> {
    let running = env!("CARGO_PKG_VERSION");
    let exe = std::env::current_exe().map_err(|e| Failure::new(exit::FAILURE, format!("cannot find the portos executable: {e}")))?;
    update::refuse_managed(&exe)?;
    let previous = update::previous_path(&exe);
    let mut report = json!({
        "from": running,
        "executable": exe.display().to_string(),
        "previous": previous.display().to_string(),
        "dryRun": dry_run,
        "rolledBack": false,
    });
    if dry_run {
        if !previous.is_file() {
            return Err(update::rollback_unavailable(&previous).into());
        }
        if out.json {
            out.value(&report);
        } else {
            println!("Would put {} back in place of {} ({running}).", previous.display(), exe.display());
        }
        return Ok(());
    }
    let done = update::rollback(&exe)?;
    report["rolledBack"] = json!(true);
    report["replaced"] = json!(done.replaced);
    let (restarted, daemon_running) = restart_after_swap(home, "rolled back").await?;
    report["serviceRestarted"] = json!(restarted);
    report["daemonStillOld"] = json!(daemon_running);
    if out.json {
        out.value(&report);
    } else {
        println!("Rolled back {} from {running}; {running} is kept as {}.", exe.display(), previous.display());
        if !done.replaced.is_empty() {
            println!("Also put back the previous {}.", done.replaced.join(" and "));
        }
        if restarted {
            println!("Restarted the service.");
        } else if daemon_running {
            println!("The running daemon still runs {running}: stop it with `portos stop` and start it again.");
        }
    }
    Ok(())
}

/// Removes the download directory however the update ends.
struct Downloads(PathBuf);

impl Drop for Downloads {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn self_update(home: &Home, out: Out, from: Option<PathBuf>, url: Option<String>, dry_run: bool) -> Result<(), Failure> {
    let (keys, test_trust) = update_keys()?;
    let running = env!("CARGO_PKG_VERSION");
    let exe = std::env::current_exe().map_err(|e| Failure::new(exit::FAILURE, format!("cannot find the portos executable: {e}")))?;
    update::refuse_managed(&exe)?;
    let mut downloads = None;
    let (v, source) = if let Some(dir) = from {
        (update::verify(&dir, &keys, running, &update::platform(), update::now_secs())?, dir.display().to_string())
    } else {
        let channel = update_channel(home, url)?;
        let (metadata, signature) = channel.metadata().await?;
        let release = update::verify_metadata(&metadata, &signature, &keys, running, &update::platform(), update::now_secs())?;
        release.refuse_downgrade(running)?;
        let archive = if release.order == std::cmp::Ordering::Equal || dry_run {
            // Not downloaded: only the signed metadata is verified.
            PathBuf::from(&release.name)
        } else {
            let dir = exe.parent().map_or_else(|| PathBuf::from(".portos-download"), |d| d.join(".portos-download"));
            let guard = downloads.insert(Downloads(dir));
            channel.archive(&release, &guard.0).await?
        };
        (release.verified(archive), channel.url().to_owned())
    };
    let mut report = json!({
        "from": running,
        "to": v.version,
        "source": source,
        "executable": exe.display().to_string(),
        "testTrust": test_trust,
        "dryRun": dry_run,
        "updated": false,
    });
    if v.current || dry_run {
        if out.json {
            out.value(&report);
        } else if v.current {
            println!("portos {running} is already the version in {source}.");
        } else {
            println!("Would update {} from {running} to {} ({} from {source}).", exe.display(), v.version, v.archive.display());
        }
        return Ok(());
    }
    let done = update::install(&v, &exe)?;
    let previous = done.previous;
    report["updated"] = json!(true);
    report["previous"] = json!(previous.display().to_string());
    report["replaced"] = json!(done.replaced);
    let (restarted, daemon_running) = restart_after_swap(home, &format!("updated to {}", v.version)).await?;
    report["serviceRestarted"] = json!(restarted);
    report["daemonStillOld"] = json!(daemon_running);
    if out.json {
        out.value(&report);
    } else {
        println!("Updated {} from {running} to {}. The previous binary is {}.", exe.display(), v.version, previous.display());
        if done.replaced.iter().any(|r| r == "plugins") {
            println!("The bundled plugins were updated too; reinstall them with `portos plugin install --from` to use the new versions.");
        }
        if restarted {
            println!("Restarted the service.");
        } else if daemon_running {
            println!("The running daemon still runs {running}: stop it with `portos stop` and start it again.");
        }
    }
    Ok(())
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

fn service_definition(home: &Home) -> Result<service::Definition, Failure> {
    let unsupported = |e: String| Failure::new(exit::FAILURE, e);
    let exe = std::env::current_exe().map_err(|e| unsupported(format!("cannot find the portos executable: {e}")))?;
    let root = std::path::absolute(home.root()).map_err(|e| unsupported(format!("{}: {e}", home.root().display())))?;
    let dirs = service::UserDirs::current().map_err(unsupported)?;
    service::definition(std::env::consts::OS, &exe, &root, &dirs).map_err(unsupported)
}

fn commands_json(commands: &[Vec<String>]) -> Value {
    json!(commands.iter().map(|c| c.join(" ")).collect::<Vec<_>>())
}

async fn service_install(home: &Home, out: Out, dry_run: bool) -> Result<(), Failure> {
    let d = service_definition(home)?;
    let report = json!({"definition": d.path.display().to_string(), "commands": commands_json(&d.load), "dryRun": dry_run});
    if dry_run {
        if out.json {
            let mut report = report;
            report["contents"] = json!(d.contents);
            out.value(&report);
        } else {
            println!(
                "Would write {}:

{}",
                d.path.display(),
                d.contents
            );
            for c in &d.load {
                println!("Would run: {}", c.join(" "));
            }
        }
        return Ok(());
    }
    // The service would fail to start while another daemon owns the home.
    if let Ok(Some(peer)) = ipc::connect(home).await {
        peer.close().await;
        return Err(Failure::new(
            exit::HOME_BUSY,
            "a daemon is already running for this home; stop it with `portos stop`, then install the service",
        ));
    }
    if cfg!(windows) {
        let portosw = std::env::current_exe()?.with_file_name("portosw.exe");
        if !portosw.is_file() {
            return Err(Failure::new(exit::FAILURE, format!("{} is missing; it came in the archive beside portos.exe", portosw.display())));
        }
    }
    if let Some(dir) = d.path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    // launchd writes the daemon's log here but does not create the folder.
    std::fs::create_dir_all(home.logs_dir())?;
    std::fs::write(&d.path, d.bytes())?;
    for c in &d.load {
        service::run(c).map_err(|e| {
            Failure::new(
                exit::FAILURE,
                format!(
                    "{e}
The definition is in {}; remove it with `portos service uninstall`.",
                    d.path.display()
                ),
            )
        })?;
    }
    if out.json {
        out.value(&report);
    } else {
        println!("Installed and started the Port OS service ({}).", d.path.display());
        if let Some(note) = d.note {
            println!("{note}");
        }
    }
    Ok(())
}

/// Asks the daemon for this home to stop and waits until it has. Ending
/// the Windows task stops only `portosw`, not the daemon it started.
async fn stop_daemon(home: &Home) -> Result<(), Failure> {
    let Ok(Some(peer)) = ipc::connect(home).await else { return Ok(()) };
    let stopped = peer.request("daemon/stop", Value::Null, Some(std::time::Duration::from_secs(30))).await;
    peer.close().await;
    if let Err(e) = stopped {
        return Err(Failure::new(exit::HOME_BUSY, format!("cannot stop the running daemon: {e:?}")));
    }
    let deadline = tokio::time::Instant::now() + std::time::Duration::from_secs(30);
    while let Ok(Some(peer)) = ipc::connect(home).await {
        peer.close().await;
        if tokio::time::Instant::now() >= deadline {
            return Err(Failure::new(exit::HOME_BUSY, "the daemon did not stop within 30 seconds"));
        }
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    }
    Ok(())
}

async fn service_uninstall(home: &Home, out: Out, dry_run: bool) -> Result<(), Failure> {
    let d = service_definition(home)?;
    let installed = d.path.exists();
    let report = json!({"definition": d.path.display().to_string(), "installed": installed, "commands": commands_json(&d.unload), "dryRun": dry_run});
    if !dry_run && installed {
        if cfg!(windows) {
            stop_daemon(home).await?;
        }
        // Unloading a service that is not loaded fails; removing the file is
        // what matters, so a failure is only reported.
        for c in &d.unload {
            if let Err(e) = service::run(c) {
                tracing::warn!("{e}");
            }
        }
        std::fs::remove_file(&d.path)?;
    }
    if out.json {
        out.value(&report);
    } else if !installed {
        println!("No Port OS service is installed ({} does not exist).", d.path.display());
    } else if dry_run {
        for c in &d.unload {
            println!("Would run: {}", c.join(" "));
        }
        println!("Would remove {}", d.path.display());
    } else {
        println!("Removed the Port OS service. The home and its data are kept.");
    }
    Ok(())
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

/// `portos cloud link`: the browser sign-in on a desktop (or with
/// `--browser`), else the device code; `--no-wait` hands a device-code
/// link to the daemon, which waits for approval.
async fn cloud_link(home: &Home, ne: bool, out: Out, cmd: CloudCmd) -> Result<(), Failure> {
    let CloudCmd::Link { no_browser, no_wait, device, browser, exit_with_stdin } = cmd else { return Ok(()) };
    if no_wait {
        one_shot(home, true, Need::Nothing, "cloud/link", Value::Null, |v, _| out.value(v)).await
    } else if device || !(browser || crate::browser::desktop_session()) {
        link(home, out, no_browser).await
    } else {
        browser_link(home, ne, out, no_browser, exit_with_stdin).await
    }
}

/// How long the browser sign-in waits for its callback.
const BROWSER_SIGN_IN_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(600);

/// The browser sign-in: this process runs the one-shot loopback listener
/// and opens the browser; the runtime (the daemon, or a temporary one
/// without a daemon) keeps the key, the PKCE verifier and `state`, checks
/// the callback and redeems the code. The browser tab says how it ended.
async fn browser_link(home: &Home, ne: bool, out: Out, no_browser: bool, exit_with_stdin: bool) -> Result<(), Failure> {
    let listener = crate::loopback::Listener::bind().await?;
    let client = Client::connect(home, ne, Need::Nothing).await?;
    let result = browser_link_with(&client, listener, no_browser, exit_with_stdin).await;
    client.close().await;
    let status = result?;
    let enabled = portos_config::load_config(home).map_or(true, |c| c.device_client.enabled);
    if !enabled {
        eprintln!("Linked. Port OS Cloud cannot reach your devices until you set [device_client] enabled = true in portos.toml.");
    }
    out.value(&status);
    Ok(())
}

async fn browser_link_with(
    client: &Client,
    listener: crate::loopback::Listener,
    no_browser: bool,
    exit_with_stdin: bool,
) -> Result<Value, Failure> {
    use crate::loopback::{Callback, CallbackError, Page};
    let link = client.call("cloud/link", json!({"mode": "browser", "redirectPort": listener.port})).await?;
    let url = link["authorizeUrl"].as_str().unwrap_or_default().to_owned();
    eprintln!("To sign in to Port OS, open {url}");
    if crate::browser::open_sign_in(&url, no_browser) {
        eprintln!("Opened the sign-in page in your browser.");
    }
    eprintln!("Waiting for you to finish signing in in the browser...");
    let arrived = tokio::select! {
        r = listener.wait(BROWSER_SIGN_IN_TIMEOUT) => r,
        () = stdin_closed(), if exit_with_stdin => return Err(Failure::new(exit::FAILURE, "the sign-in was stopped")),
    };
    let arrived = match arrived {
        Ok(arrived) => arrived,
        Err(CallbackError::Timeout) => {
            return Err(portos_jsonrpc::RpcError::new(
                portos_jsonrpc::error_codes::TIMEOUT,
                "the browser sign-in was not finished within 10 minutes; run `portos cloud link` again",
            )
            .with_data("reason", json!("LINK_EXPIRED"))
            .into());
        }
        Err(CallbackError::Io(e)) => return Err(Failure::new(exit::FAILURE, format!("the sign-in listener failed: {e}"))),
    };
    let params = match &arrived.callback {
        Callback::Code { code, state } => json!({"code": code, "state": state}),
        Callback::Denied { error, description, state } => {
            strip_nulls(json!({"error": error, "errorDescription": description, "state": state}))
        }
    };
    let completed = client.call("cloud/link/complete", params).await;
    let page = match &completed {
        Ok(_) => Page::SignedIn,
        Err(e) if e.data.as_ref().is_some_and(|d| d["reason"] == "LINK_DENIED") => Page::Cancelled,
        Err(_) => Page::Failed,
    };
    arrived.answer(page).await;
    Ok(completed?)
}

/// Resolves when stdin closes, which happens however a parent that holds
/// it ends.
async fn stdin_closed() {
    let _ = tokio::task::spawn_blocking(|| {
        use std::io::Read as _;
        let mut buf = [0u8; 256];
        let mut stdin = std::io::stdin();
        while matches!(stdin.read(&mut buf), Ok(n) if n > 0) {}
    })
    .await;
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

/// `("trusted" | "untrusted" | "unsigned", key)`.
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
        InstancesCmd::Update { instance, config } => {
            let params = json!({"instance": instance, "config": json_object(&config)?});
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
