//! Keep the shortcut on the avatar's message loop. The page owns the call button,
//! including a click still waiting for its first frame.

use portos_windows_desktop::WindowsRegistrar;
pub use portos_windows_desktop::{HotkeyError, HotkeyRegistrar};
use serde_json::{Value, json};

use crate::avatar::ShortcutPress;

/// Which worker asked for which binding (modifier bits and virtual key).
pub type Target = (u32, [u8; 2]);

/// Run the same click handler as the button, carrying the confirmed press to Talk.
#[must_use]
pub fn press_script(press: ShortcutPress) -> String {
    format!("window.portosCallShortcut?.({press:?})")
}

/// The native registration report sent through the avatar page.
#[must_use]
pub fn registration_report((worker, binding): Target, result: Result<(), HotkeyError>) -> Value {
    let mut report = match result {
        Ok(()) => json!({"outcome": "registered"}),
        Err(error) => json!({
            "outcome": if error.is_conflict() { "taken" } else { "native_failure" },
            "nativeCode": error.code,
        }),
    };
    report["worker"] = json!(worker);
    report["binding"] = json!(binding);
    report
}

pub struct Hotkey<R: HotkeyRegistrar = WindowsRegistrar> {
    registrar: R,
    current: Option<(Target, Result<R::Lease, HotkeyError>)>,
}

impl<R: HotkeyRegistrar + Default> Default for Hotkey<R> {
    fn default() -> Self {
        Self::new(R::default())
    }
}

impl<R: HotkeyRegistrar> Hotkey<R> {
    #[must_use]
    pub const fn new(registrar: R) -> Self {
        Self { registrar, current: None }
    }

    /// Release the old binding before registering a different chord or worker.
    /// A failed attempt stays visible until the request changes or the avatar reopens.
    pub fn follow(&mut self, target: Option<Target>, press: impl Fn(ShortcutPress) + 'static) -> Option<Result<(), HotkeyError>> {
        if self.current.as_ref().map(|(target, _)| *target) != target {
            self.current = None;
            self.current = target.map(|target| (target, self.registrar.register(target, press)));
        }
        self.current.as_ref().map(|(_, result)| result.as_ref().map(|_| ()).map_err(|e| *e))
    }

    /// Queued native presses can outlive their registration.
    pub fn owns(&self, target: Target) -> bool {
        self.current.as_ref().is_some_and(|(active, result)| *active == target && result.is_ok())
    }
}

#[cfg(test)]
mod tests;
