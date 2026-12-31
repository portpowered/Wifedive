//! The backends this build can run in-process, chosen by name: the
//! instance's `backend` setting in the worker, `--backend` in the helper.

use crate::backend::{AppRef, BackendCapabilities, BackendResult, ComputerBackend, NativeObservation, ValidatedAction, WindowRef};
use crate::fake::FakeBackend;
#[cfg(target_os = "linux")]
use crate::native_linux::LinuxBackend;
#[cfg(windows)]
use crate::native_windows::WindowsBackend;

/// One in-process backend.
#[derive(Clone)]
pub enum LocalBackend {
    Fake(FakeBackend),
    #[cfg(windows)]
    Native(WindowsBackend),
    #[cfg(target_os = "linux")]
    Native(LinuxBackend),
    #[cfg(target_os = "macos")]
    Native(crate::native_macos::MacBackend),
}

impl LocalBackend {
    /// The names [`LocalBackend::named`] accepts on this system.
    pub const KINDS: &[&str] = if cfg!(any(windows, target_os = "linux", target_os = "macos")) { &["native", "fake"] } else { &["fake"] };

    /// The backend called `kind`, if this build has it.
    #[must_use]
    pub fn named(kind: &str) -> Option<Self> {
        match kind {
            "fake" => Some(Self::Fake(FakeBackend::default())),
            #[cfg(windows)]
            "native" => Some(Self::Native(WindowsBackend::new())),
            #[cfg(target_os = "linux")]
            "native" => Some(Self::Native(LinuxBackend::new())),
            #[cfg(target_os = "macos")]
            "native" => Some(Self::Native(crate::native_macos::MacBackend::default())),
            _ => None,
        }
    }
}

/// Calls the same method on whichever backend this is.
macro_rules! each {
    ($self:ident, $b:ident => $call:expr) => {
        match $self {
            LocalBackend::Fake($b) => $call,
            #[cfg(any(windows, target_os = "linux", target_os = "macos"))]
            LocalBackend::Native($b) => $call,
        }
    };
}

impl ComputerBackend for LocalBackend {
    fn capabilities(&self) -> BackendCapabilities {
        each!(self, b => b.capabilities())
    }

    fn interactive_session_available(&self) -> bool {
        each!(self, b => b.interactive_session_available())
    }

    async fn applications(&self) -> BackendResult<Vec<AppRef>> {
        each!(self, b => b.applications().await)
    }

    async fn windows(&self, app_id: &str) -> BackendResult<Vec<WindowRef>> {
        each!(self, b => b.windows(app_id).await)
    }

    async fn all_windows(&self) -> BackendResult<Vec<WindowRef>> {
        each!(self, b => b.all_windows().await)
    }

    async fn observe(&self, window_id: &str) -> BackendResult<NativeObservation> {
        each!(self, b => b.observe(window_id).await)
    }

    async fn capture_display(&self) -> BackendResult<NativeObservation> {
        each!(self, b => b.capture_display().await)
    }

    async fn act(&self, action: ValidatedAction) -> BackendResult<()> {
        each!(self, b => b.act(action).await)
    }

    async fn resolve_application(&self, name: &str) -> BackendResult<AppRef> {
        each!(self, b => b.resolve_application(name).await)
    }

    async fn default_browser(&self) -> BackendResult<AppRef> {
        each!(self, b => b.default_browser().await)
    }

    async fn open(&self, app_id: &str, url: Option<&str>) -> BackendResult<()> {
        each!(self, b => b.open(app_id, url).await)
    }

    async fn focus(&self, window_id: &str) -> BackendResult<()> {
        each!(self, b => b.focus(window_id).await)
    }

    async fn watch_person(&self, watch: bool) {
        each!(self, b => b.watch_person(watch).await);
    }

    async fn person_idle(&self) -> Option<u64> {
        each!(self, b => b.person_idle().await)
    }

    async fn release_input(&self) -> BackendResult<()> {
        each!(self, b => b.release_input().await)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_listed_kind_is_built_and_reports_its_name() {
        for kind in LocalBackend::KINDS {
            let b = LocalBackend::named(kind);
            assert_eq!(b.map(|b| b.capabilities().kind).as_deref(), Some(*kind));
        }
        assert!(LocalBackend::named("quartz").is_none());
    }
}
