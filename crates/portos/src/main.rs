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
mod logging;
mod output;
mod serve;
mod service;
mod update;
mod wifedive;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{Parser, Subcommand};

/// `portos --version`: the version and the build stamp the build script set (`build.rs`), so a
/// locally built installer says which commit it came from. `-V` prints the version alone.
const LONG_VERSION: &str = concat!(env!("CARGO_PKG_VERSION"), " (", env!("PORTOS_BUILD_STAMP"), ")");

#[derive(Parser)]
#[command(name = "portos", version, long_version = LONG_VERSION, about = "Port OS: control local devices and services, alone or linked to Port OS Cloud.")]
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
    /// Start, end or inspect Wifedive calls on this computer.
    #[command(subcommand)]
    Wifedive(wifedive::WifediveCmd),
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
    /// Enable unsigned plugins for the Wifedive source-build setup.
    #[command(hide = true)]
    EnableDevPlugins,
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
    /// Replace or patch an instance's `[config]`; a running daemon applies it.
    Update {
        instance: String,
        /// The new `[config]` as a JSON object; `{}` empties it.
        #[arg(long, conflicts_with_all = ["set", "remove"], required_unless_present_any = ["set", "remove"])]
        config: Option<String>,
        /// A JSON object containing only the keys to set.
        #[arg(long)]
        set: Option<String>,
        /// A key to remove. May be repeated.
        #[arg(long)]
        remove: Vec<String>,
        /// Change only the top-level config keys in the JSON object.
        #[arg(long, requires = "config")]
        merge: bool,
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
        /// Read the message body as JSON from this file (`-`: standard input), for bodies too large for, or
        /// too private for, a command line.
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
    #[command(about = "Show ChatGPT plan usage, reset times and credits from the running droid")]
    Usage,
    /// Show computer access or change permissions for local MCP clients, including the droid.
    ComputerAccess {
        /// Replace allowed application IDs and enable computer control for all local MCP clients. Repeat for each app.
        #[arg(long = "app", value_name = "ID", conflicts_with = "off")]
        apps: Vec<String>,
        /// Disable computer control for all local MCP clients.
        #[arg(long)]
        off: bool,
    },
    /// Give a task to the Grok background agent without opening a voice call.
    GrokAsk {
        /// The task. Omit to read it from standard input.
        task: Option<String>,
    },
    /// Sign in to Grok with an X or Grok account, then select Grok Voice.
    GrokLogin,
    /// Remove the Grok account credential from this profile.
    GrokLogout,
    /// Check the selected voice runtime and plugin. Exit 69 if a requirement is missing.
    Doctor {
        /// Check only the Grok credential and plugin, without launching Codex or changing providers.
        #[arg(long)]
        grok: bool,
    },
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
        #[arg(long, hide = true)]
        wifedive_default: bool,
        /// Start a new droid on Grok without launching Codex. Existing settings are preserved.
        #[arg(long, conflicts_with_all = ["wifedive_default","copy_codex_auth"])]
        grok_default: bool,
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
    /// Link this installation to Port OS Cloud (device-code flow).
    Link {
        /// Only print the link address; do not open it in a browser.
        #[arg(long)]
        no_browser: bool,
        /// Ask the running daemon to start the link and print its code and address at once; the daemon waits for approval.
        #[arg(long)]
        no_wait: bool,
    },
    /// Unlink from Port OS Cloud.
    Unlink,
    /// Print the link's access token, alone on one line, to inject into something that must not hold the refresh token.
    Token {
        /// Print the access token, refreshing it first when it has under 10 minutes left. Required: a token is never printed by accident.
        #[arg(long, required = true)]
        export: bool,
    },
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
    let disk_log = logging::init(&cli);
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
        Err(failure) => {
            if let Some(log) = disk_log {
                log.record_failure(&failure);
            }
            print_failure(&failure)
        }
    }
}

fn print_failure(failure: &exit::Failure) -> ExitCode {
    if !failure.message.is_empty() {
        eprintln!("error: {}", failure.message);
    }
    if std::env::var(exit::ERROR_FORMAT_ENV).is_ok_and(|v| v == "json") {
        eprintln!("{}", failure.json_line());
    }
    ExitCode::from(failure.code)
}
