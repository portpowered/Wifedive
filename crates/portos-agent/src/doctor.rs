//! `portos agent doctor`: is this computer ready for the droid?

use std::path::{Path, PathBuf};
use std::process::Command;

use serde::{Deserialize, Serialize};

use crate::codex_bundle::{self, Source};

/// Where the Codex in use came from.
pub use crate::codex_bundle::Source as CodexSource;

/// Where to look.
#[derive(Debug, Clone, Default)]
pub struct DoctorInput {
    /// The instance's `codex_path`, if set.
    pub codex_path: Option<PathBuf>,
    /// The folder of the agent worker, where Port OS ships its Codex.
    pub beside: Option<PathBuf>,
    /// Whether the agent instance file exists.
    pub instance: bool,
    /// The installed agent plugin release, and whether it may load.
    pub plugin: Option<PluginCheck>,
    /// Whether the droid is set to `voice = "realtime"`.
    pub realtime: bool,
    /// The droid's data folder, where it keeps [`REALTIME_EVIDENCE`].
    pub data: Option<PathBuf>,
}

/// The agent plugin release the droid uses, as the trust check sees it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct PluginCheck {
    pub version: String,
    /// `trusted-key`, `bundled`, `allow-unsigned` or `refused`.
    pub trust: String,
    /// Why it may not load, when `trust` is `refused`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct CodexInfo {
    pub path: PathBuf,
    /// Where it came from: `configured` (`codex_path`), `bundled` (shipped
    /// beside the agent worker) or `path` (the first on `PATH`).
    pub source: Source,
    /// `codex --version`'s version, when it ran.
    pub version: Option<String>,
    /// With `voice = "realtime"`: whether [`CODE_MODE_HOST`] is beside this
    /// Codex. The patched Codex runs code mode, which the droid's brain
    /// tools use, through it, and fails at run time without it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub code_mode_host: Option<bool>,
}

/// The program the patched Codex (Echo's patch 0005) needs beside it for
/// code mode, without the platform's executable suffix.
pub const CODE_MODE_HOST: &str = "codex-code-mode-host";

/// [`CODE_MODE_HOST`]'s file name on this platform
/// (`codex-code-mode-host.exe` on Windows).
#[must_use]
pub fn code_mode_host_file() -> String {
    format!("{CODE_MODE_HOST}{}", std::env::consts::EXE_SUFFIX)
}

/// Whether [`code_mode_host_file`] is a file in `codex`'s folder.
fn has_code_mode_host(codex: &Path) -> bool {
    codex.parent().is_some_and(|dir| dir.join(code_mode_host_file()).is_file())
}

/// Whether `voice = "realtime"` works with this Codex, from the droid's
/// last call on the Realtime API with it. Nothing short of a call tells:
/// the patched Codex and the stock one have the same version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct RealtimeCheck {
    /// `works`, `refused` or `unknown` (no call with this Codex yet).
    pub state: String,
    /// What Codex said when it refused.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// The file in the droid's data folder that holds [`RealtimeEvidence`].
pub const REALTIME_EVIDENCE: &str = "realtime-call.json";

/// How the droid's last call on the Realtime API went, and with which Codex.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RealtimeEvidence {
    pub codex: PathBuf,
    /// The Codex file's size and modification time ([`codex_stamp`]): a
    /// Codex replaced since is not judged by the old one's call.
    pub stamp: String,
    pub works: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub refusal: Option<String>,
}

/// The size and modification time of the file at `codex`.
#[must_use]
pub fn codex_stamp(codex: &Path) -> Option<String> {
    let meta = std::fs::metadata(codex).ok()?;
    let modified = meta.modified().ok()?.duration_since(std::time::UNIX_EPOCH).ok()?;
    Some(format!("{} bytes, modified {}.{:09}", meta.len(), modified.as_secs(), modified.subsec_nanos()))
}

/// Keeps how a call on the Realtime API went with `codex`, in `data`, for
/// the doctor. Best effort: a droid that cannot write it still calls.
pub fn record_realtime(data: &Path, codex: &Path, refusal: Option<String>) {
    let Some(stamp) = codex_stamp(codex) else { return };
    let evidence = RealtimeEvidence { codex: codex.to_owned(), stamp, works: refusal.is_none(), refusal };
    if let Ok(text) = serde_json::to_string_pretty(&evidence) {
        let _ = std::fs::write(data.join(REALTIME_EVIDENCE), text);
    }
}

/// What the evidence in `data` says about `voice = "realtime"` with `codex`.
fn realtime_check(data: Option<&Path>, codex: Option<&Path>) -> RealtimeCheck {
    let evidence = data
        .and_then(|d| std::fs::read_to_string(d.join(REALTIME_EVIDENCE)).ok())
        .and_then(|t| serde_json::from_str::<RealtimeEvidence>(&t).ok())
        .filter(|e| codex.is_some_and(|c| e.codex == c && codex_stamp(c).as_deref() == Some(e.stamp.as_str())));
    match evidence {
        Some(e) if e.works => RealtimeCheck { state: "works".into(), refusal: None },
        Some(e) => RealtimeCheck { state: "refused".into(), refusal: e.refusal },
        None => RealtimeCheck { state: "unknown".into(), refusal: None },
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct Doctor {
    /// The selected runtime has its required credentials or executable.
    pub ready: bool,
    /// Only present when Grok is selected. A local presence check, never a network probe.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grok_key_set: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub grok_account_set: Option<bool>,
    pub codex: Option<CodexInfo>,
    /// The Codex version this Port OS ships beside the agent worker
    /// (`codex.release`).
    pub bundled_codex: Option<String>,
    /// `claude` on `PATH`, for handing work to Claude Code.
    pub claude: Option<PathBuf>,
    pub instance: bool,
    /// The installed agent plugin release, when there is one.
    pub plugin: Option<PluginCheck>,
    /// With `voice = "realtime"`: whether it works with this Codex.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub realtime: Option<RealtimeCheck>,
    /// What to do, in order.
    pub advice: Vec<String>,
}

/// How to get Codex.
pub const INSTALL_CODEX: &str = "Run `portos agent setup` from an installed Port OS: its agent plugin ships Codex beside its worker. Or \
                                 set `codex_path` to a Codex you installed (see https://developers.openai.com/codex)";

/// The version in `codex --version` output (`codex-cli 0.171.0`).
#[must_use]
pub fn parse_version(output: &str) -> Option<String> {
    output.split_whitespace().find(|w| w.chars().next().is_some_and(|c| c.is_ascii_digit())).map(str::to_owned)
}

fn version_of(path: &Path) -> Option<String> {
    let mut cmd = Command::new(path);
    cmd.arg("--version").stdin(std::process::Stdio::null());
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd.output().ok().filter(|o| o.status.success())?;
    Some(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn on_path(names: &[&str]) -> Option<PathBuf> {
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path).flat_map(|dir| names.iter().map(move |n| dir.join(n))).find(|p| p.is_file())
}

/// A Grok call uses the instance credential directly. Do not start Codex,
/// even to inspect its version, or access the user's ChatGPT credentials.
#[must_use]
pub fn grok(set: bool, account: bool, plugin: Option<PluginCheck>) -> Doctor {
    let mut advice = Vec::new();
    if !set && account {
        advice.push("Sign in to your X or Grok account in Droid settings.".to_owned());
    } else if !set {
        advice.push("Store the xAI API key with `portos secrets set agent xai-api-key` (read from stdin).".to_owned());
    }
    if let Some(why) = plugin.as_ref().and_then(|p| p.refusal.as_ref()) {
        advice.push(format!("{why}. Run `portos agent setup` to reinstall the bundled release."));
    } else if plugin.is_none() {
        advice.push("Run `portos agent setup` to install the agent plugin.".to_owned());
    }
    Doctor {
        ready: advice.is_empty(),
        grok_key_set: (!account).then_some(set),
        grok_account_set: account.then_some(set),
        codex: None,
        bundled_codex: None,
        claude: None,
        instance: true,
        plugin,
        realtime: None,
        advice,
    }
}

/// Runs the checks. Runs `codex --version`, nothing else: whether
/// `voice = "realtime"` works comes from the droid's last call, and with it
/// whether [`CODE_MODE_HOST`] is beside Codex is checked (advice, like a
/// refused realtime call, not a reason to be not ready). A plugin release
/// that may not load makes the droid not ready.
#[must_use]
pub fn run(input: &DoctorInput) -> Doctor {
    let codex =
        codex_bundle::locate(input.codex_path.as_deref(), input.beside.as_deref()).filter(|(p, _)| p.is_file()).map(|(path, source)| {
            let version = version_of(&path).as_deref().and_then(parse_version);
            let code_mode_host = input.realtime.then(|| has_code_mode_host(&path));
            CodexInfo { path, source, version, code_mode_host }
        });
    let bundled_codex = codex_bundle::pinned_version().map(str::to_owned);
    let realtime = input.realtime.then(|| realtime_check(input.data.as_deref(), codex.as_ref().map(|c| c.path.as_path())));
    let claude = on_path(if cfg!(windows) { &["claude.exe", "claude.cmd"] } else { &["claude"] });
    let mut advice = Vec::new();
    let refusal = input.plugin.as_ref().and_then(|p| p.refusal.clone());
    let ready = codex.as_ref().is_some_and(|c| c.version.is_some()) && refusal.is_none();
    match &codex {
        None => advice.push(INSTALL_CODEX.to_owned()),
        Some(c) if c.version.is_none() => {
            advice.push(format!("{} does not run (`codex --version` failed); reinstall Codex", c.path.display()));
        }
        Some(c) if c.source == Source::Path => advice.push(format!(
            "Using {} from PATH: Port OS ships its own Codex{} beside the agent worker; run `portos agent setup` from an installed Port OS \
             to use it",
            c.path.display(),
            bundled_codex.as_deref().map_or_else(String::new, |v| format!(" {v}"))
        )),
        Some(c) if c.source == Source::Bundled && bundled_codex.is_some() && c.version != bundled_codex => advice.push(format!(
            "The Codex beside the agent worker is {}, not the {} this Port OS ships; run `portos agent setup` to reinstall it",
            c.version.as_deref().unwrap_or("unknown"),
            bundled_codex.as_deref().unwrap_or_default()
        )),
        Some(_) => {}
    }
    if let Some(why) = refusal {
        advice.push(format!("{why}; run `portos agent setup` to reinstall the bundled release"));
    }
    if realtime.as_ref().is_some_and(|r| r.state == "refused") {
        advice.push("This Codex refused `voice = \"realtime\"`: set `voice = \"live\"`, or install Echo's patched Codex".to_owned());
    }
    if let Some(c) = codex.as_ref().filter(|c| c.code_mode_host == Some(false)) {
        let dir = c.path.parent().map_or_else(|| c.path.display().to_string(), |d| d.display().to_string());
        advice.push(format!(
            "{} is not beside this Codex, and code mode (the droid's brain tools) fails without it: copy it from the same patched \
             Codex build (Echo's patch 0005) into {dir}, or set `voice = \"live\"`",
            code_mode_host_file()
        ));
    }
    if !input.instance {
        advice.push("Run `portos agent setup` to add the droid".to_owned());
    }
    if claude.is_none() {
        advice.push("Optional: install Claude Code (`claude`) so the droid can hand work to it".to_owned());
    }
    Doctor {
        ready,
        grok_key_set: None,
        grok_account_set: None,
        codex,
        bundled_codex,
        claude,
        instance: input.instance,
        plugin: input.plugin.clone(),
        realtime,
        advice,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn doctor_parses_the_version() {
        assert_eq!(parse_version("codex-cli 0.171.0\n"), Some("0.171.0".into()));
        assert_eq!(parse_version("nothing here"), None);
    }

    #[test]
    fn realtime_is_judged_by_the_last_call_with_this_codex() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join("codex");
        std::fs::write(&codex, "a codex").unwrap();
        let data = Some(dir.path());
        assert_eq!(realtime_check(data, Some(&codex)).state, "unknown");
        record_realtime(dir.path(), &codex, Some("AVAS realtime calls require realtime v1 or v3".into()));
        let check = realtime_check(data, Some(&codex));
        assert_eq!((check.state.as_str(), check.refusal.as_deref()), ("refused", Some("AVAS realtime calls require realtime v1 or v3")));
        record_realtime(dir.path(), &codex, None);
        assert_eq!(realtime_check(data, Some(&codex)), RealtimeCheck { state: "works".into(), refusal: None });
        // Another Codex in its place: not judged by the old one's call.
        std::fs::write(&codex, "another codex, longer").unwrap();
        assert_eq!(realtime_check(data, Some(&codex)).state, "unknown");
    }

    #[test]
    fn missing_codex_advises_install() {
        let dir = tempfile::tempdir().unwrap();
        let d = run(&DoctorInput {
            codex_path: Some(dir.path().join("none")),
            beside: None,
            instance: false,
            plugin: None,
            realtime: false,
            data: None,
        });
        assert!(!d.ready);
        assert_eq!(d.codex, None);
        assert_eq!(d.advice[0], INSTALL_CODEX);
    }

    #[test]
    fn realtime_needs_the_code_mode_host_beside_codex() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join(format!("codex{}", std::env::consts::EXE_SUFFIX));
        std::fs::write(&codex, "a codex").unwrap();
        let input = |realtime| DoctorInput {
            codex_path: Some(codex.clone()),
            beside: None,
            instance: true,
            plugin: None,
            realtime,
            data: Some(dir.path().to_owned()),
        };
        let about_host = |d: &Doctor| d.advice.iter().any(|a| a.contains(CODE_MODE_HOST));

        // Without it: reported, with advice, as a refused call is.
        let d = run(&input(true));
        assert_eq!(d.codex.as_ref().unwrap().code_mode_host, Some(false));
        let advice = d.advice.iter().find(|a| a.contains(CODE_MODE_HOST)).unwrap();
        assert!(advice.starts_with(&format!("{} is not beside this Codex", code_mode_host_file())), "{advice}");
        assert!(advice.contains(&dir.path().display().to_string()) && advice.contains("voice = \"live\""), "{advice}");
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!(json["codex"]["code_mode_host"], false, "{json}");

        // `voice = "live"`: not checked, not reported.
        let d = run(&input(false));
        assert_eq!(d.codex.as_ref().unwrap().code_mode_host, None);
        assert!(!about_host(&d), "{:?}", d.advice);
        assert!(serde_json::to_value(&d).unwrap()["codex"].get("code_mode_host").is_none());

        // With it beside Codex: no advice.
        std::fs::write(dir.path().join(code_mode_host_file()), "a host").unwrap();
        let d = run(&input(true));
        assert_eq!(d.codex.as_ref().unwrap().code_mode_host, Some(true));
        assert!(!about_host(&d), "{:?}", d.advice);
    }

    #[test]
    fn the_bundled_codex_is_reported_with_the_version_port_os_ships() {
        let dir = tempfile::tempdir().unwrap();
        let codex = dir.path().join(if cfg!(windows) { "codex.cmd" } else { "codex" });
        // A stand-in that answers `--version` with another release.
        if cfg!(windows) {
            std::fs::write(&codex, "@echo codex-cli 0.0.1\r\n").unwrap();
        } else {
            std::fs::write(&codex, "#!/bin/sh\necho codex-cli 0.0.1\n").unwrap();
            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt as _;
                std::fs::set_permissions(&codex, std::fs::Permissions::from_mode(0o755)).unwrap();
            }
        }
        let d = run(&DoctorInput {
            codex_path: None,
            beside: Some(dir.path().to_owned()),
            instance: true,
            plugin: None,
            realtime: false,
            data: None,
        });
        let c = d.codex.as_ref().unwrap();
        assert_eq!((c.path.as_path(), c.source, c.version.as_deref()), (codex.as_path(), Source::Bundled, Some("0.0.1")));
        assert_eq!(d.bundled_codex.as_deref(), codex_bundle::pinned_version());
        let advice = d.advice.iter().find(|a| a.starts_with("The Codex beside the agent worker is 0.0.1")).unwrap();
        assert!(advice.contains(codex_bundle::pinned_version().unwrap()), "{advice}");
        let json = serde_json::to_value(&d).unwrap();
        assert_eq!((json["codex"]["source"].as_str(), json["bundled_codex"].as_str()), (Some("bundled"), codex_bundle::pinned_version()));
        // codex_path overrides it.
        let d = run(&DoctorInput {
            codex_path: Some(codex.clone()),
            beside: Some(dir.path().to_owned()),
            instance: true,
            plugin: None,
            realtime: false,
            data: None,
        });
        assert_eq!(d.codex.unwrap().source, Source::Configured);
    }

    #[test]
    fn a_refused_plugin_is_not_ready_and_says_why() {
        let plugin = PluginCheck { version: "0.1.0".into(), trust: "refused".into(), refusal: Some("plugin agent is unsigned".into()) };
        let d = run(&DoctorInput { codex_path: None, beside: None, instance: true, plugin: Some(plugin), realtime: false, data: None });
        assert!(!d.ready);
        assert!(d.advice.iter().any(|a| a.starts_with("plugin agent is unsigned; run `portos agent setup`")), "{:?}", d.advice);
    }
}
