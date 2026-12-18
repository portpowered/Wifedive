//! Installed plugin releases: listing them (`portos plugin list`,
//! `plugins/list`), installing one (`portos plugin install`,
//! `plugins/install`) and removing one (`portos plugin remove`,
//! `plugins/remove`).

use std::path::{Path, PathBuf};

use serde_json::{Value, json};

use crate::{Home, InstalledPlugin, SignatureStatus, Trust, TrustState, read_plugin};

/// Every release under `plugins/`, checked against the home's trusted
/// keys and the plugins bundled with this executable: `{id, version, name,
/// signature, key, trust, path}`, or `{id, version, error, path}` for one
/// that does not load. `trust` is a [`TrustState`] label. Directories left by an
/// interrupted install or removal (names starting with `.`) are skipped.
#[must_use]
pub fn installed_plugins(home: &Home) -> Vec<Value> {
    let mut found = Vec::new();
    let trust = Trust::of_home(home);
    let visible = |e: &std::fs::DirEntry| !e.file_name().to_string_lossy().starts_with('.');
    let Ok(ids) = std::fs::read_dir(home.plugins_dir()) else { return found };
    let mut ids: Vec<_> = ids.filter_map(Result::ok).filter(visible).collect();
    ids.sort_by_key(std::fs::DirEntry::file_name);
    for id in ids {
        let Ok(versions) = std::fs::read_dir(id.path()) else { continue };
        let mut versions: Vec<_> = versions.filter_map(Result::ok).filter(visible).collect();
        versions.sort_by_key(std::fs::DirEntry::file_name);
        for v in versions {
            found.push(match read_plugin(&v.path(), &trust.keys) {
                Ok(p) => {
                    let (signature, key) = p.signature.label();
                    json!({
                        "id": p.manifest.plugin.id,
                        "version": p.manifest.plugin.version,
                        "name": p.manifest.plugin.name,
                        "signature": signature,
                        "key": key,
                        "trust": trust.state(&p).label(),
                        "path": p.dir.display().to_string(),
                    })
                }
                Err(e) => json!({
                    "id": id.file_name().to_string_lossy(),
                    "version": v.file_name().to_string_lossy(),
                    "error": e,
                    "path": v.path().display().to_string(),
                }),
            });
        }
    }
    found
}

/// The installed releases of one plugin, as [`installed_plugins`] lists
/// them, each with `usedBy`: the instances whose file names it (applied or
/// not), so a release with none can be removed.
pub fn plugin_versions(home: &Home, id: &str) -> Result<Vec<Value>, RemovePluginError> {
    portos_domain::validate_name("plugin id", id).map_err(|e| RemovePluginError::InvalidName(e.to_string()))?;
    let mut releases: Vec<Value> = installed_plugins(home).into_iter().filter(|p| p["id"] == id).collect();
    if releases.is_empty() {
        return Err(RemovePluginError::NotInstalled { id: id.to_owned(), version: "(any version)".to_owned() });
    }
    for r in &mut releases {
        let version = r["version"].as_str().unwrap_or_default().to_owned();
        r["usedBy"] = json!(instances_using(&home.instances_dir(), id, &version)?);
    }
    Ok(releases)
}

/// Why a plugin release was not removed. Nothing was changed.
#[derive(Debug, thiserror::Error)]
pub enum RemovePluginError {
    #[error("{0}")]
    InvalidName(String),
    #[error("{id} {version} is not installed")]
    NotInstalled { id: String, version: String },
    #[error("{id} {version} is used by {}; remove or change those instances first", instances.join(", "))]
    InUse { id: String, version: String, instances: Vec<String> },
    #[error("cannot tell which plugin {} uses: {reason}; fix or remove it first", file.display())]
    Unreadable { file: PathBuf, reason: String },
    #[error("cannot remove {}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

/// Removes `plugins/<id>/<version>/` from the home, unless an instance
/// file names that release. Every instance file is read, valid or not, so
/// an edit that is not applied yet is counted too. Returns the removed
/// directory.
pub fn remove_plugin(home: &Home, id: &str, version: &str) -> Result<PathBuf, RemovePluginError> {
    portos_domain::validate_name("plugin id", id).map_err(|e| RemovePluginError::InvalidName(e.to_string()))?;
    if version.is_empty() || !crate::load::is_safe_component(version) || version.starts_with('.') {
        return Err(RemovePluginError::InvalidName(format!("invalid plugin version {version:?}")));
    }
    let dir = home.plugin_dir(id, version);
    if !dir.join("plugin.toml").is_file() {
        return Err(RemovePluginError::NotInstalled { id: id.to_owned(), version: version.to_owned() });
    }
    let instances = instances_using(&home.instances_dir(), id, version)?;
    if !instances.is_empty() {
        return Err(RemovePluginError::InUse { id: id.to_owned(), version: version.to_owned(), instances });
    }
    // Move it aside first, so a failure part-way never leaves a release
    // that looks installed but is missing files.
    let parent = dir.parent().unwrap_or(&dir).to_path_buf();
    let doomed = parent.join(format!(".{version}.removing"));
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| RemovePluginError::Io { path, source }
    };
    let _ = std::fs::remove_dir_all(&doomed);
    std::fs::rename(&dir, &doomed).map_err(io(&dir))?;
    std::fs::remove_dir_all(&doomed).map_err(io(&doomed))?;
    // The plugin's directory goes too once no release is left.
    let _ = std::fs::remove_dir(&parent);
    Ok(dir)
}

/// Why [`install_plugin`] installed nothing.
#[derive(Debug, thiserror::Error)]
pub enum InstallPluginError {
    /// The source is not a plugin release that loads and verifies.
    #[error("{}: {reason}", path.display())]
    Invalid { path: PathBuf, reason: String },
    #[error("{id} {version} is already installed")]
    Exists { id: String, version: String },
    #[error("cannot install into {}: {source}", path.display())]
    Io { path: PathBuf, source: std::io::Error },
}

/// A release [`install_plugin`] installed.
#[derive(Debug)]
pub struct InstalledRelease {
    pub id: String,
    pub version: String,
    pub path: PathBuf,
    pub signature: SignatureStatus,
    /// Whether instances may use it, with this home's `[plugins]` settings.
    pub trust: TrustState,
}

/// Copies the plugin release in `from` (a directory holding
/// `plugin.toml`) to `plugins/<id>/<version>/`. It must load and verify
/// as [`read_plugin`] checks it against the home's trusted keys; whether an
/// unsigned or untrusted release may run is decided when an instance uses
/// it. A release with the same version is replaced only with `force`. The
/// copy is checked again before it is moved into place, and a replaced
/// release is moved aside first, so a failure never leaves a release that
/// looks installed but is partly copied or partly deleted.
pub fn install_plugin(home: &Home, from: &Path, force: bool) -> Result<InstalledRelease, InstallPluginError> {
    let mut trust = Trust::of_home(home);
    let invalid = |path: &Path| {
        let path = path.to_path_buf();
        move |reason: String| InstallPluginError::Invalid { path, reason }
    };
    let io = |path: &Path| {
        let path = path.to_path_buf();
        move |source| InstallPluginError::Io { path, source }
    };
    let plugin = read_plugin(from, &trust.keys).map_err(invalid(from))?;
    let (id, version) = (plugin.manifest.plugin.id.clone(), plugin.manifest.plugin.version.clone());
    let dest = home.plugin_dir(&id, &version);
    if dest.exists() && !force {
        return Err(InstallPluginError::Exists { id, version });
    }
    if home.init().map_err(io(home.root()))? {
        trust = Trust::of_home(home);
    }
    let parent = dest.parent().unwrap_or(&dest).to_path_buf();
    std::fs::create_dir_all(&parent).map_err(io(&parent))?;
    // Copy beside the destination, then swap it in.
    let staging = parent.join(format!(".{version}.installing"));
    let _ = std::fs::remove_dir_all(&staging);
    copy_dir(from, &staging).map_err(io(&staging))?;
    let copied = read_plugin(&staging, &trust.keys).map_err(|e| invalid(&staging)(format!("the copy does not verify: {e}")));
    let copied = match copied {
        Ok(p) => p,
        Err(e) => {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(e);
        }
    };
    let replaced = parent.join(format!(".{version}.replaced"));
    if dest.exists() {
        let _ = std::fs::remove_dir_all(&replaced);
        // Fails, changing nothing, while a running worker holds a file in it
        // on Windows.
        if let Err(e) = std::fs::rename(&dest, &replaced) {
            let _ = std::fs::remove_dir_all(&staging);
            return Err(io(&dest)(e));
        }
    }
    std::fs::rename(&staging, &dest).map_err(io(&dest))?;
    let _ = std::fs::remove_dir_all(&replaced);
    let copied = InstalledPlugin { dir: dest.clone(), ..copied };
    let trust = trust.state(&copied);
    Ok(InstalledRelease { id, version, path: dest, signature: copied.signature, trust })
}

/// Replaces the home's copy of the release at `from`'s version when its
/// files differ from `from`'s: an earlier build that kept the version
/// number, left behind by an upgrade. True when it replaced the copy. A
/// version the home does not hold is left alone. On Windows this fails,
/// changing nothing, while a running worker holds a file in the copy.
pub fn refresh_plugin_copy(home: &Home, from: &Path) -> Result<bool, InstallPluginError> {
    let plugin = read_plugin(from, &[]).map_err(|reason| InstallPluginError::Invalid { path: from.to_path_buf(), reason })?;
    let installed = home.plugin_dir(&plugin.manifest.plugin.id, &plugin.manifest.plugin.version);
    if !installed.join("plugin.toml").is_file() {
        return Ok(false);
    }
    let same = matches!((crate::signing::statement(from), crate::signing::statement(&installed)), (Ok(a), Ok(b)) if a == b);
    if same {
        return Ok(false);
    }
    install_plugin(home, from, true)?;
    Ok(true)
}

/// Copies a release tree. Symbolic links are skipped: a plugin release is
/// a plain tree.
fn copy_dir(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for e in std::fs::read_dir(from)? {
        let e = e?;
        let ty = e.file_type()?;
        let target = to.join(e.file_name());
        if ty.is_dir() {
            copy_dir(&e.path(), &target)?;
        } else if ty.is_file() {
            std::fs::copy(e.path(), &target)?;
        }
    }
    Ok(())
}

/// The instance IDs (or, for a file without one, its file name) whose
/// `[instance]` names `plugin` at `version`.
fn instances_using(dir: &Path, plugin: &str, version: &str) -> Result<Vec<String>, RemovePluginError> {
    let mut issues = crate::ConfigIssues::default();
    let mut found = Vec::new();
    for file in crate::load::instance_files(dir, &mut issues) {
        let unreadable = |reason: String| RemovePluginError::Unreadable { file: file.clone(), reason };
        let text = std::fs::read_to_string(&file).map_err(|e| unreadable(e.to_string()))?;
        let value: toml::Value = toml::from_str(&text).map_err(|e| unreadable(e.message().to_owned()))?;
        let instance = value.get("instance");
        let field = |key: &str| instance.and_then(|i| i.get(key)).and_then(toml::Value::as_str);
        if field("plugin") == Some(plugin) && field("version") == Some(version) {
            let name = || file.file_name().map_or_else(String::new, |n| n.to_string_lossy().into_owned());
            found.push(field("id").map_or_else(name, str::to_owned));
        }
    }
    if let Some(issue) = issues.0.first() {
        return Err(RemovePluginError::Unreadable { file: issue.file.clone(), reason: issue.message.clone() });
    }
    Ok(found)
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use super::*;

    fn home() -> (tempfile::TempDir, Home) {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        home.init().unwrap();
        for v in ["1.0.0", "2.0.0"] {
            let release = home.plugin_dir("lamp", v);
            std::fs::create_dir_all(release.join("bin")).unwrap();
            std::fs::write(release.join("plugin.toml"), "manifest_version = 1\n").unwrap();
            std::fs::write(release.join("bin/worker"), "x").unwrap();
        }
        (dir, home)
    }

    fn instance(home: &Home, file: &str, body: &str) {
        std::fs::write(home.instances_dir().join(file), body).unwrap();
    }

    #[test]
    fn a_release_in_use_is_kept_and_an_unused_one_removed() {
        let (_d, home) = home();
        instance(&home, "a.toml", "schema_version = 1\n[instance]\nid = \"desk\"\nplugin = \"lamp\"\nversion = \"1.0.0\"\n");
        // Not valid configuration, but it still names the release.
        instance(&home, "b.toml", "[instance]\nplugin = \"lamp\"\nversion = \"1.0.0\"\nnope = 1\n");
        match remove_plugin(&home, "lamp", "1.0.0").unwrap_err() {
            RemovePluginError::InUse { instances, .. } => assert_eq!(instances, ["desk", "b.toml"]),
            e => panic!("{e}"),
        }
        assert!(home.plugin_dir("lamp", "1.0.0").join("bin/worker").is_file(), "nothing removed");

        assert_eq!(remove_plugin(&home, "lamp", "2.0.0").unwrap(), home.plugin_dir("lamp", "2.0.0"));
        assert!(!home.plugin_dir("lamp", "2.0.0").exists());
        assert!(home.plugin_dir("lamp", "1.0.0").exists());
        assert!(matches!(remove_plugin(&home, "lamp", "2.0.0"), Err(RemovePluginError::NotInstalled { .. })));

        std::fs::remove_file(home.instances_dir().join("a.toml")).unwrap();
        std::fs::remove_file(home.instances_dir().join("b.toml")).unwrap();
        remove_plugin(&home, "lamp", "1.0.0").unwrap();
        assert!(!home.plugins_dir().join("lamp").exists(), "the empty plugin directory goes too");
    }

    #[test]
    fn the_versions_of_a_plugin_say_which_instances_use_them() {
        let (_d, home) = home();
        instance(&home, "a.toml", "[instance]\nid = \"desk\"\nplugin = \"lamp\"\nversion = \"2.0.0\"\n");
        let versions = plugin_versions(&home, "lamp").unwrap();
        let used: Vec<_> = versions.iter().map(|v| (v["version"].as_str().unwrap(), v["usedBy"].clone())).collect();
        assert_eq!(used, [("1.0.0", json!([])), ("2.0.0", json!(["desk"]))]);
        assert!(matches!(plugin_versions(&home, "fan"), Err(RemovePluginError::NotInstalled { .. })));
        assert!(matches!(plugin_versions(&home, ".."), Err(RemovePluginError::InvalidName(_))));
    }

    fn release_source(dir: &Path, version: &str) -> PathBuf {
        let src = dir.join(format!("src-{}", version.replace(['/', '.'], "_")));
        std::fs::create_dir_all(src.join("bin")).unwrap();
        let manifest = format!(
            "manifest_version = 1\n[plugin]\nid = \"fan\"\nversion = \"{version}\"\nname = \"Fan\"\n\
             [protocol]\nminimum = 1\nmaximum = 1\ntransport = \"stdio-jsonrpc\"\n\
             [runtime]\nkind = \"native\"\nexecutable = \"bin/worker\"\n"
        );
        std::fs::write(src.join("plugin.toml"), manifest).unwrap();
        std::fs::write(src.join(format!("bin/worker{}", std::env::consts::EXE_SUFFIX)), "x").unwrap();
        src
    }

    #[test]
    fn an_install_that_initializes_the_home_reports_the_new_default_trust() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("home"));
        let source = release_source(dir.path(), "1.0.0");
        let release = install_plugin(&home, &source, false).unwrap();
        assert_eq!(release.trust, TrustState::AllowUnsigned);
    }

    #[test]
    fn a_release_is_installed_and_replaced_only_when_forced() {
        let (d, home) = home();
        let src = release_source(d.path(), "1.0.0");
        let installed = install_plugin(&home, &src, false).unwrap();
        assert_eq!((installed.id.as_str(), installed.version.as_str()), ("fan", "1.0.0"));
        assert_eq!(installed.path, home.plugin_dir("fan", "1.0.0"));
        assert_eq!(installed.signature.label().0, "unsigned");
        assert!(installed.path.join("plugin.toml").is_file());
        assert!(matches!(install_plugin(&home, &src, false), Err(InstallPluginError::Exists { .. })));

        std::fs::write(src.join("extra.txt"), "new").unwrap();
        install_plugin(&home, &src, true).unwrap();
        assert!(home.plugin_dir("fan", "1.0.0").join("extra.txt").is_file(), "replaced");
        let left: Vec<_> = std::fs::read_dir(home.plugins_dir().join("fan")).unwrap().map(|e| e.unwrap().file_name()).collect();
        assert_eq!(left, ["1.0.0"], "nothing staged or replaced is left behind");

        let not_a_plugin = d.path().join("empty");
        std::fs::create_dir_all(&not_a_plugin).unwrap();
        assert!(matches!(install_plugin(&home, &not_a_plugin, false), Err(InstallPluginError::Invalid { .. })));
    }

    #[test]
    fn a_version_that_is_not_a_directory_name_is_refused() {
        let (d, home) = home();
        for version in ["../../escape", "..", ".hidden", "a/b"] {
            let src = release_source(d.path(), version);
            match install_plugin(&home, &src, true) {
                Err(InstallPluginError::Invalid { reason, .. }) => assert!(reason.contains("invalid plugin version"), "{reason}"),
                other => panic!("{version}: {other:?}"),
            }
        }
        assert!(!d.path().join("escape").exists());
        assert!(!home.plugins_dir().join("fan").exists());
    }

    #[test]
    fn leftovers_of_an_interrupted_install_are_not_listed() {
        let (_d, home) = home();
        std::fs::create_dir_all(home.plugins_dir().join("lamp/.3.0.0.installing")).unwrap();
        let listed = installed_plugins(&home);
        let versions: Vec<_> = listed.iter().map(|p| p["version"].as_str().unwrap()).collect();
        assert_eq!(versions, ["1.0.0", "2.0.0"], "{listed:?}");
        assert!(listed.iter().all(|p| p["error"].is_string()), "the test releases have no valid manifest: {listed:?}");
    }

    #[test]
    fn an_unreadable_instance_file_or_a_bad_name_removes_nothing() {
        let (_d, home) = home();
        instance(&home, "a.toml", "[instance\n");
        assert!(matches!(remove_plugin(&home, "lamp", "1.0.0"), Err(RemovePluginError::Unreadable { .. })));
        assert!(home.plugin_dir("lamp", "1.0.0").exists());
        for (id, version) in [("..", "1.0.0"), ("lamp", ".."), ("lamp", "../2.0.0"), ("lamp", ""), ("lamp", ".1.0.0.installing")] {
            assert!(matches!(remove_plugin(&home, id, version), Err(RemovePluginError::InvalidName(_))), "{id} {version}");
        }
        assert!(home.plugin_dir("lamp", "2.0.0").exists());
    }
}
