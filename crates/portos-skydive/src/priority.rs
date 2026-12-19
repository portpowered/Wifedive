//! Threads that must keep a deadline: the loop's 5 ms tick (core spec 3.1) on a busy computer, and
//! the media lane, which waits on the encoder for every frame.
//!
//! [`TimeCritical::enter`] raises the calling thread until the guard is dropped, on that thread. On
//! Windows it joins an MMCSS task (or runs at the highest normal priority when it cannot) and opts
//! out of power throttling (`EcoQoS`, `os::TimeCritical`); elsewhere it does nothing.
//! [`TimeCritical::above_normal`] raises it to above-normal priority instead of MMCSS, with the
//! same opt-out.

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
pub use crate::os::TimeCritical;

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

#[cfg(all(test, windows))]
mod tests {
    use super::*;

    #[test]
    fn a_thread_is_raised_while_it_holds_the_guard() {
        std::thread::spawn(|| {
            let critical = TimeCritical::enter(Task::Games);
            // MMCSS can be off on a server or in a container; the fallback priority always works.
            assert!(critical.in_mmcss() || critical.raised(), "joined MMCSS or raised the priority");
            drop(critical);
            // A second guard on the same thread works after the first was reverted.
            let again = TimeCritical::enter(Task::ProAudio);
            assert!(again.in_mmcss() || again.raised());
            drop(again);
            let above = TimeCritical::above_normal();
            assert!(above.raised() && !above.in_mmcss(), "above normal, not MMCSS");
        })
        .join()
        .unwrap();
    }
}
