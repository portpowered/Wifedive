//! Thread ownership and accounting for a call.

use std::ops::Deref;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::thread::JoinHandle;

/// Threads (and thread groups: the input lane, the pump with str0m's thread) sessions have started
/// and not yet joined, in this process.
static UNJOINED: AtomicUsize = AtomicUsize::new(0);

/// How many threads or thread groups are still outstanding. A writer that outlasts its session's
/// join deadline remains counted until it exits.
#[must_use]
pub fn unjoined_threads() -> usize {
    UNJOINED.load(Ordering::Acquire)
}

/// `T`, counted in [`unjoined_threads`] until it is dropped (after `T`'s own drop, which joins).
pub(crate) struct Counted<T> {
    inner: T,
    _count: Count,
}

pub(crate) struct Count;

impl Count {
    pub(crate) fn new() -> Self {
        UNJOINED.fetch_add(1, Ordering::AcqRel);
        Self
    }
}

impl Drop for Count {
    fn drop(&mut self) {
        UNJOINED.fetch_sub(1, Ordering::AcqRel);
    }
}

impl<T> Counted<T> {
    pub(crate) fn new(inner: T) -> Self {
        Self { inner, _count: Count::new() }
    }

    /// Runs `f` on `T` (a join), then stops counting it.
    pub(crate) fn finish<R>(self, f: impl FnOnce(T) -> R) -> R {
        f(self.inner)
    }
}

impl<T> Deref for Counted<T> {
    type Target = T;

    fn deref(&self) -> &T {
        &self.inner
    }
}

/// A thread the session stops and joins. Dropped unjoined (an unwound start), it stops and joins
/// itself, so nothing is left running.
pub(crate) struct Worker<T> {
    handle: Option<JoinHandle<T>>,
    stop: Arc<AtomicBool>,
    _count: Count,
}

impl<T> Worker<T> {
    pub(crate) fn new(handle: JoinHandle<T>, stop: Arc<AtomicBool>) -> Self {
        Self { handle: Some(handle), stop, _count: Count::new() }
    }

    /// Stops the thread and waits for it; `None` if it panicked.
    pub(crate) fn finish(mut self) -> Option<T> {
        self.stop.store(true, Ordering::Release);
        self.handle.take().and_then(|h| h.join().ok())
    }
}

impl<T> Drop for Worker<T> {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}
