//! Where the droid's avatar window is, for change detection (the media crate's `Avatar`): its
//! tiles are left out of every change reading, so its animation is not taken for the screen
//! changing. Nothing is left out of capture: the avatar is captured and sent like any window.
//!
//! A thread of its own looks [`POLL`] apart (the window moves, resizes, hides, or the droid's
//! process changes) and leaves a plain value in an [`AvatarCell`]; the capture thread reads a copy
//! once a step. No system call is made on the call's loop or per frame. With no process, or no
//! visible window of it, the avatar is unknown and nothing is masked.

use std::io;
use std::sync::Arc;
use std::sync::mpsc::{RecvTimeoutError, SyncSender, sync_channel};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use portos_skydive_media::change::{Avatar, AvatarCell};

/// How often the avatar's windows are looked up.
pub const POLL: Duration = Duration::from_millis(250);
const THREAD_NAME: &str = "skydive-avatar";

/// The droid's processes as they are now (`start-call`'s `own_processes`, the avatar window's).
pub type Pids = Arc<dyn Fn() -> Vec<u32> + Send + Sync>;

/// The looking thread. Dropped, it ends at once and is joined.
pub struct AvatarWatch {
    cell: Arc<AvatarCell>,
    stop: Option<SyncSender<()>>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for AvatarWatch {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("AvatarWatch").field("avatar", &self.cell.get()).finish_non_exhaustive()
    }
}

impl AvatarWatch {
    /// Looks up the windows of `pids()` with `look` now and every `every` after.
    ///
    /// # Errors
    /// The system refused the thread.
    pub fn start(pids: Pids, mut look: impl FnMut(&[u32]) -> Avatar + Send + 'static, every: Duration) -> io::Result<Self> {
        let cell = Arc::new(AvatarCell::default());
        let (stop, stopped) = sync_channel::<()>(0);
        let shared = Arc::clone(&cell);
        let thread = thread::Builder::new().name(THREAD_NAME.into()).spawn(move || {
            loop {
                let pids = pids();
                shared.set(if pids.is_empty() { Avatar::default() } else { look(&pids) });
                // Ends at once when the watch is dropped (the sender goes).
                if !matches!(stopped.recv_timeout(every), Err(RecvTimeoutError::Timeout)) {
                    break;
                }
            }
        })?;
        Ok(Self { cell, stop: Some(stop), thread: Some(thread) })
    }

    /// Where the windows are left for the capture thread.
    #[must_use]
    pub fn cell(&self) -> Arc<AvatarCell> {
        Arc::clone(&self.cell)
    }
}

impl Drop for AvatarWatch {
    fn drop(&mut self) {
        drop(self.stop.take());
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

/// The visible, not minimized or cloaked, top-level windows of `pids`, in physical pixels (the
/// worker is per-monitor DPI aware).
#[cfg(windows)]
#[must_use]
pub fn look(pids: &[u32]) -> Avatar {
    use portos_skydive_media::change::WindowRect;
    use portos_windows_desktop::{visible_frame, windows_of_process};
    Avatar::new(pids.iter().flat_map(|&pid| windows_of_process(pid)).filter_map(visible_frame).map(|r| WindowRect {
        left: r.left,
        top: r.top,
        right: r.left.saturating_add_unsigned(r.width),
        bottom: r.top.saturating_add_unsigned(r.height),
    }))
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicU32, Ordering};
    use std::time::Instant;

    use portos_skydive_media::MonitorRect;
    use portos_skydive_media::change::WindowRect;

    use super::*;

    const SCREEN: MonitorRect = MonitorRect { left: 0, top: 0, width: 1920, height: 1080, dpi: 96 };

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + Duration::from_secs(10);
        while !done() {
            assert!(Instant::now() < deadline, "{what}");
            thread::yield_now();
        }
    }

    #[test]
    fn the_watch_follows_the_window_and_the_process_and_masks_nothing_without_one() {
        // The droid's process (0: none), and where its window is (x; negative: minimized).
        let pid = Arc::new(AtomicU32::new(7));
        let x = Arc::new(AtomicU32::new(0));
        let (p, w) = (Arc::clone(&pid), Arc::clone(&x));
        let pids: Pids = Arc::new(move || match p.load(Ordering::Acquire) {
            0 => Vec::new(),
            pid => vec![pid],
        });
        let watch = AvatarWatch::start(
            pids,
            move |pids| {
                let x = i32::try_from(w.load(Ordering::Acquire)).unwrap_or(0);
                // Only process 8's window shows; process 7's is hidden.
                let shown = pids.contains(&8);
                Avatar::new(shown.then_some(WindowRect { left: x, top: 0, right: x + 100, bottom: 100 }))
            },
            Duration::from_millis(1),
        )
        .unwrap();
        let cell = watch.cell();
        // A hidden window: nothing.
        until("the first look", || cell.get() == Avatar::default());
        // The droid restarted as process 8, its window at the left.
        pid.store(8, Ordering::Release);
        until("the new process", || cell.get().tiles(SCREEN) & 1 != 0);
        // It moved to the right edge.
        x.store(1800, Ordering::Release);
        until("the move", || cell.get().tiles(SCREEN) == 1 << 7);
        // No process any more.
        pid.store(0, Ordering::Release);
        until("the end of the process", || cell.get() == Avatar::default());
        drop(watch);
    }

    #[test]
    fn a_dropped_watch_ends_without_waiting_out_its_poll() {
        let looks = Arc::new(AtomicU32::new(0));
        let counted = Arc::clone(&looks);
        let pids: Pids = Arc::new(|| vec![1]);
        let look = move |_: &[u32]| {
            counted.fetch_add(1, Ordering::AcqRel);
            Avatar::default()
        };
        let watch = AvatarWatch::start(pids, look, Duration::from_secs(3600)).unwrap();
        until("the first look", || looks.load(Ordering::Acquire) == 1);
        let began = Instant::now();
        drop(watch);
        assert!(began.elapsed() < Duration::from_secs(60), "joined at once, not after the hour");
        assert_eq!(looks.load(Ordering::Acquire), 1);
    }
}
