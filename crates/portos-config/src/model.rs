//! Configuration file shapes. Unknown keys are rejected so typos surface at
//! `portos config validate` instead of being silently ignored.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub const SCHEMA_VERSION: u32 = 1;
pub const MANIFEST_VERSION: u32 = 1;

/// Written by `portos init`.
pub const DEFAULT_PORTOS_TOML: &str = r#"# portos.toml: Port OS runtime configuration (schema v1).
# Reference: docs/reference/config.md
schema_version = 1

[daemon]
name = "Port OS"
log_level = "info"

[plugins]
# Trusted signing keys (`ed25519:<base64>`, as printed by `portos plugin keygen`).
trusted_keys = []
# Load unsigned plugins and plugins signed by other keys. This is
# on by default for now; turn it off to load only signed plugins.
# Installed copies that match the bundle are always trusted.
allow_unsigned = true

[device_client]
# Shipped by default; makes no network connection until `portos cloud link`.
enabled = false

[desktop]
enabled = true
remote_control = false

[mcp]
# Desktop computer use is never offered to local MCP clients unless enabled.
allow_computer_use = false
"#;

/// `config/portos.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PortosConfig {
    pub schema_version: u32,
    #[serde(default)]
    pub daemon: DaemonSection,
    #[serde(default)]
    pub plugins: PluginsSection,
    #[serde(default)]
    pub runtimes: RuntimesSection,
    #[serde(default)]
    pub device_client: DeviceClientSection,
    #[serde(default)]
    pub desktop: DesktopSection,
    #[serde(default)]
    pub mcp: McpSection,
    #[serde(default)]
    pub update: UpdateSection,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DaemonSection {
    #[serde(default = "default_name")]
    pub name: String,
    #[serde(default = "default_log_level")]
    pub log_level: String,
}

impl Default for DaemonSection {
    fn default() -> Self {
        Self { name: default_name(), log_level: default_log_level() }
    }
}

fn default_name() -> String {
    "Port OS".to_owned()
}
fn default_log_level() -> String {
    "info".to_owned()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginsSection {
    #[serde(default = "default_allow_unsigned")]
    pub allow_unsigned: bool,
    /// Public keys (`ed25519:<base64>`) whose signed plugins load.
    #[serde(default)]
    pub trusted_keys: Vec<String>,
}

const fn default_allow_unsigned() -> bool {
    true
}

impl Default for PluginsSection {
    fn default() -> Self {
        Self { allow_unsigned: default_allow_unsigned(), trusted_keys: Vec::new() }
    }
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimesSection {
    #[serde(default)]
    pub python: Option<PythonRuntimeSection>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PythonRuntimeSection {
    #[serde(default = "default_python_manager")]
    pub manager: String,
    #[serde(default = "default_python_version")]
    pub default_version: String,
    #[serde(default)]
    pub allow_system_python: bool,
}

fn default_python_manager() -> String {
    "uv".to_owned()
}
fn default_python_version() -> String {
    "3.13".to_owned()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DeviceClientSection {
    #[serde(default)]
    pub enabled: bool,
    #[serde(default = "default_provider")]
    pub provider: String,
    /// The token service. Change it only for a staging or test service.
    #[serde(default = "default_auth_url")]
    pub auth_url: String,
    /// The REST API the tokens are for (the RFC 8707 resource).
    #[serde(default = "default_api_url")]
    pub api_url: String,
    /// The device gateway, ending in `{authLinkId}`.
    #[serde(default = "default_gateway_url")]
    pub gateway_url: String,
    /// The Port OS Cloud plugin the link is paired with; empty: no pairing.
    #[serde(default = "default_device_plugin_id")]
    pub device_plugin_id: String,
}

impl Default for DeviceClientSection {
    fn default() -> Self {
        Self {
            enabled: false,
            provider: default_provider(),
            auth_url: default_auth_url(),
            api_url: default_api_url(),
            gateway_url: default_gateway_url(),
            device_plugin_id: default_device_plugin_id(),
        }
    }
}

fn default_provider() -> String {
    "portos".to_owned()
}

/// Port OS Cloud's token service, as the Port OS CLI uses it.
pub const DEFAULT_AUTH_URL: &str = "https://auth.portoperatingsystem.com";
/// Port OS Cloud's REST API.
pub const DEFAULT_API_URL: &str = "https://api.portoperatingsystem.com";

/// Port OS Cloud's device gateway.
pub const DEFAULT_GATEWAY_URL: &str = "wss://devices.portoperatingsystem.com/devices/{authLinkId}";

/// Port OS Cloud's Port OS Device plugin, which takes devices that declare
/// their own routes.
pub const DEFAULT_DEVICE_PLUGIN_ID: &str = "port1/systems/zero/plugins/ba3ab3a3-c7ea-4eaa-90a7-4ecd28fe856f";

fn default_device_plugin_id() -> String {
    DEFAULT_DEVICE_PLUGIN_ID.to_owned()
}

fn default_gateway_url() -> String {
    DEFAULT_GATEWAY_URL.to_owned()
}

fn default_auth_url() -> String {
    DEFAULT_AUTH_URL.to_owned()
}

fn default_api_url() -> String {
    DEFAULT_API_URL.to_owned()
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct DesktopSection {
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub remote_control: bool,
}

impl Default for DesktopSection {
    fn default() -> Self {
        Self { enabled: true, remote_control: false }
    }
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, PartialEq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct McpSection {
    #[serde(default)]
    pub allow_computer_use: bool,
    /// An app-scoped grant must not expose other desktop plugins.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub computer_use_instance: Option<String>,
}

/// `portos update` (release plan §3).
#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct UpdateSection {
    /// The release channel: a base URL serving `release.json`, its
    /// signature and the archives. No channel is built in yet.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
}

/// `config/instances.d/<name>.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceFile {
    pub schema_version: u32,
    pub instance: InstanceSection,
    #[serde(default)]
    pub lifecycle: LifecycleSection,
    #[serde(default)]
    pub config: toml::Table,
    #[serde(default)]
    pub cloud: CloudSection,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct InstanceSection {
    pub id: String,
    pub plugin: String,
    pub version: String,
    #[serde(default = "yes")]
    pub enabled: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum LifecycleMode {
    /// Started with the runtime and kept running (stateful integrations).
    #[default]
    Always,
    /// Started for a command and stopped after a while without one; its
    /// routes are listed from a cache meanwhile.
    OnDemand,
    /// Bound to the authorized interactive user session.
    UserSession,
    /// Never started automatically (development).
    Manual,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RestartPolicy {
    #[default]
    OnFailure,
    Never,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct LifecycleSection {
    #[serde(default)]
    pub mode: LifecycleMode,
    #[serde(default)]
    pub restart: RestartPolicy,
    /// How long an `on-demand` instance runs without a command; unset is
    /// [`DEFAULT_IDLE_TIMEOUT_SECONDS`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub idle_timeout_seconds: Option<u64>,
}

/// How long an `on-demand` instance runs without a command by default.
pub const DEFAULT_IDLE_TIMEOUT_SECONDS: u64 = 300;
/// The longest `lifecycle.idle_timeout_seconds` (a day).
pub const MAX_IDLE_TIMEOUT_SECONDS: u64 = 86_400;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct CloudSection {
    #[serde(default)]
    pub publish: bool,
}

/// `plugins/<id>/<version>/plugin.toml`.
#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginManifest {
    pub manifest_version: u32,
    pub plugin: PluginSection,
    pub protocol: ProtocolSection,
    pub runtime: RuntimeSection,
    #[serde(default)]
    pub instance: ManifestInstanceSection,
    #[serde(default)]
    pub execution: ExecutionSection,
    #[serde(default)]
    pub permissions: PermissionsSection,
    /// Relative artifact path → `sha256:<hex>`; verified at load when present.
    #[serde(default)]
    pub artifacts: BTreeMap<String, String>,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PluginSection {
    pub id: String,
    pub version: String,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ProtocolSection {
    pub minimum: u32,
    pub maximum: u32,
    pub transport: String,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct RuntimeSection {
    pub kind: RuntimeKind,
    /// Native: relative executable path inside the plugin directory, without
    /// the platform suffix (`.exe` is added on Windows).
    #[serde(default)]
    pub executable: Option<String>,
    #[serde(default)]
    pub python: Option<String>,
    #[serde(default)]
    pub entrypoint: Option<String>,
    #[serde(default)]
    pub lockfile: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum RuntimeKind {
    Native,
    Python,
}

#[derive(Debug, Clone, PartialEq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ManifestInstanceSection {
    #[serde(default)]
    pub config_schema: Option<String>,
    #[serde(default = "one")]
    pub state_schema_version: u32,
    #[serde(default = "per_instance")]
    pub process_model: String,
}

impl Default for ManifestInstanceSection {
    fn default() -> Self {
        Self { config_schema: None, state_schema_version: 1, process_model: per_instance() }
    }
}

fn one() -> u32 {
    1
}
fn per_instance() -> String {
    "per-instance".to_owned()
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct ExecutionSection {
    #[serde(default = "default_concurrency")]
    pub max_concurrent_requests: u32,
    #[serde(default = "default_startup_ms")]
    pub startup_timeout_ms: u64,
    #[serde(default = "default_shutdown_ms")]
    pub shutdown_timeout_ms: u64,
}

impl Default for ExecutionSection {
    fn default() -> Self {
        Self {
            max_concurrent_requests: default_concurrency(),
            startup_timeout_ms: default_startup_ms(),
            shutdown_timeout_ms: default_shutdown_ms(),
        }
    }
}

fn default_concurrency() -> u32 {
    8
}
fn default_startup_ms() -> u64 {
    30_000
}
fn default_shutdown_ms() -> u64 {
    10_000
}

#[derive(Debug, Clone, PartialEq, Eq, Default, Deserialize, Serialize)]
#[serde(deny_unknown_fields)]
pub struct PermissionsSection {
    #[serde(default)]
    pub local_network: bool,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub desktop: bool,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn default_config_parses() {
        let c: PortosConfig = toml::from_str(DEFAULT_PORTOS_TOML).unwrap();
        assert_eq!(c.schema_version, 1);
        assert!(c.plugins.allow_unsigned);
        assert!(!c.mcp.allow_computer_use);
        assert_eq!(c.update.url, None, "no update channel is assumed");
    }

    #[test]
    fn unsigned_plugins_default_to_allowed_and_an_explicit_false_is_kept() {
        for (section, expected) in [("", true), ("[plugins]\n", true), ("[plugins]\nallow_unsigned = false\n", false)] {
            let config: PortosConfig = toml::from_str(&format!("schema_version = 1\n{section}")).unwrap();
            assert_eq!(config.plugins.allow_unsigned, expected);
        }
    }

    #[test]
    fn plan_examples_parse() {
        let hue = r#"
schema_version = 1
[instance]
id = "hue-home"
plugin = "philips-hue"
version = "0.1.0"
enabled = true
[lifecycle]
mode = "always"
restart = "on-failure"
[config]
bridge_host = "192.168.1.20"
application_key = "secret://hue-home/application-key"
[cloud]
publish = false
"#;
        let i: InstanceFile = toml::from_str(hue).unwrap();
        assert_eq!(i.instance.id, "hue-home");
        let manifest = r#"
manifest_version = 1
[plugin]
id = "computer-use"
name = "Computer Use"
version = "0.1.0"
[protocol]
minimum = 1
maximum = 1
transport = "stdio-jsonrpc"
[runtime]
kind = "native"
executable = "bin/portos-computer-worker"
[instance]
config_schema = "config.schema.json"
state_schema_version = 1
process_model = "per-instance"
[execution]
max_concurrent_requests = 8
[permissions]
desktop = true
"#;
        let m: PluginManifest = toml::from_str(manifest).unwrap();
        assert_eq!(m.runtime.kind, RuntimeKind::Native);
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(toml::from_str::<PortosConfig>("schema_version = 1\n[daemon]\nnmae = \"x\"\n").is_err());
    }
}
