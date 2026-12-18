//! Install and manage the user service.

use portos_config::Home;
use portos_runtime::ipc;
use serde_json::{Value, json};

use crate::{
    exit::{self, Failure},
    output::Out,
    service,
};

pub(super) fn service_definition(home: &Home) -> Result<service::Definition, Failure> {
    let unsupported = |e: String| Failure::new(exit::FAILURE, e);
    let exe = std::env::current_exe().map_err(|e| unsupported(format!("cannot find the portos executable: {e}")))?;
    let root = std::path::absolute(home.root()).map_err(|e| unsupported(format!("{}: {e}", home.root().display())))?;
    let dirs = service::UserDirs::current().map_err(unsupported)?;
    service::definition(std::env::consts::OS, &exe, &root, &dirs).map_err(unsupported)
}

fn commands_json(commands: &[Vec<String>]) -> Value {
    json!(commands.iter().map(|c| c.join(" ")).collect::<Vec<_>>())
}

pub(super) async fn service_install(home: &Home, out: Out, dry_run: bool) -> Result<(), Failure> {
    let d = service_definition(home)?;
    let report = json!({"definition": d.path.display().to_string(), "commands": commands_json(&d.load), "dryRun": dry_run});
    if dry_run {
        show_service_install(&d, out, report);
        return Ok(());
    }
    let migrate = std::fs::read(&d.path).is_ok_and(|contents| d.is_legacy(&contents));
    if migrate {
        migrate_definition(&d, service::run, async |unloaded| {
            if unloaded {
                wait_for_daemon_stop(home).await?;
            }
            ensure_daemon_stopped(home).await
        })
        .await?;
    } else {
        install_definition(home, &d).await?;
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

async fn install_definition(home: &Home, d: &service::Definition) -> Result<(), Failure> {
    ensure_daemon_stopped(home).await?;
    if cfg!(windows) {
        let portosw = std::env::current_exe()?.with_file_name("portosw.exe");
        if !portosw.is_file() {
            return Err(Failure::new(exit::FAILURE, format!("{} is missing; it came in the archive beside portos.exe", portosw.display())));
        }
    }
    save_definition(d)?;
    load_definition(d, service::run)
}

async fn ensure_daemon_stopped(home: &Home) -> Result<(), Failure> {
    // The service would fail to start while another daemon owns the home.
    if let Ok(Some(peer)) = ipc::connect(home).await {
        peer.close().await;
        return Err(Failure::new(
            exit::HOME_BUSY,
            "a daemon is already running for this home; stop it with `portos stop`, then install the service",
        ));
    }
    Ok(())
}

fn load_definition(d: &service::Definition, mut run: impl FnMut(&[String]) -> Result<(), String>) -> Result<(), Failure> {
    for command in &d.load {
        run(command).map_err(|error| {
            Failure::new(
                exit::FAILURE,
                format!("{error}\nThe definition is in {}; remove it with `portos service uninstall`.", d.path.display()),
            )
        })?;
    }
    Ok(())
}

fn save_definition(d: &service::Definition) -> Result<(), Failure> {
    portos_config::atomic_write(&d.path, &d.bytes()).map_err(|error| {
        exit::service_definition_unwritable(format!("cannot write the service definition at {}: {error}", d.path.display()))
    })
}

fn show_service_install(d: &service::Definition, out: Out, report: Value) {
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
}

/// Asks the daemon for this home to stop and waits until it has. Ending
/// the Windows task stops only `portosw`, not the daemon it started.
pub(super) async fn stop_daemon(home: &Home) -> Result<(), Failure> {
    let Ok(Some(peer)) = ipc::connect(home).await else { return Ok(()) };
    let stopped = peer.request("daemon/stop", Value::Null, Some(std::time::Duration::from_secs(30))).await;
    peer.close().await;
    if let Err(e) = stopped {
        return Err(Failure::new(exit::HOME_BUSY, format!("cannot stop the running daemon: {e:?}")));
    }
    wait_for_daemon_stop(home).await
}

/// Keep the registered job running until its replacement is safely on disk.
pub(super) async fn migrate_definition(
    definition: &service::Definition,
    mut run: impl FnMut(&[String]) -> Result<(), String>,
    before_load: impl AsyncFnOnce(bool) -> Result<(), Failure>,
) -> Result<(), Failure> {
    save_definition(definition)?;
    before_load(unload(definition, &mut run)).await?;
    load_definition(definition, run)
}

pub(super) fn unload(definition: &service::Definition, mut run: impl FnMut(&[String]) -> Result<(), String>) -> bool {
    let mut unloaded = true;
    for command in &definition.unload {
        if let Err(error) = run(command) {
            // A service can have a definition without being loaded.
            tracing::warn!("{error}");
            unloaded = false;
        }
    }
    unloaded
}

pub(super) async fn wait_for_daemon_stop(home: &Home) -> Result<(), Failure> {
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

pub(super) async fn service_uninstall(home: &Home, out: Out, dry_run: bool) -> Result<(), Failure> {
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

#[cfg(test)]
#[allow(clippy::unwrap_used)] // Fixture setup and service results must succeed.
mod tests {
    use super::*;

    fn legacy_agent(home: &portos_testkit::TestHome) -> (service::Definition, Vec<u8>) {
        let dirs = service::UserDirs { home: home.path().into(), config_home: None, uid: Some("501".into()), user: None };
        let definition = service::definition("macos", "/usr/local/bin/portos".as_ref(), "/Users/test/PortOS".as_ref(), &dirs).unwrap();
        let legacy = definition.contents.replace(
            "</dict>\n</plist>",
            "<key>StandardOutPath</key>\n  <string>/Users/test/PortOS/logs/daemon.log</string>\n  <key>StandardErrorPath</key>\n  <string>/Users/test/PortOS/logs/daemon.log</string>\n</dict>\n</plist>",
        ).into_bytes();
        assert!(definition.is_legacy(&legacy));
        portos_config::atomic_write(&definition.path, &legacy).unwrap();
        (definition, legacy)
    }

    #[tokio::test]
    async fn launch_agent_migration_saves_the_replacement_before_unloading() {
        let home = portos_testkit::TestHome::new();
        let (definition, _) = legacy_agent(&home);
        let mut commands = Vec::new();
        let waited = std::cell::Cell::new(false);
        migrate_definition(
            &definition,
            |command| {
                assert_eq!(std::fs::read(&definition.path).unwrap(), definition.bytes());
                if command == definition.load[0] {
                    assert!(waited.get(), "the replacement should load after the old daemon exits");
                }
                commands.push(command.to_vec());
                Ok(())
            },
            async |unloaded| {
                assert!(unloaded);
                waited.set(true);
                Ok(())
            },
        )
        .await
        .unwrap();
        assert_eq!(commands, [definition.unload, definition.load].concat());
        assert!(waited.get());
    }

    #[tokio::test]
    async fn a_blocked_launch_agent_migration_keeps_the_old_definition_and_job() {
        let home = portos_testkit::TestHome::new();
        let (definition, legacy) = legacy_agent(&home);
        // Block the same-directory temporary write while leaving the registered plist readable.
        let name = definition.path.file_name().unwrap().to_str().unwrap();
        std::fs::create_dir(definition.path.with_file_name(format!(".{name}.tmp-{}", std::process::id()))).unwrap();
        let mut ran = false;
        let waited = std::cell::Cell::new(false);
        let failure = migrate_definition(
            &definition,
            |_| {
                ran = true;
                Ok(())
            },
            async |_| {
                waited.set(true);
                Ok(())
            },
        )
        .await
        .unwrap_err();
        assert_eq!(failure.code, exit::FAILURE);
        assert_eq!(failure.error.unwrap()["reason"], "SERVICE_DEFINITION_UNWRITABLE");
        assert_eq!(std::fs::read(&definition.path).unwrap(), legacy);
        assert!(!ran && !waited.get());
    }
}
