//! Separately confirmed application permissions. The window never supplies
//! a plugin path, instance name or arbitrary CLI arguments.
use crate::portos::Portos;
use serde_json::{Value, json};

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Action {
    Status,
    Allow(Vec<String>),
    Off,
}

impl Action {
    pub(super) fn parse(msg: &Value) -> Option<Self> {
        match msg["action"].as_str()? {
            "status" => Some(Self::Status),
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
pub fn run(portos: &dyn Portos, action: &Action) -> Value {
    let mut args = vec!["--json", "agent", "computer-access"];
    match action {
        Action::Status => {}
        Action::Allow(apps) => {
            for app in apps {
                args.extend(["--app", app]);
            }
        }
        Action::Off => args.push("--off"),
    }
    let result = match portos.run(&args) {
        Ok(out) if out.code == 0 && out.json()["mcpEnabled"].is_boolean() => out.json(),
        Ok(out) if out.code != 0 => {
            let message = out.message();
            json!({"error":message.lines().next().unwrap_or("Check your computer access settings.")})
        }
        _ => json!({"error":"Port OS could not confirm computer access. Check its status before making another change."}),
    };
    json!({"computerAccess":result})
}
