//! `portos`: the Port OS runtime in one binary (architecture plan §11a).
//!
//! The same runtime runs as a foreground or service daemon, an embedded
//! app-server on stdio, a local MCP server, or a one-shot command. One-shot
//! commands use a running daemon over IPC and otherwise start a temporary
//! in-process runtime.

mod agent;
mod browser;
mod client;
mod commands;
mod events;
mod exit;
mod loopback;
mod output;
mod serve;
mod service;
mod update;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

use crate::exit::Failure;

#[derive(Parser)]
#[command(name = "portos", version, about = "Port OS: control local devices and services, alone or linked to Port OS Cloud.")]
pub struct Cli {
    /// Installation home (default: $`PORTOS_HOME`, then the per-user data directory).
    #[arg(long, global = true, value_name = "DIR")]
    pub home: Option<PathBuf>,
    /// Fail instead of starting a temporary runtime when no daemon is running.
    #[arg(long, global = true)]
    pub no_ephemeral: bool,
    /// Print machine-readable JSON.
    #[arg(long, global = true)]
    pub json: bool,
    #[command(subcommand)]
    pub command: Command,
}

#[derive(Subcommand)]
pub enum Command {
    /// Create the home directory layout and a default portos.toml.
    Init,
    /// Set up and check the droid: the voice agent with an avatar (bundled `agent` plugin).
    #[command(subcommand)]
    Agent(AgentCmd),
    /// Show runtime, instance and cloud status.
    Status,
    /// Validate, preview or apply configuration.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// Run the runtime in the foreground (Ctrl-C stops it).
    Daemon {
        /// Run under the OS service manager.
        #[arg(long)]
        service: bool,
    },
    /// Stop the running daemon for this home.
    Stop,
    /// Serve the local API as JSON-RPC to a parent process.
    AppServer {
        /// Transport: `stdio://`, `unix://<absolute path>` (Linux, macOS) or
        /// `pipe://<name>` (Windows). With a socket or pipe, the app-server
        /// exits when its stdin closes or a client sends `shutdown`.
        #[arg(long, default_value = "stdio://")]
        listen: String,
    },
    /// Serve local devices to an MCP client (Codex, Claude Code, ...) on stdio.
    Mcp,
    /// List configured plugin instances.
    #[command(subcommand)]
    Instances(InstancesCmd),
    /// Find, inspect and control devices.
    #[command(subcommand)]
    Devices(DevicesCmd),
    /// Manage installed plugins.
    #[command(subcommand)]
    Plugin(PluginCmd),
    /// Check this installation for problems (offline; never prints secrets).
    Doctor,
    /// Print the daemon's events as they happen: instance status, applies, attribute changes.
    Events {
        /// Only these types: `instance`, `apply`, `attributes`, `routes`. Repeatable.
        #[arg(long = "type", value_name = "TYPE")]
        types: Vec<String>,
        /// Stop after this many events.
        #[arg(long)]
        count: Option<usize>,
    },
    /// Print the daemon's log lines as it writes them (only lines from now on).
    Logs {
        /// Stop after this many lines.
        #[arg(long)]
        count: Option<usize>,
    },
    /// Store credentials that plugins request, such as a Hue application key.
    #[command(subcommand)]
    Secrets(SecretsCmd),
    /// Port OS Cloud connection.
    #[command(subcommand)]
    Cloud(CloudCmd),
    /// Run the daemon as a per-user service (systemd on Linux, launchd on macOS).
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Update this archive install from a signed release (a directory or the release channel).
    #[command(args_conflicts_with_subcommands = true)]
    Update {
        #[command(subcommand)]
        check: Option<UpdateCmd>,
        /// A release directory: release.json, release.json.sig and the archives.
        #[arg(long, value_name = "DIR", conflicts_with = "url")]
        from: Option<PathBuf>,
        /// The release channel to download from (default: `[update] url` in portos.toml).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
        /// Put back the binary the last update replaced (`portos.old`), keeping this one as `portos.old`.
        #[arg(long, conflicts_with_all = ["from", "url"])]
        rollback: bool,
        /// Verify the release and say what would change, without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
pub enum UpdateCmd {
    /// Ask the release channel for its signed release and say whether it is newer; changes nothing.
    Check {
        /// The release channel (default: `[update] url` in portos.toml).
        #[arg(long, value_name = "URL")]
        url: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum ServiceCmd {
    /// Register and start `portos daemon` for this home as a per-user service.
    Install {
        /// Print the service definition and commands without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Stop the per-user service and remove its definition. The home is kept.
    Uninstall {
        /// Print what would be removed without changing anything.
        #[arg(long)]
        dry_run: bool,
    },
}

#[derive(Subcommand)]
pub enum ConfigCmd {
    /// Check portos.toml, instances and plugins without changing anything.
    Validate,
    /// Show what applying the configuration would start, replace or stop.
    Plan,
    /// Ask the running daemon to apply the configuration now.
    Apply,
}

#[derive(Subcommand)]
pub enum InstancesCmd {
    /// List instances and their state.
    List,
    /// Set `enabled = true` in an instance's file; a running daemon starts it.
    Enable { instance: String },
    /// Set `enabled = false` in an instance's file; a running daemon stops it. Its data is kept.
    Disable { instance: String },
    /// Stop an instance's worker and start a new one (needs a running daemon).
    Restart { instance: String },
    /// Write a new instance file for an installed plugin release; a running daemon starts it.
    Create {
        instance: String,
        /// Plugin ID, e.g. `philips-hue`.
        #[arg(long)]
        plugin: String,
        /// The installed release to use.
        #[arg(long)]
        version: String,
        /// The instance's `[config]` as a JSON object.
        #[arg(long)]
        config: Option<String>,
    },
    /// Replace an instance's `[config]`, keeping the rest of its file; a running daemon applies it.
    Update {
        instance: String,
        /// The new `[config]` as a JSON object; `{}` empties it.
        #[arg(long)]
        config: String,
    },
    /// Remove an instance's file; a running daemon stops it. Its secrets and state are kept.
    Delete { instance: String },
}

#[derive(Subcommand)]
pub enum DevicesCmd {
    /// List devices (routes).
    List {
        /// Case-insensitive name or ID substring.
        #[arg(long)]
        query: Option<String>,
        /// Only devices implementing this interface, e.g. `power`.
        #[arg(long)]
        interface: Option<String>,
    },
    /// Read a device's current attributes.
    Show { target: String },
    /// Send a capability message, e.g. `portos devices control "Living room" power turn-off`.
    Control {
        /// Route ID, `instance/native-id`, native ID or exact display name.
        target: String,
        /// Capability interface, e.g. `power`.
        capability: String,
        /// Message name, optionally `@version`, e.g. `turn-off`.
        message: String,
        /// Message body as JSON.
        #[arg(long, conflicts_with = "body_file")]
        body: Option<String>,
        /// Read the message body as JSON from this file, for bodies too large for a command line.
        #[arg(long, value_name = "PATH")]
        body_file: Option<std::path::PathBuf>,
        /// Dispatch timeout in milliseconds.
        #[arg(long)]
        timeout_ms: Option<u64>,
    },
    /// Show the daemon's recent commands and how each went, or one of them.
    Commands {
        /// A command's dispatch ID, as `devices control --json` prints it.
        dispatch_id: Option<String>,
    },
}

#[derive(Subcommand)]
pub enum AgentCmd {
    /// Check that Codex (and optionally Claude Code) are installed; exit 69 when Codex is missing.
    Doctor,
    /// Install the bundled agent plugin and add the droid instance (`agent`), then run the doctor.
    Setup {
        /// The agent plugin release directory (default: the one bundled with this portos).
        #[arg(long, value_name = "DIR")]
        from: Option<PathBuf>,
        /// The Codex executable (default: beside the plugin, then `PATH`).
        #[arg(long, value_name = "FILE")]
        codex: Option<PathBuf>,
        /// Copy your Codex sign-in (~/.codex/auth.json) to the droid instead of signing it in with a code.
        #[arg(long)]
        copy_codex_auth: bool,
        /// Reinstall the plugin release even when that version is installed.
        #[arg(long)]
        force: bool,
    },
    /// Use a VRM model (.vrm) or a character pack (its folder or character.json) as the droid's character.
    Avatar {
        /// The VRM file (at most 48 MiB) or character pack; it is copied into the droid's data directory.
        path: PathBuf,
        /// Install a "script" character pack, whose code runs in the droid's window. Only for packs you trust.
        #[arg(long)]
        trust: bool,
    },
    /// Teach the droid a wake word from recordings of it (WAV files, three or more work best).
    #[command(name = "wake-enroll")]
    WakeEnroll {
        #[arg(required = true, value_name = "WAV")]
        wavs: Vec<PathBuf>,
    },
    /// Show or change the droid's settings: its voice, its instructions, Codex's model and effort, the camera.
    Settings {
        #[command(subcommand)]
        cmd: Option<AgentSettingsCmd>,
    },
}

#[derive(Subcommand)]
pub enum AgentSettingsCmd {
    /// Show the droid's settings and their defaults (the default).
    Show,
    /// Change settings, each KEY=VALUE; an empty VALUE puts the default back. The droid restarts with them.
    Set {
        /// For example `live_instructions="You are a pirate."`, `codex_reasoning_effort=high` or `camera=on`.
        #[arg(required = true, value_name = "KEY=VALUE")]
        pairs: Vec<String>,
    },
}

#[derive(Subcommand)]
pub enum PluginCmd {
    /// List installed plugin releases.
    List,
    /// Install a plugin release from a local directory containing plugin.toml.
    Install {
        #[arg(long, value_name = "DIR")]
        from: PathBuf,
        /// Replace an installed release with the same version.
        #[arg(long)]
        force: bool,
    },
    /// Remove an installed plugin release no instance file uses.
    Remove {
        /// Plugin ID, e.g. `philips-hue`.
        id: String,
        /// The release's version.
        version: String,
    },
    /// Create a plugin signing key; prints the public key for `[plugins] trusted_keys`.
    Keygen {
        /// Where to write the private key. It must not exist.
        #[arg(long, value_name = "FILE")]
        out: PathBuf,
    },
    /// Sign a plugin release directory, writing its plugin.sig.
    Sign {
        /// Private key file from `portos plugin keygen`.
        #[arg(long, value_name = "FILE")]
        key: PathBuf,
        /// Release directory containing plugin.toml.
        dir: PathBuf,
    },
}

#[derive(Subcommand)]
pub enum SecretsCmd {
    /// Store a secret for an instance, reading the value from stdin.
    ///
    /// The plugin's manifest must list the name under `permissions.secrets`.
    /// The value is never printed or logged; a running instance reads it the
    /// next time it starts.
    Set {
        /// Instance ID, e.g. `hue`.
        instance: String,
        /// Secret name, e.g. `application-key`.
        name: String,
    },
}

#[derive(Subcommand)]
pub enum CloudCmd {
    /// Show the Port OS Cloud link state.
    Status,
    /// Link this installation to Port OS Cloud: sign in in the browser on a desktop, otherwise with a device code.
    Link {
        /// Only print the sign-in address; do not open it in a browser.
        #[arg(long)]
        no_browser: bool,
        /// Ask the running daemon to start a device-code link and print its code and address at once; the daemon waits for approval.
        #[arg(long, conflicts_with = "browser")]
        no_wait: bool,
        /// Sign in with a device code (for another device, SSH or no desktop) instead of the browser.
        #[arg(long, conflicts_with = "browser")]
        device: bool,
        /// Sign in through the browser even without a desktop session detected.
        #[arg(long)]
        browser: bool,
        /// Stop the sign-in when stdin closes (for a parent such as the tray).
        #[arg(long, hide = true)]
        exit_with_stdin: bool,
    },
    /// Unlink from Port OS Cloud.
    Unlink,
    /// Share an instance's devices with Port OS Cloud (`[cloud] publish = true`).
    Publish {
        /// The instance ID, as in `portos instances list`.
        instance: String,
    },
    /// Stop sharing an instance's devices with Port OS Cloud.
    Unpublish {
        /// The instance ID, as in `portos instances list`.
        instance: String,
    },
}

fn main() -> ExitCode {
    let cli = Cli::parse();
    init_tracing(&cli);
    let rt = match tokio::runtime::Builder::new_multi_thread().enable_all().build() {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("error: cannot start async runtime: {e}");
            return ExitCode::FAILURE;
        }
    };
    let result = rt.block_on(commands::run(cli));
    // A blocking stdin read must not hold the process open.
    rt.shutdown_timeout(Duration::from_millis(200));
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(Failure { code, message }) => {
            if !message.is_empty() {
                eprintln!("error: {message}");
            }
            ExitCode::from(code)
        }
    }
}

/// Logs go to stderr (stdout carries protocol or command output). The
/// filter is `PORTOS_LOG` if set (e.g. `PORTOS_LOG=debug`); otherwise
/// `[daemon] log_level` for long-running modes, and `warn` for commands.
fn init_tracing(cli: &Cli) {
    let long_running = matches!(cli.command, Command::Daemon { .. } | Command::AppServer { .. } | Command::Mcp);
    let filter = tracing_subscriber::EnvFilter::try_from_env("PORTOS_LOG").unwrap_or_else(|_| {
        let configured = if long_running { configured_log_level(cli) } else { None };
        configured
            .and_then(|level| tracing_subscriber::EnvFilter::try_new(level).ok())
            .unwrap_or_else(|| tracing_subscriber::EnvFilter::new(if long_running { "info" } else { "warn" }))
    });
    let _ = tracing_subscriber::fmt().with_env_filter(filter).with_writer(LogTee).with_target(false).try_init();
}

/// Writes each log line to stderr and hands it to `logs/subscribe`
/// subscribers.
struct LogTee;

/// One log line, written out when the formatter is done with it.
struct LogLine(Vec<u8>);

impl std::io::Write for LogLine {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        self.0.extend_from_slice(buf);
        Ok(buf.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

impl Drop for LogLine {
    fn drop(&mut self) {
        if self.0.is_empty() {
            return;
        }
        let _ = std::io::Write::write_all(&mut std::io::stderr().lock(), &self.0);
        portos_runtime::logs::publish(&String::from_utf8_lossy(&self.0));
    }
}

impl tracing_subscriber::fmt::MakeWriter<'_> for LogTee {
    type Writer = LogLine;

    fn make_writer(&self) -> LogLine {
        LogLine(Vec::new())
    }
}

/// `[daemon] log_level` from the home's `portos.toml`, if it parses.
/// Invalid configuration is reported later by the runtime, not here.
fn configured_log_level(cli: &Cli) -> Option<String> {
    let home = portos_config::Home::resolve(cli.home.clone()).ok()?;
    let text = std::fs::read_to_string(home.config_file()).ok()?;
    let config: portos_config::model::PortosConfig = toml::from_str(&text).ok()?;
    Some(config.daemon.log_level)
}
