//! CLI commands that check for, install or roll back a Port OS update.

use std::path::{Path, PathBuf};

use portos_config::Home;
use portos_runtime::ipc;
use serde_json::{Value, json};

use crate::exit::{self, Failure};
use crate::output::Out;
use crate::{service, update};

use super::system::{migrate_definition, service_definition, stop_daemon, unload, wait_for_daemon_stop};

/// The trusted release keys, saying so when they are the development test trust.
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

pub(super) async fn update_check(home: &Home, out: &Out, url: Option<String>) -> Result<(), Failure> {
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
    let restart = service_definition(home).ok().and_then(|d| {
        let existing = std::fs::read(&d.path).ok()?;
        let migrate = d.is_legacy(&existing);
        (migrate || existing == d.bytes()).then_some((d, migrate))
    });
    let restarted = match &restart {
        Some((d, migrate)) => {
            let failed =
                |e: String| Failure::new(exit::FAILURE, format!("{done}, but restarting the service failed: {e}; restart it yourself"));
            if cfg!(windows) {
                stop_daemon(home).await.map_err(|f| failed(f.message))?;
            }
            if *migrate {
                migrate_definition(d, service::run, async |unloaded| {
                    if unloaded {
                        wait_for_daemon_stop(home).await?;
                    }
                    Ok(())
                })
                .await
                .map_err(|mut failure| {
                    let restart_error = failed(failure.message);
                    failure.code = restart_error.code;
                    failure.message = restart_error.message;
                    failure
                })?;
            } else {
                unload(d, service::run);
                d.load.iter().try_for_each(|c| service::run(c)).map_err(failed)?;
            }
            true
        }
        None => false,
    };
    let daemon_running = !restarted && matches!(ipc::connect(home).await, Ok(Some(_)));
    Ok((restarted, daemon_running))
}

pub(super) async fn update_rollback(home: &Home, out: &Out, dry_run: bool) -> Result<(), Failure> {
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

fn report_without_install(out: Out, report: &Value, v: &update::Verified, exe: &Path, source: &str) {
    let running = env!("CARGO_PKG_VERSION");
    if out.json {
        out.value(report);
    } else if v.current {
        println!("portos {running} is already the version in {source}.");
    } else {
        println!("Would update {} from {running} to {} ({} from {source}).", exe.display(), v.version, v.archive.display());
    }
}

pub(super) async fn self_update(home: &Home, out: Out, from: Option<PathBuf>, url: Option<String>, dry_run: bool) -> Result<(), Failure> {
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
        report_without_install(out, &report, &v, &exe, &source);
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
