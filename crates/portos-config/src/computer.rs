//! Apply a user's explicit app selection without changing desktop, cloud,
//! display, plugin trust or unrelated instance settings.
use std::{collections::HashSet, fs, io, path::Path};

use toml_edit::{Array, DocumentMut, table, value};

use crate::{
    DesiredInstance, DesiredState, Home, atomic_write, bundled_plugin, install_plugin, load_config, load_snapshot,
    model::{LifecycleMode, RuntimeKind, SCHEMA_VERSION},
    read_plugin, signing,
};

const PLUGIN: &str = "computer-use";

#[derive(Debug, thiserror::Error)]
pub enum ComputerAccessError {
    #[error("Choose 1 to 64 different application IDs. Wildcards, paths and commands are not accepted.")]
    InvalidApps,
    #[error("Desktop control is disabled in portos.toml. The desktop master switch was left off.")]
    Disabled,
    #[error("Install a Port OS build that includes the native computer-use plugin.")]
    MissingBundle,
    #[error("Check this profile with 'portos config validate' before changing computer access.")]
    InvalidConfig,
    #[error("This profile has a different computer-use setup. Check its instances and MCP permissions before changing access.")]
    Conflict,
    #[error("Could not update the computer access files. Check the profile's file permissions.")]
    Write,
    #[error("Could not restore the application list. Check the instance and MCP settings before trying again.")]
    Restore,
}
use ComputerAccessError as Error;

impl From<io::Error> for Error {
    fn from(_: io::Error) -> Self {
        Self::Write
    }
}

/// Bare application identities only. The backend resolves them by exact ID.
#[must_use]
pub fn valid_app_ids(apps: &[String]) -> bool {
    let mut seen = HashSet::new();
    (1..=64).contains(&apps.len())
        && apps.iter().all(|id| {
            id.len() <= 255
                && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
                && id.bytes().all(|b| b.is_ascii_alphanumeric() || b"._-+".contains(&b))
                && seen.insert(id)
        })
}

/// Never choose between multiple computer-use instances for the user.
pub fn computer_instance(state: &DesiredState) -> Result<Option<&DesiredInstance>, Error> {
    let mut matches = state.instances.values().filter(|i| i.spec.instance.plugin == PLUGIN);
    let instance = matches.next();
    if matches.next().is_some() { Err(Error::Conflict) } else { Ok(instance) }
}

/// An empty list revokes MCP access only. A nonempty list replaces the
/// app grant and enables the selected instance for all local MCP clients.
pub fn set_computer_access(home: &Home, apps: &[String]) -> Result<(), Error> {
    if !apps.is_empty() && !valid_app_ids(apps) {
        return Err(Error::InvalidApps);
    }
    let config = home.config_file();
    let _config = crate::dev_trust::lock_config(&config, || {})?;
    let _instances = crate::instances::edit_lock(home).map_err(|_| Error::Write)?;
    let original = fs::read_to_string(&config)?;
    let settings = load_config(home).map_err(|_| Error::InvalidConfig)?;
    let mut doc: DocumentMut = original.parse().map_err(|_| Error::InvalidConfig)?;
    let changed = crate::edit::edit_bool_value(&mut doc, "mcp", "allow_computer_use", !apps.is_empty()).ok_or(Error::InvalidConfig)?;
    // Off must work even when the desktop is disabled, the bundle is
    // missing or another instance can no longer be loaded.
    if apps.is_empty() {
        if changed {
            atomic_write(&config, doc.to_string().as_bytes())?;
        }
        return Ok(());
    }
    if !settings.desktop.enabled {
        return Err(Error::Disabled);
    }
    let state = load_snapshot(home).map_err(|_| Error::InvalidConfig)?;
    let existing = computer_instance(&state)?;
    let id = existing.map_or(PLUGIN, |i| &i.spec.instance.id);
    if settings.mcp.computer_use_instance.as_deref().is_some_and(|scope| scope != id) {
        return Err(Error::Conflict);
    }
    if changed && settings.mcp.computer_use_instance.is_none() {
        doc["mcp"]["computer_use_instance"] = value(id);
    }
    let new_path = home.instances_dir().join(format!("{id}.toml"));
    let path = existing.map_or(new_path.as_path(), |i| i.file.as_path());
    if existing.is_none() && (state.instances.contains_key(id) || path.try_exists()?) {
        return Err(Error::Conflict);
    }
    let release = bundled_plugin(PLUGIN).ok_or(Error::MissingBundle)?;
    let version = ensure_native(home, &release, existing)?;
    let previous = existing.map(|_| fs::read_to_string(path)).transpose()?;
    let mut instance = if let Some(text) = previous.as_deref() {
        text.parse::<DocumentMut>().map_err(|_| Error::InvalidConfig)?
    } else {
        let mut new = DocumentMut::new();
        new["schema_version"] = value(i64::from(SCHEMA_VERSION));
        new["instance"] = table();
        new["instance"]["id"] = value(id);
        new["instance"]["plugin"] = value(PLUGIN);
        new["instance"]["version"] = value(version);
        new["config"] = table();
        new["config"]["backend"] = value("native");
        new
    };
    let cfg = instance.entry("config").or_insert_with(table).as_table_like_mut().ok_or(Error::InvalidConfig)?;
    cfg.insert("allowed_apps", value(apps.iter().map(String::as_str).collect::<Array>()));
    let next = instance.to_string();
    crate::load::check_instance(home, path, &next).map_err(|_| Error::InvalidConfig)?;
    save_grant(path, previous.as_deref(), &next, &config, changed.then(|| doc.to_string()).as_deref())
}

fn save_grant(path: &Path, previous: Option<&str>, next: &str, config: &Path, settings: Option<&str>) -> Result<(), Error> {
    // Publish the narrow list before opening MCP. Restore the previous file
    // if the second rename fails. A copied plugin alone grants no access.
    let changed = previous != Some(next);
    if changed {
        atomic_write(path, next.as_bytes())?;
    }
    if settings.is_some_and(|s| atomic_write(config, s.as_bytes()).is_err()) {
        if changed {
            match previous {
                Some(text) => atomic_write(path, text.as_bytes()),
                None => fs::remove_file(path),
            }
            .map_err(|_| Error::Restore)?;
        }
        return Err(Error::Write);
    }
    Ok(())
}

fn ensure_native(home: &Home, release: &Path, existing: Option<&DesiredInstance>) -> Result<String, Error> {
    let bundle = read_plugin(release, &[]).map_err(|_| Error::MissingBundle)?;
    let manifest = bundle.manifest;
    if manifest.plugin.id != PLUGIN
        || manifest.runtime.kind != RuntimeKind::Native
        || !manifest.permissions.desktop
        || manifest.runtime.executable.as_deref() != Some("bin/portos-computer-use-worker")
        || (cfg!(target_os = "macos") && !release.join("bin/portos-mac-backend").is_file())
    {
        return Err(Error::MissingBundle);
    }
    let version = manifest.plugin.version;
    if let Some(i) = existing
        && (!i.spec.instance.enabled
            || i.spec.instance.version != version
            || i.spec.lifecycle.mode == LifecycleMode::Manual
            || i.spec.cloud.publish
            || i.config.get("backend").is_some_and(|v| v != "native")
            || i.config["allow_display_capture"] == true
            || i.config.get("display_grant").is_some_and(|v| v != "off"))
    {
        return Err(Error::Conflict);
    }
    let installed = home.plugin_dir(PLUGIN, &version);
    if !installed.try_exists()? {
        install_plugin(home, release, false).map_err(|_| Error::Write)?;
    }
    if !matches!((signing::statement(release),signing::statement(&installed)),(Ok(a),Ok(b)) if a == b) {
        return Err(Error::Conflict);
    }
    Ok(version)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_failed_mcp_write_never_leaves_the_new_grant() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("instance.toml");
        let config = dir.path().join("portos.toml");
        // A directory cannot be replaced by an atomic file rename.
        fs::create_dir(&config).unwrap();
        for previous in [None, Some("previous grant")] {
            if let Some(old) = previous {
                fs::write(&path, old).unwrap();
            }
            assert!(matches!(save_grant(&path, previous, "new grant", &config, Some("enabled")), Err(Error::Write)));
            assert_eq!(fs::read_to_string(&path).ok().as_deref(), previous);
        }
    }
}
