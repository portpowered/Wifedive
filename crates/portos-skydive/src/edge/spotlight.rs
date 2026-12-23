//! W19 window selection. Never log titles, process names or queries.
use portos_computer_use::grant::{GrantRefusal, WindowId, WindowInfo};
use portos_jsonrpc::{RpcError, error_codes};
use portos_skydive_input::edge::SpotlightError;
use std::sync::{Mutex, PoisonError};
use std::time::{Duration, Instant};

use super::grant::{SharedGrant, WindowProbe};

pub struct Candidate {
    pub info: WindowInfo,
    pub title: String,
}

/// Preserve `EnumWindows` front-to-back order for windows whose activation
/// predates the call. Track observed foreground changes even across minimization.
#[derive(Debug, Default)]
pub(crate) struct Recent(Mutex<Vec<WindowId>>);

impl Recent {
    #[cfg(any(windows, test))]
    pub fn observe(&self, id: WindowId) {
        const HISTORY: usize = 128;
        let mut recent = self.0.lock().unwrap_or_else(PoisonError::into_inner);
        if recent.first() != Some(&id) {
            recent.retain(|w| *w != id);
            recent.insert(0, id);
            recent.truncate(HISTORY);
        }
    }

    fn best(&self, windows: Vec<Candidate>, monitor: &str, query: &str) -> Option<WindowInfo> {
        let recent = self.0.lock().unwrap_or_else(PoisonError::into_inner).clone();
        let query = query.to_lowercase();
        windows
            .into_iter()
            .filter(|w| w.info.monitor.as_deref() == Some(monitor))
            .filter_map(|w| {
                let prefix = [w.info.app_id.as_str(), &w.title]
                    .into_iter()
                    .map(str::to_lowercase)
                    .filter(|s| s.contains(&query))
                    .map(|s| s.starts_with(&query))
                    .max()?;
                let position = recent.iter().position(|id| *id == w.info.window_id).unwrap_or(usize::MAX);
                Some(((!prefix, position), w.info))
            })
            .min_by_key(|(rank, _)| *rank)
            .map(|(_, info)| info)
    }
}

/// Preserve the RPC classification only. Messages can contain an app name, title or query.
pub(super) fn failure(error: RpcError) -> SpotlightError {
    let kind = error.kind().unwrap_or("UNAVAILABLE").to_owned();
    let reason = error.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or("SESSION_UNAVAILABLE").to_owned();
    tracing::info!(%kind, %reason, "Spotlight resolution failed");
    SpotlightError { kind, reason }
}

fn unavailable() -> RpcError {
    RpcError::new(error_codes::UNAVAILABLE, "Spotlight cannot access the desktop").with_data("reason", "SESSION_UNAVAILABLE".into())
}

fn denied() -> RpcError {
    RpcError::new(error_codes::DENIED, "Windows refused foreground activation").with_data("reason", "PERMISSION_DENIED".into())
}

fn unknown() -> RpcError {
    RpcError::new(error_codes::OUTCOME_UNKNOWN, "Window activation was not confirmed").with_data("reason", "OUTCOME_UNKNOWN".into())
}

fn check_target(probe: &dyn WindowProbe, grant: &SharedGrant, target: &WindowInfo) -> Result<(), RpcError> {
    // Re-probe the winner. Never turn a refused or vanished window into a launch.
    let window = probe
        .refresh(target.window_id)
        .filter(|w| w.window_id == target.window_id && w.process_id == target.process_id)
        .ok_or_else(|| RpcError::new(error_codes::CONFLICT, "Window changed").with_data("reason", "STALE_OBSERVATION".into()))?;
    let check = grant.lock().unwrap_or_else(PoisonError::into_inner).check_focus(window);
    check.map_err(Into::into)
}

pub(super) fn resolve(
    probe: &dyn WindowProbe,
    grant: &SharedGrant,
    recent: &Recent,
    query: &str,
    permitted: &dyn Fn() -> bool,
) -> Result<(), RpcError> {
    let monitor = grant.lock().unwrap_or_else(PoisonError::into_inner).display().map(|d| d.id.clone()).ok_or(GrantRefusal::NoGrant)?;
    let windows = probe.candidates().ok_or_else(unavailable)?;
    if !permitted() {
        return Err(GrantRefusal::NoGrant.into());
    }
    if let Some(target) = recent.best(windows, &monitor, query) {
        return activate(probe, grant, &target, permitted, Instant::now() + ACTIVATION_LIMIT);
    }
    match probe.open(grant, query, permitted)? {
        true => Ok(()),
        false if !permitted() => Err(GrantRefusal::NoGrant.into()),
        false => Err(RpcError::new(error_codes::NOT_FOUND, "No matching application").with_data("reason", "UNKNOWN_APPLICATION".into())),
    }
}

// Both async transitions share one deadline on the input thread.
const ACTIVATION_LIMIT: Duration = Duration::from_millis(500);
const POLL: Duration = Duration::from_millis(5);

fn wait_until(deadline: Instant, permitted: &dyn Fn() -> bool, ready: impl Fn() -> bool) -> Result<(), RpcError> {
    while permitted() && Instant::now() < deadline {
        if ready() {
            return Ok(());
        }
        std::thread::park_timeout(POLL.min(deadline.saturating_duration_since(Instant::now())));
    }
    Err(unknown())
}

fn activate(
    probe: &dyn WindowProbe,
    grant: &SharedGrant,
    target: &WindowInfo,
    permitted: &dyn Fn() -> bool,
    deadline: Instant,
) -> Result<(), RpcError> {
    check_target(probe, grant, target)?;
    if !permitted() {
        return Err(GrantRefusal::NoGrant.into());
    }
    if !probe.minimized(target) && probe.in_front(target) {
        return Ok(());
    }
    // The worker calls SetForegroundWindow. Windows must already permit this worker
    // to take foreground rights. Never delegate them to the app or simulate input.
    if !probe.allow_foreground(std::process::id()) {
        return Err(denied());
    }
    let mut restored = false;
    if probe.minimized(target) {
        if !permitted() || Instant::now() >= deadline || !probe.restore(target) {
            return Err(denied());
        }
        restored = true;
        wait_until(deadline, permitted, || !probe.minimized(target))?;
        check_target(probe, grant, target)?;
    }
    if !probe.in_front(target) {
        // An accepted restore also asks Windows to activate the window, so once one
        // was sent, a lapsed deadline or grant leaves the outcome open, not refused.
        if !permitted() || Instant::now() >= deadline {
            return Err(if restored { unknown() } else { denied() });
        }
        if !probe.focus(target) {
            return Err(denied());
        }
    }
    wait_until(deadline, permitted, || !probe.minimized(target) && probe.in_front(target))
}

#[cfg(windows)]
pub(crate) fn open(grant: &SharedGrant, query: &str, permitted: &dyn Fn() -> bool) -> Result<bool, RpcError> {
    use portos_computer_use::{DisplayGrant, LocalBackend};
    let backend = LocalBackend::named("native").ok_or_else(unavailable)?;
    let runtime = tokio::runtime::Builder::new_current_thread().enable_time().build().map_err(|_| unavailable())?;
    let result = runtime.block_on(DisplayGrant::open_application(grant, &backend, query, permitted));
    // A blocked shell operation already has the backend's timeout. Do not wait
    // indefinitely for a timed-out blocking task during executor shutdown.
    runtime.shutdown_background();
    result
}

#[cfg(test)]
mod tests {
    use super::*;
    use portos_computer_use::grant::Elevation;

    fn window(id: u64, app: &str, title: &str, monitor: &str) -> Candidate {
        Candidate {
            info: WindowInfo {
                window_id: WindowId(id),
                process_id: 0,
                app_id: app.into(),
                elevation: Elevation::No,
                monitor: Some(monitor.into()),
            },
            title: title.into(),
        }
    }

    #[test]
    fn prefixes_beat_substrings_and_mru_breaks_ties_on_the_granted_display() {
        let list = || {
            vec![
                window(1, "note.exe", "", "other"),
                window(2, "OneNote.exe", "", "main"),
                window(3, "editor.exe", "NOTES", "main"),
                window(4, "Notepad.exe", "Untitled", "main"),
            ]
        };
        let recent = Recent::default();
        let best = || recent.best(list(), "main", "NoTe").map(|w| w.window_id);
        assert_eq!(best(), Some(WindowId(3)));
        recent.observe(WindowId(4));
        recent.observe(WindowId(2));
        recent.observe(WindowId(1));
        assert_eq!(best(), Some(WindowId(4)));
        recent.observe(WindowId(3));
        assert_eq!(best(), Some(WindowId(3)));
        assert_eq!(recent.best(list(), "main", "PAD").map(|w| w.window_id), Some(WindowId(4)));
    }
}
