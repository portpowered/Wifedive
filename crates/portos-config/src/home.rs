use std::io;
use std::path::{Path, PathBuf};

use crate::model::DEFAULT_PORTOS_TOML;
use crate::write::atomic_write;

/// Environment variable that selects the installation home.
pub const HOME_ENV: &str = "PORTOS_HOME";

/// The home's directory name under the per-user data directory.
pub const DEFAULT_DIR_NAME: &str = if cfg!(target_os = "linux") { "portos" } else { "PortOS" };

/// Optional file in the home root that moves `config/` and `cache/`
/// elsewhere, such as `/etc/portos` and `/var/cache/portos` for the Debian
/// package (architecture plan §6).
pub const LAYOUT_FILE: &str = "layout.toml";

/// The installation home layout (architecture plan §6). Everything lives
/// under the root unless the root's [`LAYOUT_FILE`] names another
/// configuration or cache directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Home {
    root: PathBuf,
    config: Option<PathBuf>,
    cache: Option<PathBuf>,
}

/// The home's [`LAYOUT_FILE`] cannot be read or is invalid.
#[derive(Debug, thiserror::Error)]
#[error("{}: {message}", path.display())]
pub struct LayoutError {
    pub path: PathBuf,
    pub message: String,
}

#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct Layout {
    config_dir: Option<PathBuf>,
    cache_dir: Option<PathBuf>,
}

impl Home {
    /// A home with everything under `root`; [`Home::open`] also reads the
    /// root's [`LAYOUT_FILE`].
    #[must_use]
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into(), config: None, cache: None }
    }

    /// A home whose configuration and cache directories may be elsewhere.
    #[must_use]
    pub fn with_dirs(root: impl Into<PathBuf>, config_dir: Option<PathBuf>, cache_dir: Option<PathBuf>) -> Self {
        Self { root: root.into(), config: config_dir, cache: cache_dir }
    }

    /// The home at `root`, with the directories its [`LAYOUT_FILE`] names.
    /// No layout file means everything is under the root. The directories
    /// must be absolute paths.
    pub fn open(root: impl Into<PathBuf>) -> Result<Self, LayoutError> {
        let root = root.into();
        let path = root.join(LAYOUT_FILE);
        let error = |message: String| LayoutError { path: path.clone(), message };
        let text = match std::fs::read_to_string(&path) {
            Ok(text) => text,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Self::new(root)),
            Err(e) => return Err(error(e.to_string())),
        };
        let layout: Layout = toml::from_str(&text).map_err(|e| error(e.message().to_owned()))?;
        for (key, dir) in [("config_dir", &layout.config_dir), ("cache_dir", &layout.cache_dir)] {
            if dir.as_ref().is_some_and(|d| !d.is_absolute()) {
                return Err(error(format!("`{key}` must be an absolute path")));
            }
        }
        Ok(Self::with_dirs(root, layout.config_dir, layout.cache_dir))
    }

    /// Resolves `--home`, then `PORTOS_HOME`, then the per-user default
    /// (`%LOCALAPPDATA%\PortOS`, `~/Library/Application Support/PortOS`,
    /// `~/.local/share/portos`). Installed services pass an explicit home.
    /// Then reads the home's [`LAYOUT_FILE`], if any.
    pub fn resolve(explicit: Option<PathBuf>) -> Result<Self, LayoutError> {
        Self::open(Self::resolve_from(explicit, std::env::var_os(HOME_ENV), dirs::data_local_dir()).root)
    }

    /// The root [`Home::resolve`] picks, with the environment variable and
    /// the per-user data directory passed in, without reading a layout
    /// file. An empty `PORTOS_HOME` counts as unset.
    #[must_use]
    pub fn resolve_from(explicit: Option<PathBuf>, env: Option<std::ffi::OsString>, data_local_dir: Option<PathBuf>) -> Self {
        if let Some(p) = explicit {
            return Self::new(p);
        }
        if let Some(p) = env.filter(|v| !v.is_empty()) {
            return Self::new(PathBuf::from(p));
        }
        let base = data_local_dir.unwrap_or_else(|| PathBuf::from("."));
        Self::new(base.join(DEFAULT_DIR_NAME))
    }

    #[must_use]
    pub fn root(&self) -> &Path {
        &self.root
    }
    #[must_use]
    pub fn config_dir(&self) -> PathBuf {
        self.config.clone().unwrap_or_else(|| self.root.join("config"))
    }
    #[must_use]
    pub fn config_file(&self) -> PathBuf {
        self.config_dir().join("portos.toml")
    }
    #[must_use]
    pub fn instances_dir(&self) -> PathBuf {
        self.config_dir().join("instances.d")
    }
    #[must_use]
    pub fn policies_dir(&self) -> PathBuf {
        self.config_dir().join("policies.d")
    }
    #[must_use]
    pub fn plugins_dir(&self) -> PathBuf {
        self.root.join("plugins")
    }
    #[must_use]
    pub fn plugin_dir(&self, id: &str, version: &str) -> PathBuf {
        self.plugins_dir().join(id).join(version)
    }
    #[must_use]
    pub fn instance_data_dir(&self, instance_id: &str) -> PathBuf {
        self.root.join("instances").join(instance_id).join("data")
    }
    #[must_use]
    pub fn private_dir(&self) -> PathBuf {
        self.root.join("private")
    }
    #[must_use]
    pub fn state_dir(&self) -> PathBuf {
        self.root.join("state")
    }

    /// Receipt for a release copied by the tray, or `None` for an unsafe version path.
    #[must_use]
    pub fn wifedive_bundle_receipt(&self, version: &str) -> Option<PathBuf> {
        (!version.is_empty() && !version.starts_with('.') && crate::load::is_safe_component(version))
            .then(|| self.state_dir().join("bundled-wifedive").join(version))
    }
    #[must_use]
    pub fn lock_file(&self) -> PathBuf {
        self.state_dir().join("portos.lock")
    }
    #[must_use]
    pub fn installation_file(&self) -> PathBuf {
        self.state_dir().join("installation.json")
    }
    #[must_use]
    pub fn cache_dir(&self) -> PathBuf {
        self.cache.clone().unwrap_or_else(|| self.root.join("cache"))
    }
    #[must_use]
    pub fn logs_dir(&self) -> PathBuf {
        self.root.join("logs")
    }

    /// Creates the directory layout and a default `portos.toml` if missing.
    /// Returns `true` when the config file was created.
    pub fn init(&self) -> io::Result<bool> {
        for dir in [
            self.config_dir(),
            self.instances_dir(),
            self.policies_dir(),
            self.plugins_dir(),
            self.private_dir(),
            self.state_dir(),
            self.cache_dir(),
        ] {
            std::fs::create_dir_all(dir)?;
        }
        // Diagnostics are optional. The log writer reports a failure when serving.
        let _ = std::fs::create_dir_all(self.logs_dir());
        let file = self.config_file();
        if file.exists() {
            return Ok(false);
        }
        atomic_write(&file, DEFAULT_PORTOS_TOML.as_bytes())?;
        Ok(true)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn init_is_idempotent() {
        let dir = tempfile::tempdir().unwrap();
        let home = Home::new(dir.path().join("h"));
        assert!(home.init().unwrap());
        assert!(!home.init().unwrap());
        assert!(home.instances_dir().is_dir());
        assert!(home.state_dir().is_dir());
    }

    #[test]
    fn explicit_home_wins() {
        let h = Home::resolve(Some(PathBuf::from("/x"))).unwrap();
        assert_eq!(h.root(), Path::new("/x"));
        let h = Home::resolve_from(Some(PathBuf::from("/x")), Some("/env".into()), Some(PathBuf::from("/data")));
        assert_eq!(h.root(), Path::new("/x"));
    }

    /// Test plan M09, the resolution half: without `--home`, `PORTOS_HOME`
    /// wins, an empty one is ignored, and otherwise the home is the
    /// per-user data directory (no system location, no admin rights).
    #[test]
    fn m09_the_default_home_is_per_user() {
        let data = Some(PathBuf::from("/user/data"));
        assert_eq!(Home::resolve_from(None, Some("/env".into()), data.clone()).root(), Path::new("/env"));
        assert_eq!(Home::resolve_from(None, Some("".into()), data.clone()).root(), Path::new("/user/data").join(DEFAULT_DIR_NAME));
        assert_eq!(Home::resolve_from(None, None, data).root(), Path::new("/user/data").join(DEFAULT_DIR_NAME));
        let expected = if cfg!(target_os = "linux") { "portos" } else { "PortOS" };
        assert_eq!(DEFAULT_DIR_NAME, expected);
        // `resolve` uses the platform's per-user data directory.
        let unset = std::env::var_os(HOME_ENV).is_none_or(|v| v.is_empty());
        if let (true, Some(base)) = (unset, dirs::data_local_dir()) {
            assert_eq!(Home::resolve(None).unwrap().root(), base.join(DEFAULT_DIR_NAME));
        }
    }

    /// Architecture plan §6: a layout file moves the configuration and the
    /// cache out of the home (the Debian package's `/etc/portos` and
    /// `/var/cache/portos`); state, plugins and secrets stay in it.
    #[test]
    fn a_layout_file_moves_config_and_cache() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().join("state");
        std::fs::create_dir(&root).unwrap();
        assert_eq!(Home::open(&root).unwrap(), Home::new(&root), "no layout file: everything under the root");
        let (etc, cache) = (dir.path().join("etc"), dir.path().join("cache"));
        let toml_path = |p: &Path| toml::Value::String(p.display().to_string());
        let text = format!("config_dir = {}\ncache_dir = {}\n", toml_path(&etc), toml_path(&cache));
        std::fs::write(root.join(LAYOUT_FILE), text).unwrap();
        let home = Home::open(&root).unwrap();
        assert!(home.init().unwrap());
        assert_eq!(home.config_file(), etc.join("portos.toml"));
        assert!(home.config_file().is_file() && home.instances_dir().is_dir() && home.policies_dir().is_dir());
        assert_eq!(home.cache_dir(), cache);
        assert!(cache.is_dir());
        assert!(!root.join("config").exists() && !root.join("cache").exists());
        assert_eq!(home.state_dir(), root.join("state"));
        assert_eq!(home.plugins_dir(), root.join("plugins"));
        assert_eq!(home.private_dir(), root.join("private"));
        // Only one of them may be moved.
        std::fs::write(root.join(LAYOUT_FILE), format!("cache_dir = {}\n", toml_path(&cache))).unwrap();
        assert_eq!(Home::open(&root).unwrap().config_dir(), root.join("config"));

        for (text, message) in [
            ("config_dir = \"etc\"\n", "`config_dir` must be an absolute path"),
            ("state_dir = \"/x\"\n", "unknown field `state_dir`"),
            ("config_dir = [\n", ""),
        ] {
            std::fs::write(root.join(LAYOUT_FILE), text).unwrap();
            let e = Home::open(&root).unwrap_err();
            assert_eq!(e.path, root.join(LAYOUT_FILE));
            assert!(e.message.contains(message), "{text}: {e}");
        }
    }
}
