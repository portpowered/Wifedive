use std::collections::BTreeMap;
use std::ffi::OsString;
use std::fmt;
use std::path::{Component, Path, PathBuf};

use portos_domain::validate_name;
use serde_json::{Value, json};
use sha2::{Digest, Sha256};

use crate::home::Home;
use crate::model::{InstanceFile, MANIFEST_VERSION, PluginManifest, PortosConfig, RuntimeKind, SCHEMA_VERSION};
use crate::schema::validate_against_schema;
use crate::signing::{self, SignatureStatus};

/// One validation problem, tied to the file that caused it.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConfigIssue {
    pub file: PathBuf,
    pub message: String,
}

impl fmt::Display for ConfigIssue {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "{}: {}", self.file.display(), self.message)
    }
}

/// All problems found in one snapshot; reported together.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ConfigIssues(pub Vec<ConfigIssue>);

impl fmt::Display for ConfigIssues {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        for (i, issue) in self.0.iter().enumerate() {
            if i > 0 {
                writeln!(f)?;
            }
            write!(f, "{issue}")?;
        }
        Ok(())
    }
}

impl std::error::Error for ConfigIssues {}

impl ConfigIssues {
    fn push(&mut self, file: &Path, message: impl Into<String>) {
        self.0.push(ConfigIssue { file: file.to_path_buf(), message: message.into() });
    }
}

/// A verified, installed plugin release.
#[derive(Debug, Clone, PartialEq)]
pub struct InstalledPlugin {
    pub dir: PathBuf,
    pub manifest: PluginManifest,
    /// The native worker executable, or the Python entry script; verified
    /// to be inside `dir`.
    pub executable: PathBuf,
    /// Result of checking `plugin.sig` against the trusted keys.
    pub signature: SignatureStatus,
    /// Accepted because its files are the bundled copy beside the running
    /// `portos` ([`TrustState::Bundled`]). Set when an instance loads it;
    /// [`read_plugin`] leaves it `false`.
    pub bundled: bool,
}

impl InstalledPlugin {
    /// Checks the release on disk again, right before it runs (test plan
    /// F32): the manifest, artifact digests and signature must still be what
    /// was loaded. A restart long after loading otherwise runs whatever is on
    /// disk now. Without `[artifacts]` or a signature there is nothing to
    /// compare beyond the manifest.
    ///
    /// A release accepted as bundled must still match the bundled copy: an
    /// unsigned release has no signature to catch a changed file.
    pub fn reverify(&self, trust: &Trust) -> Result<(), String> {
        let changed = |why: &str| {
            format!(
                "plugin {} {} changed on disk since it was loaded ({why}); reinstall it, then run `portos config apply`",
                self.manifest.plugin.id, self.manifest.plugin.version
            )
        };
        match read_plugin(&self.dir, &trust.keys) {
            Ok(mut fresh) => {
                fresh.bundled = self.bundled;
                if &fresh != self {
                    Err(changed("manifest or signature differs"))
                } else if self.bundled && !trust.bundles(&fresh) {
                    Err(changed("its files no longer match the copy bundled with portos"))
                } else {
                    Ok(())
                }
            }
            Err(e) => Err(changed(&e)),
        }
    }

    /// Signed by a key this installation trusts.
    #[must_use]
    pub fn trusted(&self) -> bool {
        matches!(self.signature, SignatureStatus::Trusted { .. })
    }
}

/// Which plugins may load.
#[derive(Debug, Clone, Default)]
pub struct Trust {
    pub keys: Vec<ed25519_dalek::VerifyingKey>,
    pub allow_unsigned: bool,
    /// Where the plugins bundled with the running `portos` are
    /// ([`bundled_plugin_dirs`]). A release whose files are the same as the
    /// bundled copy of its plugin is trusted like the binary itself.
    pub bundled: Vec<PathBuf>,
}

/// Why a plugin release may load, or that it may not.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrustState {
    /// Signed by a key in `[plugins] trusted_keys`.
    TrustedKey,
    /// The same files as the copy bundled with the running `portos`.
    Bundled,
    /// Neither, but `[plugins] allow_unsigned = true`.
    AllowUnsigned,
    /// Neither, and unsigned plugins are not allowed.
    Refused,
}

impl TrustState {
    /// `trusted-key`, `bundled`, `allow-unsigned` or `refused`.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            TrustState::TrustedKey => "trusted-key",
            TrustState::Bundled => "bundled",
            TrustState::AllowUnsigned => "allow-unsigned",
            TrustState::Refused => "refused",
        }
    }
}

/// Where plugins bundled with the running executable may be: `plugins`
/// beside it (the Windows archive and MSI), or `../lib/portos/plugins` (the
/// macOS and Debian packages put `portos` in a `bin` folder). Only folders
/// that exist are returned.
#[must_use]
pub fn bundled_plugin_dirs() -> Vec<PathBuf> {
    std::env::current_exe().ok().map_or_default(|exe| bundled_plugin_dirs_beside(&exe))
}

/// [`bundled_plugin_dirs`] for the executable `exe`.
#[must_use]
pub fn bundled_plugin_dirs_beside(exe: &Path) -> Vec<PathBuf> {
    let Some(dir) = exe.parent() else { return Vec::new() };
    [dir.join("plugins"), dir.join("..").join("lib").join("portos").join("plugins")].into_iter().filter(|d| d.is_dir()).collect()
}

/// The release of plugin `id` bundled with the running executable: the
/// folder holding its `plugin.toml`.
#[must_use]
pub fn bundled_plugin(id: &str) -> Option<PathBuf> {
    find_bundled(&bundled_plugin_dirs(), id)
}

fn find_bundled(dirs: &[PathBuf], id: &str) -> Option<PathBuf> {
    if validate_name("plugin id", id).is_err() {
        return None;
    }
    dirs.iter().map(|d| d.join(id)).find(|p| p.join("plugin.toml").is_file())
}

impl Trust {
    /// From `[plugins]`, with the plugins bundled with the running
    /// executable; invalid keys are returned as messages.
    pub fn from_config(config: &PortosConfig) -> Result<Self, Vec<String>> {
        let mut keys = Vec::new();
        let mut errors = Vec::new();
        for (i, k) in config.plugins.trusted_keys.iter().enumerate() {
            match signing::parse_public_key(k) {
                Ok(key) => keys.push(key),
                Err(e) => errors.push(format!("[plugins] trusted_keys[{i}]: {e}")),
            }
        }
        if errors.is_empty() {
            Ok(Self { keys, allow_unsigned: config.plugins.allow_unsigned, bundled: bundled_plugin_dirs() })
        } else {
            Err(errors)
        }
    }

    /// Whether `plugin`'s files are the bundled copy of its plugin: every
    /// file and its SHA-256 the same (the statement a signature covers), so
    /// a different release cannot borrow a bundled plugin's id.
    #[must_use]
    pub fn bundles(&self, plugin: &InstalledPlugin) -> bool {
        let Some(copy) = find_bundled(&self.bundled, &plugin.manifest.plugin.id) else { return false };
        match (signing::statement(&copy), signing::statement(&plugin.dir)) {
            (Ok(bundled), Ok(installed)) => bundled == installed,
            _ => false,
        }
    }

    /// Why `plugin` may load, or that it may not. A bundled release is
    /// reported as bundled even when unsigned plugins are allowed.
    #[must_use]
    pub fn state(&self, plugin: &InstalledPlugin) -> TrustState {
        if plugin.trusted() {
            TrustState::TrustedKey
        } else if self.bundles(plugin) {
            TrustState::Bundled
        } else if self.allow_unsigned {
            TrustState::AllowUnsigned
        } else {
            TrustState::Refused
        }
    }

    /// Why `plugin` may not load, if it may not.
    #[must_use]
    pub fn refusal(&self, plugin: &InstalledPlugin) -> Option<String> {
        (self.state(plugin) == TrustState::Refused).then(|| refusal_message(plugin))
    }

    /// Best effort for commands that only inspect plugins: the home's
    /// `portos.toml` if it parses, otherwise no trusted keys. The bundled
    /// plugins count either way.
    #[must_use]
    pub fn of_home(home: &Home) -> Self {
        std::fs::read_to_string(home.config_file())
            .ok()
            .and_then(|t| toml::from_str::<PortosConfig>(&t).ok())
            .and_then(|c| Self::from_config(&c).ok())
            .unwrap_or_else(|| Self { bundled: bundled_plugin_dirs(), ..Self::default() })
    }
}

fn refusal_message(plugin: &InstalledPlugin) -> String {
    let why = match &plugin.signature {
        SignatureStatus::UntrustedKey { key } => format!("is signed by {key}, which is not in `[plugins] trusted_keys`"),
        _ => "is unsigned".to_owned(),
    };
    format!(
        "plugin {} {why}, and is not the copy bundled with this portos. Add its key to `[plugins] trusted_keys`, or set `[plugins] allow_unsigned = true` to load development plugins",
        plugin.manifest.plugin.id
    )
}

/// Loads `portos.toml` alone, for commands that do not need the instances.
pub fn load_config(home: &Home) -> Result<PortosConfig, String> {
    match std::fs::read_to_string(home.config_file()) {
        Ok(text) => match toml::from_str::<PortosConfig>(&text) {
            Ok(c) if c.schema_version == SCHEMA_VERSION => {
                if let Some(id) = &c.mcp.computer_use_instance {
                    validate_name("mcp.computer_use_instance", id).map_err(|e| e.to_string())?;
                }
                Ok(c)
            }
            Ok(c) => Err(format!("unsupported schema_version {}; expected {SCHEMA_VERSION}", c.schema_version)),
            Err(e) => Err(e.message().to_owned()),
        },
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err("missing; run `portos init`".to_owned()),
        Err(e) => Err(e.to_string()),
    }
}

/// One configured instance, fully validated.
#[derive(Debug, Clone, PartialEq)]
pub struct DesiredInstance {
    pub file: PathBuf,
    pub spec: InstanceFile,
    pub plugin: InstalledPlugin,
    /// `[config]` as JSON, validated against the plugin's config schema.
    pub config: Value,
    /// `sha256:<hex>` over the canonical desired state of this instance.
    pub revision: String,
    /// How to start the worker process.
    pub launch: Launch,
}

/// A worker command line. The spawner adds the protocol environment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Launch {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    pub env: Vec<(String, String)>,
}

/// Python on `PATH`, used when `[runtimes.python] allow_system_python` is
/// set. The managed `uv` runtime that pins exact versions arrives in M6.
#[must_use]
pub fn find_system_python() -> Option<PathBuf> {
    // On Windows `python3.exe` is often only the Microsoft Store alias.
    let names: &[&str] = if cfg!(windows) { &["python", "python3"] } else { &["python3", "python"] };
    let path = std::env::var_os("PATH")?;
    names.iter().find_map(|name| {
        let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
        std::env::split_paths(&path).map(|dir| dir.join(&file)).find(|p| p.is_file())
    })
}

fn launch_for(plugin: &InstalledPlugin, allow_system_python: bool) -> Result<Launch, String> {
    match plugin.manifest.runtime.kind {
        RuntimeKind::Native => Ok(Launch { program: plugin.executable.clone(), args: Vec::new(), env: Vec::new() }),
        RuntimeKind::Python => {
            if !allow_system_python {
                return Err("Python plugins need the managed Python runtime (M6). For development, set `[runtimes.python] allow_system_python = true` to use the Python on PATH".to_owned());
            }
            let python = find_system_python().ok_or("no python3 or python on PATH")?;
            // -E: ignore PYTHON* variables; -s: no user site-packages; -B: never
            // write .pyc files into the (signed) plugin directory.
            let args = vec!["-E".into(), "-s".into(), "-B".into(), plugin.executable.clone().into_os_string()];
            let requires = plugin.manifest.runtime.python.clone().unwrap_or_default();
            Ok(Launch { program: python, args, env: vec![("PORTOS_PYTHON_REQUIRES".to_owned(), requires)] })
        }
    }
}

impl DesiredInstance {
    #[must_use]
    pub fn id(&self) -> &str {
        &self.spec.instance.id
    }
}

/// A coherent, validated configuration snapshot.
#[derive(Debug, Clone, PartialEq)]
pub struct DesiredState {
    pub config: PortosConfig,
    pub instances: BTreeMap<String, DesiredInstance>,
}

/// Loads `portos.toml` and every `instances.d/*.toml`, validating them
/// against installed plugin manifests and config schemas.
///
/// Pure with respect to the outside world: reads files only, no network, no
/// worker side effects. Every problem is reported, not just the first.
pub fn load_snapshot(home: &Home) -> Result<DesiredState, ConfigIssues> {
    let mut issues = ConfigIssues::default();
    let config_file = home.config_file();
    let config = match load_config(home) {
        Ok(c) => Some(c),
        Err(e) => {
            issues.push(&config_file, e);
            None
        }
    };
    let trust = match config.as_ref().map(Trust::from_config) {
        Some(Ok(t)) => t,
        Some(Err(errors)) => {
            for e in errors {
                issues.push(&config_file, e);
            }
            Trust::default()
        }
        None => Trust::default(),
    };

    let system_python = config.as_ref().and_then(|c| c.runtimes.python.as_ref()).is_some_and(|p| p.allow_system_python);

    let mut instances = BTreeMap::new();
    let mut seen: BTreeMap<String, PathBuf> = BTreeMap::new();
    for file in instance_files(&home.instances_dir(), &mut issues) {
        let Some(inst) = load_instance(home, &file, &trust, system_python, &mut issues) else { continue };
        let id = inst.id().to_owned();
        if let Some(first) = seen.get(&id) {
            issues.push(&file, format!("duplicate instance id {id:?} (also in {})", first.display()));
            continue;
        }
        seen.insert(id.clone(), file);
        instances.insert(id, inst);
    }

    match config {
        Some(config) if issues.0.is_empty() => Ok(DesiredState { config, instances }),
        _ => Err(issues),
    }
}

pub(crate) fn instance_files(dir: &Path, issues: &mut ConfigIssues) -> Vec<PathBuf> {
    let entries = match std::fs::read_dir(dir) {
        Ok(e) => e,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            issues.push(dir, e.to_string());
            return Vec::new();
        }
    };
    let mut files: Vec<PathBuf> = entries
        .filter_map(Result::ok)
        .map(|e| e.path())
        .filter(|p| p.extension().is_some_and(|e| e == "toml") && !p.file_name().is_some_and(|n| n.to_string_lossy().starts_with('.')))
        .collect();
    files.sort();
    files
}

fn load_instance(home: &Home, file: &Path, trust: &Trust, system_python: bool, issues: &mut ConfigIssues) -> Option<DesiredInstance> {
    match std::fs::read_to_string(file) {
        Ok(text) => instance_from_text(home, file, &text, trust, system_python, issues),
        Err(e) => {
            issues.push(file, e.to_string());
            None
        }
    }
}

/// Checks an instance file's text as if it were `file`, before it is
/// written: what [`load_snapshot`] checks for one file, and that no other
/// instance file has its ID. `portos.toml` must load.
pub(crate) fn check_instance(home: &Home, file: &Path, text: &str) -> Result<DesiredInstance, ConfigIssues> {
    let mut issues = ConfigIssues::default();
    let config = match load_config(home) {
        Ok(c) => c,
        Err(e) => {
            issues.push(&home.config_file(), e);
            return Err(issues);
        }
    };
    let trust = match Trust::from_config(&config) {
        Ok(t) => t,
        Err(errors) => {
            for e in errors {
                issues.push(&home.config_file(), e);
            }
            return Err(issues);
        }
    };
    let system_python = config.runtimes.python.as_ref().is_some_and(|p| p.allow_system_python);
    let Some(inst) = instance_from_text(home, file, text, &trust, system_python, &mut issues) else { return Err(issues) };
    for other in instance_files(&home.instances_dir(), &mut issues).iter().filter(|o| o.as_path() != file) {
        let id = std::fs::read_to_string(other)
            .ok()
            .and_then(|t| toml::from_str::<toml::Value>(&t).ok())
            .and_then(|v| v.get("instance").and_then(|i| i.get("id")).and_then(toml::Value::as_str).map(str::to_owned));
        if id.as_deref() == Some(inst.id()) {
            issues.push(file, format!("duplicate instance id {:?} (also in {})", inst.id(), other.display()));
        }
    }
    if issues.0.is_empty() { Ok(inst) } else { Err(issues) }
}

fn instance_from_text(
    home: &Home,
    file: &Path,
    text: &str,
    trust: &Trust,
    system_python: bool,
    issues: &mut ConfigIssues,
) -> Option<DesiredInstance> {
    let spec: InstanceFile = match toml::from_str(text) {
        Ok(s) => s,
        Err(e) => {
            issues.push(file, e.message().to_owned());
            return None;
        }
    };
    let mut ok = true;
    if spec.schema_version != SCHEMA_VERSION {
        issues.push(file, format!("unsupported schema_version {}; expected {SCHEMA_VERSION}", spec.schema_version));
        ok = false;
    }
    for (what, value) in [("instance id", &spec.instance.id), ("plugin id", &spec.instance.plugin)] {
        if let Err(e) = validate_name(what, value) {
            issues.push(file, e.to_string());
            ok = false;
        }
    }
    if spec.instance.version.is_empty() || !is_safe_component(&spec.instance.version) {
        issues.push(file, format!("invalid plugin version {:?}", spec.instance.version));
        ok = false;
    }
    if let Some(idle) = spec.lifecycle.idle_timeout_seconds {
        if spec.lifecycle.mode != crate::model::LifecycleMode::OnDemand {
            issues.push(file, "lifecycle.idle_timeout_seconds applies only to mode = \"on-demand\"");
            ok = false;
        } else if !(1..=crate::model::MAX_IDLE_TIMEOUT_SECONDS).contains(&idle) {
            issues.push(file, format!("lifecycle.idle_timeout_seconds must be from 1 to {}", crate::model::MAX_IDLE_TIMEOUT_SECONDS));
            ok = false;
        }
    }
    if !ok {
        return None;
    }
    let plugin_dir = home.plugin_dir(&spec.instance.plugin, &spec.instance.version);
    let mut plugin = match read_plugin(&plugin_dir, &trust.keys) {
        Ok(p) => p,
        Err(e) => {
            issues.push(file, format!("plugin {}@{}: {e}", spec.instance.plugin, spec.instance.version));
            return None;
        }
    };
    if plugin.manifest.plugin.id != spec.instance.plugin || plugin.manifest.plugin.version != spec.instance.version {
        issues.push(
            file,
            format!(
                "plugin directory {} holds {}@{}, not {}@{}",
                plugin_dir.display(),
                plugin.manifest.plugin.id,
                plugin.manifest.plugin.version,
                spec.instance.plugin,
                spec.instance.version
            ),
        );
        return None;
    }
    match trust.state(&plugin) {
        TrustState::Refused => {
            issues.push(file, refusal_message(&plugin));
            return None;
        }
        state => plugin.bundled = state == TrustState::Bundled,
    }
    let config = match serde_json::to_value(&spec.config) {
        Ok(v) => v,
        Err(e) => {
            issues.push(file, format!("[config] cannot be represented as JSON: {e}"));
            return None;
        }
    };
    if let Some(schema_rel) = &plugin.manifest.instance.config_schema {
        match read_schema(&plugin.dir, schema_rel) {
            Ok(schema) => {
                let errors = validate_against_schema(&schema, &config);
                if !errors.is_empty() {
                    for e in errors {
                        issues.push(file, format!("[config] {e}"));
                    }
                    return None;
                }
            }
            Err(e) => {
                issues.push(file, format!("plugin config schema: {e}"));
                return None;
            }
        }
    }
    let launch = match launch_for(&plugin, system_python) {
        Ok(l) => l,
        Err(e) => {
            issues.push(file, format!("plugin {}: {e}", plugin.manifest.plugin.id));
            return None;
        }
    };
    let revision = revision(&spec, &plugin.manifest, &config);
    Some(DesiredInstance { file: file.to_path_buf(), spec, plugin, config, revision, launch })
}

fn read_schema(dir: &Path, rel: &str) -> Result<Value, String> {
    let path = contained_path(dir, rel)?;
    let text = std::fs::read_to_string(&path).map_err(|e| format!("{}: {e}", path.display()))?;
    serde_json::from_str(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Reads and verifies one plugin release directory: manifest, executable,
/// `[artifacts]` digests and `plugin.sig`. A signature that does not match
/// the files is an error whatever the trust settings.
pub fn read_plugin(dir: &Path, trusted_keys: &[ed25519_dalek::VerifyingKey]) -> Result<InstalledPlugin, String> {
    let manifest_path = dir.join("plugin.toml");
    let text = std::fs::read_to_string(&manifest_path).map_err(|e| match e.kind() {
        std::io::ErrorKind::NotFound => format!("not installed (no {})", manifest_path.display()),
        _ => format!("{}: {e}", manifest_path.display()),
    })?;
    let manifest: PluginManifest = toml::from_str(&text).map_err(|e| format!("plugin.toml: {}", e.message()))?;
    if manifest.manifest_version != MANIFEST_VERSION {
        return Err(format!("unsupported manifest_version {}", manifest.manifest_version));
    }
    validate_name("plugin id", &manifest.plugin.id).map_err(|e| e.to_string())?;
    // The version names the release's directory under plugins/<id>/.
    let version = &manifest.plugin.version;
    if version.is_empty() || version.starts_with('.') || !is_safe_component(version) {
        return Err(format!("invalid plugin version {version:?}: it must be usable as a directory name"));
    }
    let p = &manifest.protocol;
    if !(p.minimum..=p.maximum).contains(&portos_domain::protocol::PROTOCOL_VERSION) {
        return Err(format!(
            "plugin protocol {}..={} does not include host protocol {}",
            p.minimum,
            p.maximum,
            portos_domain::protocol::PROTOCOL_VERSION
        ));
    }
    if p.transport != "stdio-jsonrpc" {
        return Err(format!("unsupported transport {:?}", p.transport));
    }
    let executable = match manifest.runtime.kind {
        RuntimeKind::Native => {
            let rel = manifest.runtime.executable.as_deref().ok_or("native runtime needs `executable`")?;
            let rel = format!("{rel}{}", std::env::consts::EXE_SUFFIX);
            let path = contained_path(dir, &rel)?;
            if !path.is_file() {
                return Err(format!("executable {} not found", path.display()));
            }
            path
        }
        RuntimeKind::Python => {
            let version = manifest.runtime.python.as_deref().ok_or("python runtime needs `python`, e.g. \"3.12\"")?;
            if parse_python_version(version).is_none() {
                return Err(format!("runtime.python {version:?} must be MAJOR.MINOR, e.g. \"3.12\""));
            }
            let rel = manifest.runtime.entrypoint.as_deref().ok_or("python runtime needs `entrypoint`, a .py script")?;
            if !Path::new(rel).extension().is_some_and(|e| e.eq_ignore_ascii_case("py")) {
                return Err(format!("entrypoint {rel:?} must be a .py script inside the plugin directory"));
            }
            let path = contained_path(dir, rel)?;
            if !path.is_file() {
                return Err(format!("entrypoint {} not found", path.display()));
            }
            path
        }
    };
    // The statement already holds every file's digest, and is cached between starts.
    let listed = if manifest.artifacts.is_empty() { String::new() } else { signing::statement(dir)? };
    for (rel, expected) in &manifest.artifacts {
        let path = contained_path(dir, rel)?;
        let actual = match listed.lines().find_map(|l| l.strip_suffix(rel.as_str()).and_then(|h| h.strip_suffix(' '))) {
            Some(digest) => format!("sha256:{digest}"),
            None => format!("sha256:{}", hex(&Sha256::digest(&std::fs::read(&path).map_err(|e| format!("artifact {rel}: {e}"))?))),
        };
        if &actual != expected {
            return Err(format!("artifact {rel} digest mismatch: manifest {expected}, file {actual}"));
        }
    }
    let signature = signing::verify(dir, trusted_keys)?;
    Ok(InstalledPlugin { dir: dir.to_path_buf(), manifest, executable, signature, bundled: false })
}

/// `"3.12"` → `(3, 12)`.
#[must_use]
pub fn parse_python_version(v: &str) -> Option<(u32, u32)> {
    let (major, minor) = v.split_once('.')?;
    Some((major.parse().ok()?, minor.parse().ok()?))
}

/// Joins a manifest-relative path, rejecting absolute paths, `..`, and
/// symlinks that escape the plugin directory.
fn contained_path(dir: &Path, rel: &str) -> Result<PathBuf, String> {
    let rel_path = Path::new(rel);
    if rel.is_empty() || !rel_path.components().all(|c| matches!(c, Component::Normal(_))) {
        return Err(format!("path {rel:?} must be relative and stay inside the plugin directory"));
    }
    let joined = dir.join(rel_path);
    if joined.exists() {
        let root = dir.canonicalize().map_err(|e| format!("{}: {e}", dir.display()))?;
        let real = joined.canonicalize().map_err(|e| format!("{}: {e}", joined.display()))?;
        if !real.starts_with(&root) {
            return Err(format!("path {rel:?} resolves outside the plugin directory"));
        }
    }
    Ok(joined)
}

pub(crate) fn is_safe_component(s: &str) -> bool {
    s != "." && s != ".." && !s.contains(['/', '\\', ':']) && s.chars().all(|c| !c.is_control())
}

/// What the worker is started with. `[cloud]` and the idle time of an
/// `on-demand` instance are policy the runtime applies, not something the
/// worker sees, so changing them does not replace its worker.
fn revision(spec: &InstanceFile, manifest: &PluginManifest, config: &Value) -> String {
    let mut lifecycle = spec.lifecycle;
    lifecycle.idle_timeout_seconds = None;
    // serde_json maps are ordered (BTreeMap), so this encoding is canonical.
    let canonical = json!({
        "instance": spec.instance,
        "lifecycle": lifecycle,
        "config": config,
        "manifest": manifest,
    });
    format!("sha256:{}", hex(&Sha256::digest(canonical.to_string().as_bytes())))
}

pub(crate) fn hex(bytes: &[u8]) -> String {
    use std::fmt::Write;
    bytes.iter().fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
        let _ = write!(s, "{b:02x}");
        s
    })
}

/// Hex-encoded SHA-256 of a file, as used in manifest `[artifacts]`.
pub fn artifact_digest(path: &Path) -> std::io::Result<String> {
    Ok(format!("sha256:{}", hex(&Sha256::digest(std::fs::read(path)?))))
}

#[cfg(test)]
mod tests;
