use std::io;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, sync_channel};
use std::sync::{Arc, Mutex, PoisonError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use portos_computer_use::grant::WindowId;
use portos_skydive_core::input::InputKind;
use portos_skydive_input::edge::CoordEpoch;
use portos_skydive_input::executor::EpochMaps;
use portos_skydive_overlay::Glyphs;
use portos_skydive_overlay::window::{Overlay, Rect, WindowSurface, WindowTeardown};

use crate::edge::desktop::OVERLAY_HIDE_WAIT;
use crate::session::Count;

use super::{EffectSink, FAIL, InRing, LoopClock, Unavailable, paint, queue};

const FRAME: Duration = Duration::from_millis(16);
const DESTROY_WAIT: Duration = Duration::from_millis(250);
const PRESENTER_JOIN_WAIT: Duration = Duration::from_millis(250);
// The plugin host translates this status for Wifedive, including after stdio closes.
const OVERLAY_TEARDOWN_EXIT: i32 = 86;

enum Hidden {
    Pending(Receiver<()>),
    Acknowledged,
    Destroyed(Option<JoinHandle<()>>),
}

/// The watch closes admission and wakes the presenter independently of the draw queue.
#[derive(Clone)]
pub struct Revocation {
    control: Arc<queue::Control>,
    hidden: Arc<Mutex<Hidden>>,
    destroy: WindowTeardown,
}

impl Revocation {
    pub(in crate::edge) fn signal(&self) {
        self.control.close();
    }

    #[cfg(test)]
    pub(super) fn revoked(&self) -> bool {
        self.control.closed()
    }

    pub(in crate::edge) fn wait_hidden(&self, deadline: Instant) {
        let mut hidden = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        let Hidden::Pending(ack) = &*hidden else { return };
        *hidden = if ack.recv_timeout(deadline.saturating_duration_since(Instant::now())).is_ok() {
            Hidden::Acknowledged
        } else if (self.destroy)(Instant::now() + DESTROY_WAIT) {
            Hidden::Destroyed(None)
        } else {
            // The worker owns the window. If even its independent Win32 owner cannot confirm
            // destruction, exiting the worker makes Windows remove its windows.
            std::process::exit(OVERLAY_TEARDOWN_EXIT);
        };
    }

    fn join_presenter(&self, thread: JoinHandle<()>, finished: &Receiver<()>) {
        let mut hidden = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        if let Hidden::Destroyed(presenter) = &mut *hidden
            && finished.recv_timeout(PRESENTER_JOIN_WAIT) == Err(std::sync::mpsc::RecvTimeoutError::Timeout)
        {
            // The native window is gone. Keep the handle while the watch is alive; the
            // presenter keeps its thread count until the blocked call returns.
            *presenter = Some(thread);
            return;
        }
        drop(hidden);
        let _ = thread.join();
    }

    #[cfg(test)]
    pub(super) fn join_stalled_presenter(&self) {
        let mut hidden = self.hidden.lock().unwrap_or_else(PoisonError::into_inner);
        let Hidden::Destroyed(Some(thread)) = std::mem::replace(&mut *hidden, Hidden::Destroyed(None)) else {
            unreachable!("the stalled presenter was handed off after the window was destroyed");
        };
        drop(hidden);
        assert!(thread.join().is_ok());
    }
}

/// Removes the window before the session stops capturing.
pub struct OverlayThread {
    thread: Option<JoinHandle<()>>,
    finished: Receiver<()>,
    revocation: Revocation,
    queue: Option<queue::Producer>,
    pub hwnd: WindowId,
    pub painted_review: Arc<AtomicU64>,
    pub(crate) ink_drawn: Arc<AtomicU64>,
}

impl OverlayThread {
    /// Starts the overlay's thread, which opens its surface with `open` (a desktop's native window,
    /// or an offscreen one) and paints on it while `allows` the surface's rectangle (the display
    /// grant's monitor).
    ///
    /// # Errors
    /// The thread could not start, or `open` failed.
    pub fn spawn<W: WindowSurface, G: Glyphs>(
        maps: Arc<EpochMaps>,
        allows: impl Fn(Rect) -> bool + Send + 'static,
        open: impl FnOnce() -> io::Result<Overlay<W, G>> + Send + 'static,
    ) -> io::Result<Self> {
        let (producer, consumer) = queue::channel()?;
        let (ready, started) = sync_channel(1);
        let (ack, hidden) = sync_channel(1);
        let (finish, finished) = sync_channel::<()>(1);
        let control = consumer.control.clone();
        let ink_drawn = Arc::new(AtomicU64::new(0));
        let drawn = ink_drawn.clone();
        let count = Count::new();
        let thread = thread::Builder::new().name("skydive-overlay".into()).spawn(move || {
            let (_finish, _count) = (finish, count);
            let overlay = open();
            let window = overlay
                .as_ref()
                .map(|surface| (WindowId(u64::try_from(surface.hwnd()).unwrap_or_default()), surface.teardown(), surface.painted_review()));
            if ready.try_send(window.map_err(io::Error::kind)).is_ok()
                && let Ok(overlay) = overlay
            {
                run(overlay, &maps, allows, &consumer, ack, &drawn);
            }
        })?;
        match started.recv() {
            Ok(Ok((hwnd, destroy, painted_review))) => {
                let revocation = Revocation { control, hidden: Arc::new(Mutex::new(Hidden::Pending(hidden))), destroy };
                Ok(Self { thread: Some(thread), finished, revocation, queue: Some(producer), hwnd, painted_review, ink_drawn })
            }
            result => {
                let _ = thread.join();
                Err(result.ok().and_then(Result::err).unwrap_or(io::ErrorKind::BrokenPipe).into())
            }
        }
    }

    pub fn start_fake<W: WindowSurface + Send + 'static>(rect: Rect, maps: Arc<EpochMaps>, window: W) -> io::Result<Self> {
        Self::spawn(maps, |_| true, move || Overlay::new(window, portos_skydive_overlay::Manrope::default(), rect))
    }

    pub(crate) fn spotlight_box(&self) -> portos_skydive_input::spotlight::ShowBox {
        let control = self.revocation.control.clone();
        Box::new(move |text, epoch| {
            if !control.closed() {
                control.spotlight.publish(text, epoch);
                control.wake();
            }
        })
    }

    pub(crate) fn revocation(&self) -> Revocation {
        self.revocation.clone()
    }

    pub fn take_sink(&mut self, reports: InRing<InputKind>, time: Arc<dyn LoopClock>) -> Box<dyn EffectSink> {
        self.queue.take().map_or_else(|| Box::new(Unavailable) as Box<dyn EffectSink>, |queue| queue.sink(reports, time))
    }
}

impl Drop for OverlayThread {
    fn drop(&mut self) {
        self.revocation.signal();
        self.revocation.wait_hidden(Instant::now() + OVERLAY_HIDE_WAIT);
        self.painted_review.store(0, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            self.revocation.join_presenter(thread, &self.finished);
        }
    }
}

fn run<W: WindowSurface, G: Glyphs>(
    overlay: Overlay<W, G>,
    maps: &EpochMaps,
    allows: impl Fn(Rect) -> bool,
    queue: &queue::Consumer,
    ack: SyncSender<()>,
    drawn: &AtomicU64,
) {
    let origin = Instant::now();
    let mut presenter = paint::Presenter::new(overlay);
    while !queue.control.closed() {
        if let Some((text, epoch)) = queue.control.spotlight.latest() {
            presenter.spotlight(maps, &allows, text.as_deref(), epoch, || !queue.control.closed());
        }
        let work = queue.take();
        // Read the barriers after dequeue, so a later drawing cannot overtake its clear.
        presenter.cleanup(queue.control.barriers(), maps, origin.elapsed(), || !queue.control.closed());
        if let Some(work) = work {
            let epoch = CoordEpoch(u64::from(work.epoch.0));
            let outcome = presenter.paint(maps, &allows, &work, origin.elapsed(), || !queue.control.closed());
            queue.control.outside.store(presenter.outside, Ordering::Relaxed);
            if outcome.is_err() {
                queue.report(outcome);
            } else if maps
                .with_current(epoch, || {
                    if presenter.drew_stroke {
                        drawn.fetch_add(1, Ordering::Relaxed);
                    }
                    queue.report(Ok(()));
                })
                .is_none()
            {
                presenter.invalidate();
                queue.report(Err(FAIL));
            }
            queue.recycle(work);
        } else {
            presenter.poll(maps, &allows, origin.elapsed(), || !queue.control.closed());
            queue.wait(FRAME);
        }
    }
    // close() holds the admission lock until every accepted result is published. Synchronize
    // with it before acknowledging, including when we see the flag during a paint.
    queue.control.close();
    if presenter.hide_and_clear().is_ok() {
        let _ = ack.try_send(());
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use super::*;

    #[test]
    fn unconfirmed_destruction_uses_the_dedicated_process_status() {
        const FLAG: &str = "PORTOS_TEST_OVERLAY_TEARDOWN_EXIT";
        if std::env::var_os(FLAG).is_some() {
            let (_ack, hidden) = sync_channel(1);
            let (_, consumer) = queue::channel().unwrap();
            let revocation = Revocation {
                control: consumer.control.clone(),
                hidden: Arc::new(Mutex::new(Hidden::Pending(hidden))),
                destroy: Arc::new(|_| false),
            };
            revocation.signal();
            revocation.wait_hidden(Instant::now());
            return;
        }
        let mut child = std::process::Command::new(std::env::current_exe().unwrap());
        child
            .args(["--exact", "edge::overlay::lane::tests::unconfirmed_destruction_uses_the_dedicated_process_status"])
            .env(FLAG, "1")
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null());
        #[cfg(windows)]
        std::os::windows::process::CommandExt::creation_flags(&mut child, 0x0800_0000);
        let status = child.status().unwrap();
        assert_eq!(status.code(), Some(86));
    }
}
