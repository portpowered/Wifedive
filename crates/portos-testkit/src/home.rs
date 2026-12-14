use std::path::{Path, PathBuf};

use portos_config::Home;

/// Locates a binary built from this workspace (`target/<profile>/<name>`).
///
/// Honors `CARGO_TARGET_DIR`. Panics with a hint when missing, because the
/// caller is a test that cannot proceed.
#[must_use]
pub fn workspace_bin(name: &str) -> PathBuf {
    let file = format!("{name}{}", std::env::consts::EXE_SUFFIX);
    let target =
        std::env::var_os("CARGO_TARGET_DIR").map_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("../../target"), PathBuf::from);
    for profile in ["debug", "release"] {
        let p = target.join(profile).join(&file);
        if p.is_file() {
            return p;
        }
    }
    #[allow(clippy::panic)]
    {
        panic!("{file} not found under {}; run `cargo build --workspace` first", target.display())
    }
}

/// A temporary home. Unsigned plugins are allowed (test fixtures only).
pub struct TestHome {
    _dir: tempfile::TempDir,
    pub home: Home,
}

impl TestHome {
    #[must_use]
    pub fn new() -> Self {
        let th = Self::as_initialized();
        let text = std::fs::read_to_string(th.home.config_file()).unwrap_or_else(|e| fail(&e));
        std::fs::write(th.home.config_file(), text.replace("allow_unsigned = false", "allow_unsigned = true")).unwrap_or_else(|e| fail(&e));
        th
    }

    /// A home exactly as `portos init` leaves it: unsigned plugins are not
    /// allowed, as on a fresh installation.
    #[must_use]
    pub fn as_initialized() -> Self {
        let dir = tempfile::tempdir().unwrap_or_else(|e| fail(&e));
        let home = Home::new(dir.path().join("home"));
        home.init().unwrap_or_else(|e| fail(&e));
        Self { _dir: dir, home }
    }

    /// The home root, for `portos --home`. (The temporary directory that
    /// contains it is deleted when the `TestHome` is dropped.)
    #[must_use]
    pub fn path(&self) -> &Path {
        self.home.root()
    }

    /// Installs the mock light plugin from the given worker executable.
    #[allow(clippy::must_use_candidate)] // builder-style; the return is optional
    pub fn install_mock_light(&self, worker: &Path) -> &Self {
        let pdir = self.home.plugin_dir("mock-light", "0.1.0");
        std::fs::create_dir_all(pdir.join("bin")).unwrap_or_else(|e| fail(&e));
        std::fs::write(pdir.join("plugin.toml"), MOCK_MANIFEST).unwrap_or_else(|e| fail(&e));
        std::fs::write(pdir.join("config.schema.json"), MOCK_SCHEMA).unwrap_or_else(|e| fail(&e));
        let dest = pdir.join(format!("bin/portos-mock-light-worker{}", std::env::consts::EXE_SUFFIX));
        std::fs::copy(worker, dest).unwrap_or_else(|e| fail(&e));
        self
    }

    /// Installs the Python mock light (`tests/fixtures/plugins/mock-light-python`)
    /// with the Python SDK vendored beside it, and lets this home use the
    /// Python on `PATH` (`[runtimes.python] allow_system_python`).
    #[allow(clippy::must_use_candidate)]
    pub fn install_python_mock_light(&self) -> &Self {
        self.install_python_plugin("tests/fixtures/plugins/mock-light-python", "mock-light-python", "0.1.0")
    }

    /// Installs the Philips Hue plugin (`plugins/philips-hue`) the same way.
    #[allow(clippy::must_use_candidate)]
    pub fn install_philips_hue(&self) -> &Self {
        self.install_python_plugin("plugins/philips-hue", "philips-hue", "0.1.0")
    }

    /// Installs the Python plugin at `dir` (relative to the repository) as
    /// `id` `version`, vendoring the SDK, with the system Python allowed.
    #[allow(clippy::must_use_candidate)]
    pub fn install_python_plugin(&self, dir: &str, id: &str, version: &str) -> &Self {
        let repo = Path::new(env!("CARGO_MANIFEST_DIR")).join("../..");
        let pdir = self.home.plugin_dir(id, version);
        copy_tree(&repo.join(dir), &pdir).unwrap_or_else(|e| fail(&e));
        copy_tree(&repo.join("sdk/python/portos_sdk"), &pdir.join("portos_sdk")).unwrap_or_else(|e| fail(&e));
        let text = std::fs::read_to_string(self.home.config_file()).unwrap_or_else(|e| fail(&e));
        if !text.contains("allow_system_python") {
            std::fs::write(
                self.home.config_file(),
                format!(
                    "{text}
[runtimes.python]
allow_system_python = true
"
                ),
            )
            .unwrap_or_else(|e| fail(&e));
        }
        self
    }

    /// Writes `instances.d/<id>.toml` for the mock light plugin.
    #[allow(clippy::must_use_candidate)]
    pub fn add_mock_instance(&self, id: &str, extra_toml: &str) -> &Self {
        let body = format!("schema_version = 1\n[instance]\nid = \"{id}\"\nplugin = \"mock-light\"\nversion = \"0.1.0\"\n{extra_toml}");
        std::fs::write(self.home.instances_dir().join(format!("{id}.toml")), body).unwrap_or_else(|e| fail(&e));
        self
    }
}

impl Default for TestHome {
    fn default() -> Self {
        Self::new()
    }
}

/// Copies a plain directory tree, skipping `__pycache__`.
fn copy_tree(from: &Path, to: &Path) -> std::io::Result<()> {
    std::fs::create_dir_all(to)?;
    for entry in std::fs::read_dir(from)? {
        let entry = entry?;
        let target = to.join(entry.file_name());
        if entry.file_type()?.is_dir() {
            if entry.file_name() != "__pycache__" {
                copy_tree(&entry.path(), &target)?;
            }
        } else {
            std::fs::copy(entry.path(), target)?;
        }
    }
    Ok(())
}

#[allow(clippy::panic)]
fn fail(e: &dyn std::fmt::Display) -> ! {
    panic!("test fixture setup failed: {e}")
}

pub const MOCK_MANIFEST: &str = r#"manifest_version = 1
[plugin]
id = "mock-light"
version = "0.1.0"
name = "Mock light (test fixture)"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "native"
executable = "bin/portos-mock-light-worker"
[instance]
config_schema = "config.schema.json"
[execution]
startup_timeout_ms = 10000
shutdown_timeout_ms = 5000
[permissions]
local_network = false
"#;

pub const MOCK_SCHEMA: &str = r#"{
  "type": "object",
  "additionalProperties": false,
  "properties": {
    "lights": {"type": "array", "items": {"type": "object", "required": ["id", "name"],
      "properties": {"id": {"type": "string"}, "name": {"type": "string"}}}},
    "fail_start": {"type": "boolean"},
    "start_delay_ms": {"type": "integer", "minimum": 0},
    "exit_on_dispatch": {"type": "boolean"},
    "dispatch_delay_ms": {"type": "integer", "minimum": 0},
    "event_on_dispatch": {"type": "string"},
    "speaker": {"type": "boolean"}
  }
}"#;
