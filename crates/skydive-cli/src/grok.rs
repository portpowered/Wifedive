//! Entrypoint for full Wifedive installs. Resolve only the companion
//! binaries in the same installation, never an executable on PATH.
//! Credentials, prompts and tools stay in the droid and its chosen home.
use clap::Args;
use portos_config::Home;
use portos_jsonrpc::{RpcError, error_codes};
use serde_json::json;
use skydive_cli::exit::Failure;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode, Stdio};

#[derive(Args, Debug)]
#[allow(clippy::struct_excessive_bools)] // One switch per CLI action and the output format.
pub(super) struct Options {
    /// Port OS profile (defaults to `PORTOS_HOME` or the installation's profile).
    #[arg(long)]
    home: Option<PathBuf>,
    /// Send one task to the Grok agent without a voice call. Omit TASK to read standard input.
    #[arg(long, num_args=0..=1, default_missing_value="-", value_name="TASK", group="action")]
    ask: Option<String>,
    /// Authorize this profile with a Grok or X account using a device code.
    #[arg(long, group = "action")]
    login: bool,
    /// Report local readiness. Does not connect to xAI or start a call.
    #[arg(long, group = "action")]
    status: bool,
    /// Open the droid settings even on a new profile.
    #[arg(long, group = "action")]
    settings: bool,
    /// Print machine-readable output for --ask or --status.
    #[arg(long, conflicts_with_all=["settings","login"])]
    json: bool,
}

fn bundled_profile(exe: &Path) -> bool {
    // This marker in the local development app selects its isolated
    // profile. It contains no path, task or account information.
    cfg!(target_os = "macos")
        && exe.ends_with("Contents/MacOS/Wifedive")
        && exe.parent().and_then(Path::parent).is_some_and(|contents| contents.join("Resources/Grok").is_dir())
}

pub(super) fn default_app() -> bool {
    std::env::current_exe().and_then(std::fs::canonicalize).is_ok_and(|exe| bundled_profile(&exe))
}

fn missing(message: &str) -> Failure {
    Failure(RpcError::new(error_codes::UNAVAILABLE, message).with_data("reason", json!("DROID_NOT_INSTALLED")))
}

fn execute(mut command: Command) -> Result<ExitCode, Failure> {
    // Preserve Ctrl-C and the droid's exit code, including OUTCOME_UNKNOWN.
    #[cfg(unix)]
    {
        use std::os::unix::process::CommandExt as _;
        Err(super::io_failure(command.exec()))
    }
    #[cfg(not(unix))]
    {
        let status = command.status().map_err(super::io_failure)?;
        let code = status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1);
        Ok(ExitCode::from(code))
    }
}

fn provision(command: &mut Command, first_setup: bool) -> Result<Option<ExitCode>, Failure> {
    let status = command.stdout(Stdio::null()).status().map_err(super::io_failure)?;
    // Only a first agent setup uses EX_UNAVAILABLE for installed, awaiting sign-in.
    if status.success() || (first_setup && status.code() == Some(69)) {
        return Ok(None);
    }
    Ok(Some(ExitCode::from(status.code().and_then(|n| u8::try_from(n).ok()).unwrap_or(1))))
}

pub(super) fn run(options: &Options) -> Result<ExitCode, Failure> {
    if options.json && options.ask.is_none() && !options.status {
        return Err(Failure::usage("Use --json with --status or --ask."));
    }
    let exe = std::env::current_exe().and_then(std::fs::canonicalize).map_err(super::io_failure)?;
    let parent = exe.parent().ok_or_else(|| missing("Missing installation directory."))?;
    let bin =
        if bundled_profile(&exe) { parent.join("../Resources/Grok").canonicalize().map_err(super::io_failure)? } else { parent.to_owned() };
    let sibling = |name: &str| bin.join(format!("{name}{}", std::env::consts::EXE_SUFFIX));
    let portos = sibling("portos");
    let tray = sibling("portos-tray");
    let plugins = portos_config::bundled_plugin_dirs_beside(&portos);
    if !portos.is_file() || !plugins.iter().any(|d| d.join("agent/plugin.toml").is_file()) {
        return Err(missing("Install the full Port OS Wifedive desktop package with its agent plugin for Grok."));
    }
    let profile = options.home.clone().or_else(|| {
        if bundled_profile(&exe) && std::env::var_os(portos_config::HOME_ENV).is_none_or(|v| v.is_empty()) {
            std::env::var_os("HOME").map(|p| PathBuf::from(p).join(".portos-grok"))
        } else {
            None
        }
    });
    let home = Home::resolve(profile).map_err(|e| Failure::usage(e.to_string()))?;
    // The worker changes directory before opening the account and launching MCP.
    // Anchor relative profiles here, while still in the caller's directory.
    let root = std::path::absolute(home.root()).map_err(super::io_failure)?;
    let command = |program: &Path| {
        let mut cmd = Command::new(program);
        cmd.env(portos_config::HOME_ENV, &root).arg("--home").arg(&root);
        if program == portos && std::env::var("SKYDIVE_ERROR_FORMAT").is_ok_and(|value| value == "json") {
            cmd.env("PORTOS_ERROR_FORMAT", "json");
        }
        cmd
    };
    let mut cli = command(&portos);
    if options.json {
        cli.arg("--json");
    }
    cli.arg("agent");
    if options.status {
        cli.args(["doctor", "--grok"]);
        return execute(cli);
    }
    if let Some(task) = &options.ask {
        cli.arg("grok-ask");
        if task != "-" {
            cli.arg("--").arg(task);
        }
        return execute(cli);
    }
    if !options.login && !tray.is_file() {
        return Err(missing("This install has no tray. Use wifedive grok --login or install the full desktop archive."));
    }
    let first = portos_config::needs_droid_setup(&home).map_err(|e| Failure(RpcError::new(error_codes::INVALID_CONFIG, e.to_string())))?;
    // Reconcile the macOS droid even for login or an already-open tray.
    // Never provision a Skydive call plugin as part of Grok setup.
    let reconcile = cfg!(target_os = "macos") && !plugins.iter().any(|d| d.join("wifedive").exists());
    let check_bundle = || provision(command(&portos).args(["wifedive", "setup-bundled"]), false);
    if first {
        // A plugin can be present without an instance. Check its origin
        // before agent setup gets a chance to replace a custom release.
        if reconcile
            && home.plugins_dir().join("agent").exists()
            && let Some(code) = check_bundle()?
        {
            return Ok(code);
        }
        if let Some(code) = provision(command(&portos).args(["agent", "setup", "--grok-default"]), true)? {
            return Ok(code);
        }
    }
    // A Finder launch has no terminal. Let the tray present repair guidance
    // in its startup window instead of writing the only copy to stderr.
    let finder = !first && bundled_profile(&exe) && std::env::args_os().len() == 1;
    if reconcile
        && !finder
        && let Some(code) = check_bundle()?
    {
        return Ok(code);
    }
    if options.login {
        cli.arg("grok-login");
        return execute(cli);
    }
    let mut open = command(&tray);
    open.arg(if options.settings {
        "--settings"
    } else if first {
        "--setup"
    } else {
        "--grok"
    });
    execute(open)
}
