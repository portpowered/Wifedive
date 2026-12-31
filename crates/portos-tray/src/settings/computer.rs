//! Separately confirmed application permissions. The window never supplies
//! a plugin path, instance name or arbitrary CLI arguments.
use crate::portos::{Cli, Portos};
#[cfg(target_os = "macos")]
mod mac;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Status,
    Allow(Vec<String>),
    Off,
    Open(Privacy),
}

/// Only these local destinations can be opened, never a URL or path from
/// the settings page. Opening a panel does not request or grant permission.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Privacy {
    Accessibility,
    ScreenRecording,
    RevealHelper,
}

impl Privacy {
    fn allowed(self, state: &Value) -> bool {
        let input = state["inputPermission"] == "denied";
        let capture = state["capturePermission"] == "denied";
        state["platform"] == "macos"
            && state["problem"].is_null()
            && state["enabled"] == true
            && state["mcpEnabled"] == true
            && state["ready"] == false
            && match self {
                Self::Accessibility => input,
                Self::ScreenRecording => capture,
                Self::RevealHelper => input || capture,
            }
    }
}

impl Action {
    pub(super) fn parse(msg: &Value) -> Option<Self> {
        match msg["action"].as_str()? {
            "status" => Some(Self::Status),
            name if msg.as_object()?.len() == 2 => Some(Self::Open(match name {
                "accessibility" => Privacy::Accessibility,
                "screen-recording" => Privacy::ScreenRecording,
                "reveal-helper" => Privacy::RevealHelper,
                _ => return None,
            })),
            "off" if msg["confirmed"] == true => Some(Self::Off),
            "allow" if msg["confirmed"] == true => {
                let apps = serde_json::from_value::<Vec<String>>(msg["apps"].clone()).ok()?;
                portos_config::valid_app_ids(&apps).then_some(Self::Allow(apps))
            }
            _ => None,
        }
    }
}

#[must_use]
pub fn run_local(cli: &Cli, action: &Action) -> Value {
    #[cfg(target_os = "macos")]
    let opener = |destination, id: &str| mac::open(&cli.home, destination, id);
    #[cfg(not(target_os = "macos"))]
    let opener = |_, _: &str| false;
    run(cli, action, opener)
}

/// Re-read the applied grants on each click. Do not open anything after
/// revocation, a profile change or an unsuccessful status check.
#[must_use]
pub fn run(portos: &dyn Portos, action: &Action, open: impl FnOnce(Privacy, &str) -> bool) -> Value {
    let mut args = vec!["--json", "agent", "computer-access"];
    match action {
        Action::Status | Action::Open(_) => {}
        Action::Allow(apps) => {
            for app in apps {
                args.extend(["--app", app]);
            }
        }
        Action::Off => args.push("--off"),
    }
    let mut result = match portos.run(&args) {
        Ok(out) if out.code == 0 && out.json()["mcpEnabled"].is_boolean() => out.json(),
        Ok(out) if out.code != 0 => {
            let message = out.message();
            json!({"error":message.lines().next().unwrap_or("Check your computer access settings.")})
        }
        _ => json!({"error":"Port OS could not confirm computer access. Check its status before making another change."}),
    };
    if let Action::Open(destination) = action
        && destination.allowed(&result)
        && !result["instance"].as_str().is_some_and(|id| open(*destination, id))
    {
        result["openError"] = json!(match destination {
            Privacy::RevealHelper => "Could not verify the installed helper. Check your computer-use bundle before granting permissions.",
            _ => "Open System Settings and choose Privacy & Security to review these permissions.",
        });
    }
    json!({"computerAccess":result})
}
