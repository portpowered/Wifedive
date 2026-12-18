//! The Port OS Wifedive tray's actions, for the droid window's menu: Choose agent,
//! Settings, Usage, Tasks and notes, Setup and Start at sign-in, and Screen (the Choose a screen
//! card's button). The droid runs the `portos-tray` beside `portos` (where
//! the packages put it) for the droid's home, with `--status`,
//! `--choose-agent`, `--settings`, `--usage`, `--tasks`, `--screen`, `--setup` or
//! `--start-at-sign-in on|off`; the tray forwards `--choose-agent`,
//! `--settings`, `--usage`, `--tasks`, `--screen` and `--setup` to the running tray. The home goes in
//! `PORTOS_HOME`, not `--home`, so a Start at sign-in it turns on is the one
//! the installer writes.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde::Serialize;
use tokio::process::Command;

/// How long a `portos-tray` run may take.
const TIMEOUT: Duration = Duration::from_secs(10);

/// Why the menu's items are off: no tray beside `portos`.
pub const NOT_INSTALLED: &str = "The Port OS Wifedive tray isn't installed here";
/// Why Choose agent, Settings and Setup are off: no tray runs for the home.
pub const NOT_RUNNING: &str = "The Port OS Wifedive tray isn't running";

/// The `portos-tray` for a home.
#[derive(Clone, Debug)]
pub struct Tray {
    exe: PathBuf,
    home: PathBuf,
}

/// What the window's menu asks the tray to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TrayAction {
    ChooseAgent,
    /// The Droid settings window.
    Settings,
    Usage,
    /// The Tasks and notes window (Wifedive).
    Tasks,
    /// The Droid settings window at its screen section (Wifedive CX B6).
    Screen,
    Setup,
    StartAtSignIn(bool),
}

impl TrayAction {
    /// The request body: `choose-agent`, `settings`, `usage`, `tasks`, `screen`, `setup`,
    /// `start-at-sign-in on` or `start-at-sign-in off`.
    #[must_use]
    pub fn parse(body: &str) -> Option<Self> {
        match body.trim() {
            "choose-agent" => Some(Self::ChooseAgent),
            "settings" => Some(Self::Settings),
            "usage" => Some(Self::Usage),
            "tasks" => Some(Self::Tasks),
            "screen" => Some(Self::Screen),
            "setup" => Some(Self::Setup),
            "start-at-sign-in on" => Some(Self::StartAtSignIn(true)),
            "start-at-sign-in off" => Some(Self::StartAtSignIn(false)),
            _ => None,
        }
    }

    fn args(self) -> &'static [&'static str] {
        match self {
            Self::ChooseAgent => &["--choose-agent"],
            Self::Settings => &["--settings"],
            Self::Usage => &["--usage"],
            Self::Tasks => &["--tasks"],
            Self::Screen => &["--screen"],
            Self::Setup => &["--setup"],
            Self::StartAtSignIn(true) => &["--start-at-sign-in", "on"],
            Self::StartAtSignIn(false) => &["--start-at-sign-in", "off"],
        }
    }
}

/// What the menu can offer (`GET /v1/tray`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TrayStatus {
    /// A tray is installed and answers.
    pub available: bool,
    /// It runs for this home: Choose agent, Settings and Setup work.
    pub running: bool,
    /// Whether Port OS starts at sign-in; `None` where it cannot.
    pub start_at_sign_in: Option<bool>,
    /// Why something is off, for the menu to show.
    pub reason: Option<String>,
}

impl Tray {
    /// The `portos-tray` beside `portos`, for `home`.
    #[must_use]
    pub fn beside(portos: &Path, home: &Path) -> Tray {
        let dir = portos.parent().unwrap_or_else(|| Path::new("."));
        Tray { exe: dir.join(format!("portos-tray{}", std::env::consts::EXE_SUFFIX)), home: home.to_owned() }
    }

    /// Asks the tray what it can do now.
    pub async fn status(&self) -> TrayStatus {
        if !self.exe.is_file() {
            return TrayStatus { reason: Some(NOT_INSTALLED.into()), ..TrayStatus::default() };
        }
        let out = match self.run(&["--status"]).await {
            Ok(out) => out,
            Err(e) => return TrayStatus { reason: Some(e), ..TrayStatus::default() },
        };
        let Ok(v) = serde_json::from_str::<serde_json::Value>(out.trim()) else {
            return TrayStatus {
                reason: Some("The Port OS Wifedive tray gave an answer the droid does not understand".into()),
                ..TrayStatus::default()
            };
        };
        let running = v["running"].as_bool().unwrap_or(false);
        TrayStatus {
            available: true,
            running,
            start_at_sign_in: v["startAtSignIn"].as_bool(),
            reason: (!running).then(|| NOT_RUNNING.into()),
        }
    }

    /// Does `action`, then says what the menu can do now. Choose agent,
    /// Settings and Setup need a running tray: the droid never starts one
    /// itself.
    ///
    /// # Errors
    /// Why it did not happen, for the menu to show.
    pub async fn act(&self, action: TrayAction) -> Result<TrayStatus, String> {
        let before = self.status().await;
        let usable = match action {
            TrayAction::ChooseAgent
            | TrayAction::Settings
            | TrayAction::Usage
            | TrayAction::Tasks
            | TrayAction::Screen
            | TrayAction::Setup => before.running,
            TrayAction::StartAtSignIn(_) => before.start_at_sign_in.is_some(),
        };
        if !usable {
            return Err(before.reason.unwrap_or_else(|| "Start at sign-in isn't available here".into()));
        }
        self.run(action.args()).await?;
        Ok(self.status().await)
    }

    async fn run(&self, args: &[&str]) -> Result<String, String> {
        let mut cmd = Command::new(&self.exe);
        cmd.args(args).env("PORTOS_HOME", &self.home).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true);
        #[cfg(windows)]
        {
            /// `CREATE_NO_WINDOW`.
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let out = tokio::time::timeout(TIMEOUT, cmd.output())
            .await
            .map_err(|_| "The Port OS Wifedive tray did not answer in time".to_owned())?
            .map_err(|e| format!("Cannot run the Port OS Wifedive tray: {e}"))?;
        if !out.status.success() {
            let said = String::from_utf8_lossy(&out.stderr).trim().to_owned();
            return Err(if said.is_empty() {
                "The Port OS Wifedive tray failed".into()
            } else {
                format!("The Port OS Wifedive tray failed: {said}")
            });
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn tasks_and_notes_is_a_tray_window_like_usage() {
        assert_eq!(TrayAction::parse("tasks"), Some(TrayAction::Tasks));
        assert_eq!(TrayAction::Tasks.args(), ["--tasks"]);
        assert_eq!(TrayAction::Usage.args(), ["--usage"]);
    }
}
