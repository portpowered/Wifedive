//! What the engine needs from the operating system to keep time and keep its file: the loop's wait
//! between ticks ([`Waker`]), a thread raised for a deadline ([`TimeCritical`]) and an atomic file
//! replace ([`replace_file`]).
//!
//! On Windows these are the Win32 calls in `windows.rs`: a high-resolution waitable timer, an MMCSS
//! task with power throttling off, and a write-through `MoveFileExW`. Elsewhere they are portable
//! stand-ins: a condition variable, the thread's own scheduling, and `rename` (POSIX `rename` is
//! atomic; the store syncs the file's data before it).

/// The MMCSS task a thread joins (`HKLM\SOFTWARE\Microsoft\Windows NT\CurrentVersion\Multimedia\SystemProfile\Tasks`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Task {
    /// "Games": scheduled above normal work, below "Pro Audio".
    Games,
    /// "Pro Audio": the highest of the default tasks.
    ProAudio,
}

impl Task {
    /// The task's name in the registry.
    #[must_use]
    pub const fn mmcss_name(self) -> &'static str {
        match self {
            Self::Games => "Games",
            Self::ProAudio => "Pro Audio",
        }
    }
}

#[cfg(windows)]
#[allow(unsafe_code)]
mod windows;

#[cfg(windows)]
pub use windows::{LoopWaker as Waker, TimeCritical, replace_file};

/// Not Windows (development builds only): the thread keeps its scheduling.
#[cfg(not(windows))]
#[derive(Debug)]
pub struct TimeCritical;

#[cfg(not(windows))]
impl TimeCritical {
    #[must_use]
    pub const fn enter(_task: Task) -> Self {
        Self
    }

    #[must_use]
    pub const fn above_normal() -> Self {
        Self
    }

    #[must_use]
    pub const fn raised(&self) -> bool {
        false
    }

    #[must_use]
    pub const fn unthrottled(&self) -> bool {
        false
    }
}

/// Replaces `to` with `from` in one step.
///
/// # Errors
/// The system's: nothing was replaced.
#[cfg(not(windows))]
pub fn replace_file(from: &std::path::Path, to: &std::path::Path) -> std::io::Result<()> {
    std::fs::rename(from, to)
}

/// Not Windows (development builds only): a condition variable, whose timeouts are precise enough
/// there.
#[cfg(not(windows))]
pub struct Waker {
    woken: std::sync::Mutex<bool>,
    changed: std::sync::Condvar,
}

#[cfg(not(windows))]
impl Waker {
    #[allow(clippy::unnecessary_wraps)] // the Windows one can fail
    pub fn new() -> std::io::Result<Self> {
        Ok(Self { woken: std::sync::Mutex::new(false), changed: std::sync::Condvar::new() })
    }

    pub fn wake(&self) {
        *self.woken.lock().unwrap_or_else(std::sync::PoisonError::into_inner) = true;
        self.changed.notify_all();
    }

    #[allow(clippy::unused_self)] // the Windows one counts its fallbacks
    pub const fn fallbacks(&self) -> u64 {
        0
    }

    pub fn wait(&self, ns: u64) -> bool {
        let end = std::time::Instant::now() + std::time::Duration::from_nanos(ns);
        let mut woken = self.woken.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        while !*woken {
            let left = end.saturating_duration_since(std::time::Instant::now());
            if left.is_zero() {
                return false;
            }
            woken = self.changed.wait_timeout(woken, left).map_or_else(|p| p.into_inner().0, |(g, _)| g);
        }
        *woken = false;
        true
    }
}
