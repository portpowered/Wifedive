//! The panic hook (wire Task 19, release table "panic on any skydive thread"): a panic on a thread
//! whose name starts with `skydive-` asks every running session's executor to release what it
//! holds (`ReleaseHandle::release_all`: an input-epoch bump and a queued release, so it does not
//! block), then sets each session's stop flag, so the call ends and its threads are joined. It asks
//! before the panic unwinds, so a lane whose `Drop` never runs still releases, as long as the
//! executor's own thread is alive: a panic on that thread releases nothing here, and what it held
//! stays in the held-input file for the next worker start. A panic while another thread holds the
//! list skips the release rather than wait.
//!
//! The hook does no logging (it may run on any thread, mid-anything): it marks the session, and
//! [`Armed`]'s drop logs the label once the session's loop has been joined. The hook is installed
//! once per process and chains to the hook that was there before.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, Once, PoisonError, TryLockError};

use crate::edge::input::ReleaseHandle;

/// The thread-name prefix every session thread has.
const PREFIX: &str = "skydive-";

struct Entry {
    id: u64,
    release: ReleaseHandle,
    stop: Arc<AtomicBool>,
    /// Set by the hook: logged when the session is unlisted.
    hit: Arc<AtomicBool>,
}

static SESSIONS: Mutex<Vec<Entry>> = Mutex::new(Vec::new());
static NEXT: AtomicU64 = AtomicU64::new(1);
static INSTALL: Once = Once::new();

/// A session the hook covers, until this is dropped.
pub struct Armed {
    id: u64,
    hit: Arc<AtomicBool>,
}

impl Drop for Armed {
    fn drop(&mut self) {
        SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).retain(|e| e.id != self.id);
        if self.hit.load(Ordering::Acquire) {
            // A label only: the panic's own message went to the hook before, as it always did.
            tracing::warn!("skydive: a session thread panicked; held input released and the call stopped");
        }
    }
}

/// Lists a session: a panic on a skydive thread releases through `release` and sets `stop` (the
/// loop's stop flag).
#[must_use]
pub fn arm(release: ReleaseHandle, stop: Arc<AtomicBool>) -> Armed {
    INSTALL.call_once(|| {
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            on_panic();
            before(info);
        }));
    });
    let id = NEXT.fetch_add(1, Ordering::Relaxed);
    let hit = Arc::new(AtomicBool::new(false));
    SESSIONS.lock().unwrap_or_else(PoisonError::into_inner).push(Entry { id, release, stop, hit: Arc::clone(&hit) });
    Armed { id, hit }
}

/// Releases and stops every listed session, if the panicking thread is a session's. Never blocks
/// on the list: a panic while it is held (by this thread or another) skips the release rather than
/// deadlock; the lanes' own drops release then.
fn on_panic() {
    if !std::thread::current().name().is_some_and(|n| n.starts_with(PREFIX)) {
        return;
    }
    let sessions = match SESSIONS.try_lock() {
        Ok(s) => s,
        Err(TryLockError::Poisoned(p)) => p.into_inner(),
        Err(TryLockError::WouldBlock) => return,
    };
    for e in sessions.iter() {
        e.release.release_all();
        e.stop.store(true, Ordering::Release);
        e.hit.store(true, Ordering::Release);
    }
}
