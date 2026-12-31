//! Provision the versioned Wifedive release before the daemon applies it.

use std::fs::{self, File, OpenOptions};
use std::path::{Path, PathBuf};

use portos_config::{
    Home, InstanceEditError, atomic_write, create_instance, default_droid_voice, droid_instance, find_instance, install_plugin,
    model::InstanceFile, read_plugin, refresh_plugin_copy, repin_instance, signing::statement,
};
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::json;

use super::TARGET;
use crate::output::Out;

// The release tool extends this catalog only after verifying the previous Windows archive.
const BUNDLE_HISTORY: &str = include_str!("../../../../packaging/windows/wifedive-history.json");

pub(super) fn run(home: &Home, out: Out) -> Result<(), RpcError> {
    let package = bundle()?;
    let computer = portos_config::refresh_computer_bundle(home, || portos_runtime::HomeLock::try_acquire(home).ok())
        .map_err(|e| failed(&e.to_string()))?;
    let Some(bundle) = package else {
        // The macOS packages ship the droid without the Skydive plugin.
        let changed = (cfg!(target_os = "macos") && mac_droid(home, DroidAction::Refresh)?) || computer;
        out.value(&json!({"configured": false, "changed": changed, "defaultVoice": false}));
        return Ok(());
    };
    let _lock = provision_lock(home)?;
    let (changed, default_voice) = provision(home, &bundle, BUNDLE_HISTORY)?;
    // The droid draws the call controls: a rebuilt agent release under the same version must
    // replace the installed copy too, not only on the first run.
    let changed = refresh_bundled_droid(home, &bundle) || changed || computer;
    let version = current_instance(home)?.ok_or_else(|| failed("Could not read the configured wifedive version."))?.instance.version;
    out.value(&json!({"configured": true, "changed": changed, "defaultVoice": default_voice, "version": version}));
    Ok(())
}

#[derive(Clone, Copy)]
enum DroidAction {
    Record,
    Refresh,
}

/// Tray startup can run bundled setup before the droid exists. Record the
/// exact installed files immediately after creating the bundled instance,
/// even when a running daemon performed the creation. Never replace files here.
pub(crate) fn record_droid_install(home: &Home) -> Result<(), RpcError> {
    if cfg!(target_os = "macos") {
        mac_droid(home, DroidAction::Record)?;
    }
    Ok(())
}

/// Reconcile rebuilds under the same version without running agent setup,
/// which would also edit the user's instance. Older installs have no receipt,
/// so a mismatch there needs an explicit choice to replace the release.
fn mac_droid(home: &Home, action: DroidAction) -> Result<bool, RpcError> {
    let Some(bundle) = portos_config::bundled_plugin("agent") else { return Ok(false) };
    let invalid = || failed("The bundled droid release is incomplete or invalid.");
    let plugin = read_plugin(&bundle, &[]).map_err(|_| invalid())?;
    if plugin.manifest.plugin.id != "agent" {
        return Err(invalid());
    }
    let version = &plugin.manifest.plugin.version;
    let installed = home.plugin_dir("agent", version);
    let exe = std::env::current_exe().and_then(fs::canonicalize).map_err(|_| invalid())?;
    let repair = || {
        let quote = |path: &Path| format!("'{}'", path.display().to_string().replace('\'', "'\\''"));
        failed(&format!(
            "Could not verify the installed droid as a copy of this package. To replace it with the bundled droid, quit Wifedive, \
             stop this profile's daemon and run {} --home {} agent setup",
            quote(&exe),
            quote(home.root()),
        ))
    };
    let _provision = provision_lock(home)?;
    let owner = portos_runtime::HomeLock::try_acquire(home);
    let instance = droid_instance(home).map_err(|e| failed(&e.to_string()))?;
    if let Some(pin) = &instance {
        if !pin.instance.enabled || pin.instance.version != *version {
            return Ok(false);
        }
    } else if !installed.try_exists().map_err(|_| repair())? {
        return Ok(false);
    }
    if home.plugins_dir().is_symlink() || home.plugins_dir().join("agent").is_symlink() || installed.is_symlink() {
        return Err(repair());
    }
    let contents = statement(&bundle).map_err(|_| invalid())?;
    let actual = statement(&installed).map_err(|_| repair())?;
    let changed = actual != contents;
    let same_install = instance
        .as_ref()
        .and_then(|pin| pin.config.get("portos_path"))
        .and_then(toml::Value::as_str)
        .and_then(|path| fs::canonicalize(path).ok())
        .as_ref()
        == Some(&exe);
    // The signature is deliberately outside the statement. A signed
    // release may have been supplied independently by the user.
    if !same_install || installed.join(portos_config::signing::SIGNATURE_FILE).try_exists().map_err(|_| repair())? {
        return if changed { Err(repair()) } else { Ok(false) };
    }
    let receipt = home.state_dir().join("bundled-agent").join(version);
    let path = exe.to_str().ok_or_else(invalid)?;
    let record = |files: &str| json!({"portos": path, "statement": files}).to_string();
    let known = fs::read_to_string(&receipt).ok();
    if changed && (matches!(action, DroidAction::Record) || known != Some(record(&actual))) {
        return Err(repair());
    }
    let _owner = match owner {
        Ok(lock) => Some(lock),
        Err(portos_runtime::LockError::Busy(_)) if !changed && matches!(action, DroidAction::Record) => None,
        Err(portos_runtime::LockError::Busy(_)) if !changed => return Ok(false),
        Err(_) => return Err(failed("Quit Wifedive and stop this profile's daemon before updating the droid. Then retry Wifedive.")),
    };
    if changed {
        install_plugin(home, &bundle, true).map_err(|_| repair())?;
    }
    let current = record(&contents);
    if known.as_ref() != Some(&current) {
        atomic_write(&receipt, current.as_bytes()).map_err(|_| failed("Could not record the installed droid bundle."))?;
    }
    Ok(changed)
}

fn bundle() -> Result<Option<PathBuf>, RpcError> {
    let missing = || failed("Could not find the bundled wifedive release.");
    let exe = std::env::current_exe().map_err(|_| missing())?;
    for dir in portos_config::bundled_plugin_dirs_beside(&exe) {
        let candidate = dir.join(TARGET);
        if candidate.try_exists().map_err(|_| missing())? {
            return Ok(Some(candidate));
        }
    }
    // Both Windows packages ship a README beside the binaries. The MSI also has the managed marker.
    let packaged = cfg!(windows) && exe.parent().is_some_and(|dir| dir.join("README.md").is_file() || dir.join("portos.managed").is_file());
    if packaged { Err(missing()) } else { Ok(None) }
}

fn provision_lock(home: &Home) -> Result<File, RpcError> {
    let error = || failed("Could not lock wifedive provisioning.");
    let dir = home.state_dir();
    fs::create_dir_all(&dir).map_err(|_| error())?;
    let lock = OpenOptions::new().write(true).create(true).truncate(false).open(dir.join("tray-wifedive.lock")).map_err(|_| error())?;
    lock.lock().map_err(|_| error())?;
    Ok(lock)
}

fn provision(home: &Home, bundle: &Path, history: &str) -> Result<(bool, bool), RpcError> {
    let invalid = || failed("The bundled wifedive release is incomplete or invalid.");
    let plugin = read_plugin(bundle, &[]).map_err(|_| invalid())?;
    if plugin.manifest.plugin.id != TARGET {
        return Err(invalid());
    }
    let version = plugin.manifest.plugin.version;
    let contents = statement(bundle).map_err(|_| invalid())?;
    let current = current_instance(home)?;
    if let Some(pin) = &current {
        if pin.instance.plugin != TARGET {
            return Err(failed("The wifedive instance ID belongs to a different plugin."));
        }
        if !managed_pin(home, &pin.instance.version, &version, &contents, history)? {
            return Ok((false, false));
        }
    }
    let installed = install(home, bundle, &version, &contents)?;
    if let Some(pin) = &current {
        let repinned = repin_instance(home, TARGET, TARGET, &pin.instance.version, &version)
            .map_err(|_| failed("Could not update the bundled wifedive version pin."))?;
        let (voice_changed, default_voice) = pending_droid_voice(home, bundle)?;
        return Ok((installed || repinned || voice_changed, default_voice));
    }
    let marker = voice_marker(home);
    let voice_error = || failed("Could not record the droid's first-run voice state.");
    if !marker.try_exists().map_err(|_| voice_error())? {
        atomic_write(&marker, b"creating").map_err(|_| voice_error())?;
    }
    // A new install does not record calls (Record calls in Settings is off); an existing instance keeps what it has.
    create_instance(home, TARGET, TARGET, &version, &json!({"record": false}))
        .map_err(|_| failed("Could not create the wifedive instance."))?;
    Ok((true, pending_droid_voice(home, bundle)?.1))
}

fn pending_droid_voice(home: &Home, bundle: &Path) -> Result<(bool, bool), RpcError> {
    let marker = voice_marker(home);
    let state = match fs::read(&marker) {
        Ok(state) => state,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok((false, false)),
        Err(_) => return Err(failed("Could not read the droid's first-run voice state.")),
    };
    if state == b"done" {
        return Ok((false, false));
    }
    let absent = droid_instance(home).map_err(|e| failed(&e.to_string()))?.is_none();
    let changed = match (state.as_slice(), absent) {
        (b"creating", false) => {
            // An upgrade can leave an earlier build of the droid's release, under the same version,
            // whose settings do not know this voice yet: bring in the bundled copy first.
            if !refresh_droid(home, bundle) {
                return Ok((false, false));
            }
            match default_droid_voice(home) {
                Ok(changed) => changed,
                // The droid's release still refuses the voice: leave the default for a later start.
                Err(InstanceEditError::Invalid(_)) => return Ok((false, false)),
                Err(_) => return Err(failed("Could not set the droid's voice to wifedive.")),
            }
        }
        (b"creating", true) => {
            atomic_write(&marker, b"pending").map_err(|_| failed("Could not record the droid's first-run voice state."))?;
            return Ok((false, true));
        }
        (b"pending", true) => return Ok((false, true)),
        (b"pending", false) => false,
        _ => return Err(failed("The droid's first-run voice state is invalid.")),
    };
    finish_voice_default(home)?;
    Ok((changed, false))
}

/// Whether the droid's installed release matches the agent release bundled beside `bundle`,
/// after replacing an earlier build of the same version. False while a running droid holds its files.
fn refresh_droid(home: &Home, bundle: &Path) -> bool {
    let Some(agent) = bundle.parent().map(|plugins| plugins.join("agent")).filter(|agent| agent.join("plugin.toml").is_file()) else {
        return true;
    };
    refresh_plugin_copy(home, &agent).is_ok()
}

/// Whether a rebuilt agent release bundled beside `bundle` replaced the installed copy. A release
/// that is not installed, or whose files a running droid holds, is left for a later start.
fn refresh_bundled_droid(home: &Home, bundle: &Path) -> bool {
    let Some(agent) = bundle.parent().map(|plugins| plugins.join("agent")).filter(|agent| agent.join("plugin.toml").is_file()) else {
        return false;
    };
    match refresh_plugin_copy(home, &agent) {
        Ok(replaced) => replaced,
        Err(e) => {
            tracing::warn!("wifedive setup: the bundled droid release could not replace the installed copy: {e}");
            false
        }
    }
}

pub(crate) fn finish_voice_default(home: &Home) -> Result<(), RpcError> {
    atomic_write(&voice_marker(home), b"done").map_err(|_| failed("Could not record the droid's first-run voice state."))
}

fn voice_marker(home: &Home) -> PathBuf {
    home.state_dir().join("tray-wifedive-voice-default")
}

/// Before pointing the droid at Skydive, check the saved route and its
/// installed worker. If the daemon is up the caller also checks its live route.
pub(crate) fn require_route(home: &Home) -> Result<(), RpcError> {
    if let Some(file) = current_instance(home)? {
        let pin = &file.instance;
        if pin.id == TARGET && pin.plugin == TARGET && pin.enabled && home.plugin_dir(TARGET, &pin.version).join("plugin.toml").is_file() {
            return Ok(());
        }
    }
    Err(RpcError::new(error_codes::UNAVAILABLE, "Install and enable the Wifedive plugin before selecting Skydive.")
        .with_data("reason", json!("WIFEDIVE_NOT_AVAILABLE")))
}

fn current_instance(home: &Home) -> Result<Option<InstanceFile>, RpcError> {
    let invalid = || failed("Could not read the wifedive instance configuration.");
    let Some(file) = find_instance(home, TARGET).map_err(|_| invalid())? else { return Ok(None) };
    let text = fs::read_to_string(file).map_err(|_| invalid())?;
    toml::from_str(&text).map(Some).map_err(|_| invalid())
}

fn managed_pin(home: &Home, pinned: &str, bundled: &str, contents: &str, history: &str) -> Result<bool, RpcError> {
    let receipt = home.wifedive_bundle_receipt(pinned).ok_or_else(|| failed("The wifedive version pin is invalid."))?;
    let installed = home.plugin_dir(TARGET, pinned);
    let recorded = match fs::read_to_string(receipt) {
        Ok(known) => Some(known),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => None,
        Err(_) => return Err(failed("Could not read the installed wifedive bundle receipt.")),
    };
    let exists = installed.try_exists().map_err(|_| failed("Could not read the pinned wifedive release."))?;
    let actual = exists.then(|| statement(&installed).ok()).flatten();
    let Some(actual) = actual else { return Ok(!exists && recorded.is_some()) };
    if (pinned == bundled && actual == contents) || recorded.as_ref() == Some(&actual) {
        return Ok(true);
    }
    // Each embedded statement covers every file, including the manifest declaring the old version.
    if pinned == bundled
        || recorded.is_some()
        || !read_plugin(&installed, &[])
            .is_ok_and(|release| release.manifest.plugin.id == TARGET && release.manifest.plugin.version == pinned)
    {
        return Ok(false);
    }
    let history: std::collections::BTreeMap<String, Vec<String>> =
        serde_json::from_str(history).map_err(|_| failed("Could not read the bundled wifedive release history."))?;
    Ok(history.get(pinned).is_some_and(|statements| statements.contains(&actual)))
}

fn install(home: &Home, bundle: &Path, version: &str, contents: &str) -> Result<bool, RpcError> {
    let installed = home.plugin_dir(TARGET, version);
    let current = statement(&installed).ok();
    let matches = current.as_deref() == Some(contents);
    if !matches {
        // Never replace a release the daemon may be using. A rebuilt bundle at the same version may
        // replace only the copy this setup recorded, and only while no runtime owns the home.
        let receipt = home.wifedive_bundle_receipt(version);
        let ours = current.is_some() && receipt.and_then(|r| fs::read_to_string(r).ok()) == current;
        let owner = ours.then(|| portos_runtime::HomeLock::try_acquire(home).ok()).flatten();
        install_plugin(home, bundle, owner.is_some())
            .map_err(|_| failed("Could not install the bundled wifedive release. An updated bundle needs a new plugin version."))?;
        drop(owner);
    }
    let receipt = home.wifedive_bundle_receipt(version).ok_or_else(|| failed("The bundled wifedive version is invalid."))?;
    if !fs::read_to_string(&receipt).is_ok_and(|known| known == contents) {
        let error = || failed("Could not record the installed wifedive bundle.");
        fs::create_dir_all(receipt.parent().ok_or_else(error)?).map_err(|_| error())?;
        atomic_write(&receipt, contents.as_bytes()).map_err(|_| error())?;
    }
    Ok(!matches)
}

fn failed(message: &str) -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, message)
        .with_data("type", "UNAVAILABLE".into())
        .with_data("reason", "WIFEDIVE_SETUP_FAILED".into())
}

#[cfg(test)]
mod tests;
