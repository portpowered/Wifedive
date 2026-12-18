//! Status from the authenticated avatar page and the optional Settings probe.

use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_input::chord::{DEFAULT_SHORTCUT, shortcut};
use portos_windows_desktop::{CallHotkey, HotkeyError, HotkeyRegistrar, WindowsRegistrar};
use serde_json::{Value, json};

use crate::deps::ConfigCell;

/// Accept a press only from the configured shortcut while the avatar owns it.
/// Its identifier is used to read the surviving keys after hook installation.
pub(crate) fn confirmed_press(config: &ConfigCell, body: &Value) -> Option<[u32; 2]> {
    let press = serde_json::from_value(body.get("shortcut_press")?.clone()).ok()?;
    let config = config.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    let binding = shortcut(config.as_ref()?.hotkey.as_deref()?).ok()?;
    CallHotkey::present(std::process::id(), binding).then_some(press)
}

pub(crate) struct Report {
    worker: u32,
    binding: [u8; 2],
    avatar: u32,
    outcome: Outcome,
}

#[derive(Clone, Copy)]
enum Outcome {
    Registered,
    Taken { native_code: u32 },
    NativeFailure { native_code: u32 },
}

impl Report {
    fn read(value: &Value) -> Option<Self> {
        let native = || u32::try_from(value["nativeCode"].as_u64()?).ok();
        let outcome = match value["outcome"].as_str()? {
            "registered" => Outcome::Registered,
            "taken" => Outcome::Taken { native_code: native()? },
            "native_failure" => Outcome::NativeFailure { native_code: native()? },
            _ => return None,
        };
        Some(Self {
            worker: u32::try_from(value["worker"].as_u64()?).ok()?,
            binding: serde_json::from_value(value["binding"].clone()).ok()?,
            avatar: u32::try_from(value["avatar"].as_u64()?).ok()?,
            outcome,
        })
    }
}

impl Outcome {
    fn status(self, status: &mut Value, name: &str) {
        let (registration, error) = match self {
            Self::Registered => ("registered", None),
            Self::Taken { native_code } => ("taken", Some(HotkeyError { code: native_code, conflict: true })),
            Self::NativeFailure { native_code } => ("native_failure", Some(HotkeyError { code: native_code, conflict: false })),
        };
        status["hotkeyRegistration"] = json!(registration);
        if let Some(error) = error {
            status["hotkeyError"] = json!(failure(name, error));
        }
    }
}

fn failure(name: &str, error: HotkeyError) -> RpcError {
    if error.is_conflict() {
        let label = name
            .split('+')
            .map(|word| {
                let mut letters = word.chars();
                letters.next().map_or_else(String::new, |first| format!("{}{}", first.to_ascii_uppercase(), letters.as_str()))
            })
            .collect::<Vec<_>>()
            .join("+");
        return RpcError::new(error_codes::CONFLICT, format!("{label} is in use by another program"))
            .with_data("reason", json!("HOTKEY_IN_USE"))
            .with_data("nativeCode", json!(error.code));
    }
    RpcError::new(error_codes::UNAVAILABLE, format!("Windows could not register the shortcut (code {}).", error.code))
        .with_data("reason", json!("HOTKEY_REGISTRATION_FAILED"))
        .with_data("nativeCode", json!(error.code))
}

pub(crate) fn status(status: &mut Value, configured: Option<&str>, body: &Value, saved: &mut Option<Report>) {
    let worker = std::process::id();
    let binding = configured.and_then(|text| shortcut(text).ok());
    if let Some(report) = Report::read(&body["hotkey_report"])
        && report.worker == worker
        && Some(report.binding) == binding
    {
        *saved = Some(report);
    }
    if let Some(binding) = binding {
        status["hotkeyWorker"] = json!(worker);
        status["hotkeyChord"] = json!(binding);
        let report = saved.as_ref().filter(|r| r.binding == binding && portos_windows_desktop::process_exe(r.avatar).is_some());
        status["hotkeyRegistered"] = json!(report.is_some_and(|r| matches!(r.outcome, Outcome::Registered)));
        if let Some(report) = report {
            report.outcome.status(status, configured.unwrap_or(DEFAULT_SHORTCUT));
        }
    }
    if let Some(probe) = body.get("check_hotkey") {
        let active = binding.filter(|&binding| CallHotkey::present(worker, binding));
        probe_status(status, probe, configured, active);
    }
}

fn probe_status(status: &mut Value, probe: &Value, configured: Option<&str>, active: Option<[u8; 2]>) {
    let value = if *probe == true { json!(configured.unwrap_or(DEFAULT_SHORTCUT)) } else { probe.clone() };
    let result = crate::config::hotkey(&value).and_then(|name| {
        if let Some(name) = name
            && let Ok(binding) = shortcut(&name)
            && Some(binding) != active
        {
            WindowsRegistrar.probe(binding).map_err(|error| failure(&name, error))?;
        }
        Ok(())
    });
    status["hotkeyProbe"] = json!(result.is_ok());
    status.as_object_mut().and_then(|map| map.remove("hotkeyError"));
    if let Err(error) = result {
        status["hotkeyError"] = json!(error);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_native_registration_conflict_gets_the_conflict_message() {
        let conflict = failure(DEFAULT_SHORTCUT, HotkeyError { code: 1409, conflict: true });
        assert_eq!(conflict.kind(), Some("CONFLICT"));
        assert_eq!(conflict.message, "Ctrl+Alt+W is in use by another program");
        assert_eq!(conflict.data.as_ref().map(|d| &d["reason"]), Some(&json!("HOTKEY_IN_USE")));
        for error in [HotkeyError { code: 1409, conflict: false }, HotkeyError { code: 5, conflict: true }] {
            let failure = failure(DEFAULT_SHORTCUT, error);
            assert_eq!(failure.kind(), Some("UNAVAILABLE"));
            assert_eq!(
                failure.data.map(|d| (d["reason"].clone(), d["nativeCode"].clone())),
                Some((json!("HOTKEY_REGISTRATION_FAILED"), json!(error.code)))
            );
            assert!(!failure.message.contains("in use"));
        }
    }
}
