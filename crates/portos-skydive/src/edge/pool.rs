//! The store's frame pool (core spec 4.3): the history frames the store thread built, by index, for
//! the transport edge to send.
//!
//! The store pushes each response's frames on its own thread. The loop's transport edge moves a
//! frame out with [`FramePool::take`] when it sends `WireHistory`, and frees what it has sent with
//! [`FramePool::release_before`]. Neither waits and neither allocates: they `try_lock`, a lock held
//! by the store is [`PoolBusy`] (try again next tick, never a close), and a frame is a `Vec<u8>`
//! that moves out whole, its slot left empty, so the link takes the very buffer the store built.

use std::collections::VecDeque;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, TryLockError};

use portos_skydive_core::input::FrameRange;
use portos_skydive_core::wire::history::HistoryPacket;

/// The most frame bytes the pool holds; a response that does not fit beside the frames not yet
/// sent is answered with no frames.
pub const POOL_BYTES: usize = 64 * 1024 * 1024;
/// The most frames the pool holds (64 MiB of full 32 KiB frames is 2,048, and each page ends in a
/// short one). Its books are allocated once at this size, so a push never grows them under the lock.
pub const POOL_FRAMES: usize = 4_096;
/// Frames `release_before` moves out per lock; they are dropped after the lock is let go.
const RELEASE_BATCH: usize = 64;

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// The response does not fit the pool beside the frames it holds.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolFull;

/// The pool's lock is held (the store thread is swapping a response in): not ready yet. The loop
/// tries again next tick; it is never a reason to close.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PoolBusy;

/// The history frames the store built, by pool index (core spec 4.3: a `FrameRef` is an index
/// here). Indices count the session's frames from 0 and are never reused. Frames stay until the
/// transport has sent and released them: every frame held is one History has announced or will
/// send, so the pool never pushes one out. A response that does not fit beside them is refused
/// whole ([`PoolFull`]: the store answers it with no frames, `history_failed`).
///
/// The loop's calls ([`Self::take`], [`Self::release_before`], [`Self::get`]) never wait: they
/// `try_lock`, and a lock held by the store is [`PoolBusy`]. The store holds the lock only to move
/// buffers in (its book is allocated once); what the loop releases is dropped after it lets the
/// lock go.
#[derive(Debug, Clone)]
pub struct FramePool(Arc<Shared>);

#[derive(Debug)]
struct Shared {
    pool: Mutex<Pool>,
    cap: usize,
    max_frames: usize,
    /// Frames freed by `release_before`.
    released: AtomicU64,
    /// Loop calls that found the lock held.
    busy: AtomicU64,
}

#[derive(Debug)]
struct Pool {
    /// The pool index of `frames[0]`.
    base: u32,
    /// A taken frame leaves an empty buffer behind until it is released.
    frames: VecDeque<Option<HistoryPacket>>,
    /// Bytes of the frames held and not taken.
    bytes: usize,
}

/// The pool's lock, held by a test to stand for a store thread in the middle of a push.
#[cfg(any(test, feature = "test-util"))]
pub struct PoolHold<'a>(#[allow(dead_code)] MutexGuard<'a, Pool>);

impl Default for FramePool {
    fn default() -> Self {
        Self::with_cap(POOL_BYTES)
    }
}

impl FramePool {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A pool holding at most `cap` bytes of frames.
    #[must_use]
    pub fn with_cap(cap: usize) -> Self {
        let pool = Pool { base: 0, frames: VecDeque::with_capacity(POOL_FRAMES), bytes: 0 };
        Self(Arc::new(Shared {
            pool: Mutex::new(pool),
            cap,
            max_frames: POOL_FRAMES,
            released: AtomicU64::new(0),
            busy: AtomicU64::new(0),
        }))
    }

    /// The lock for a loop-side call: [`PoolBusy`] (counted) when the store holds it.
    fn try_pool(&self) -> Result<MutexGuard<'_, Pool>, PoolBusy> {
        match self.0.pool.try_lock() {
            Ok(p) => Ok(p),
            Err(TryLockError::Poisoned(e)) => Ok(e.into_inner()),
            Err(TryLockError::WouldBlock) => {
                self.0.busy.fetch_add(1, Ordering::Relaxed);
                Err(PoolBusy)
            }
        }
    }

    /// Appends `frames` as one response and returns where they are (each range starts where the
    /// last one ended). Runs on the store thread.
    ///
    /// # Errors
    /// [`PoolFull`] when the response does not fit beside the frames held (its bytes past the cap,
    /// or its frames past [`POOL_FRAMES`]); nothing is added and nothing held is touched.
    pub(super) fn push_packets(&self, frames: Vec<HistoryPacket>) -> Result<FrameRange, PoolFull> {
        let sh = &*self.0;
        let add: usize = frames.iter().map(|f| f.bytes().len()).sum();
        let count = u32::try_from(frames.len()).map_err(|_| PoolFull)?;
        let mut fresh = frames;
        let first = {
            let mut p = lock(&sh.pool);
            if p.bytes.saturating_add(add) > sh.cap || p.frames.len().saturating_add(fresh.len()) > sh.max_frames {
                return Err(PoolFull);
            }
            let first = p.end();
            p.bytes = p.bytes.saturating_add(add);
            // Within the capacity reserved at start (checked above): no growth.
            p.frames.extend(fresh.drain(..).map(Some));
            first
        };
        drop(fresh);
        Ok(FrameRange { first, count })
    }

    #[cfg(test)]
    pub(super) fn push(&self, frames: Vec<Vec<u8>>) -> Result<FrameRange, PoolFull> {
        self.push_packets(frames.into_iter().map(HistoryPacket::Binary).collect())
    }

    /// The pool index the next frame gets. Waits for the lock: not for the loop.
    #[must_use]
    pub fn end(&self) -> u32 {
        lock(&self.0.pool).end()
    }

    /// Moves the frame at pool `index` out, for the link; `Ok(None)` if it is not held (taken,
    /// released, or not built). Never waits and never allocates: the buffer the store
    /// built moves out whole.
    ///
    /// # Errors
    /// [`PoolBusy`] when the store holds the lock: not ready yet, try again next tick.
    pub fn take(&self, index: u32) -> Result<Option<HistoryPacket>, PoolBusy> {
        let mut p = self.try_pool()?;
        let at = index.checked_sub(p.base).and_then(|k| usize::try_from(k).ok());
        let frame = at.and_then(|k| p.frames.get_mut(k)).and_then(Option::take);
        if let Some(f) = &frame {
            p.bytes = p.bytes.saturating_sub(f.bytes().len());
        }
        Ok(frame)
    }

    /// A copy of the frame at pool `index`, for a reader that only looks (it allocates); `Ok(None)`
    /// if it is not held. Never waits.
    ///
    /// # Errors
    /// [`PoolBusy`] when the store holds the lock: not ready yet, try again.
    pub fn get(&self, index: u32) -> Result<Option<Vec<u8>>, PoolBusy> {
        let p = self.try_pool()?;
        let at = index.checked_sub(p.base).and_then(|k| usize::try_from(k).ok());
        Ok(at.and_then(|k| p.frames.get(k)).and_then(Option::as_ref).map(|f| f.bytes().to_vec()))
    }

    /// Frees every frame before pool `index` and returns how many this call freed. Never waits:
    /// frames are moved out [`RELEASE_BATCH`] at a time under the lock and dropped after it.
    ///
    /// # Errors
    /// [`PoolBusy`] when the store holds the lock; what was freed before stays freed, and the call
    /// is made again next tick.
    pub fn release_before(&self, index: u32) -> Result<u32, PoolBusy> {
        let mut freed = 0u32;
        loop {
            let mut batch: [Option<HistoryPacket>; RELEASE_BATCH] = [const { None }; RELEASE_BATCH];
            let (n, more) = {
                let mut p = self.try_pool()?;
                let held = u32::try_from(p.frames.len()).unwrap_or(u32::MAX);
                let want = index.saturating_sub(p.base).min(held);
                let n = want.min(u32::try_from(RELEASE_BATCH).unwrap_or(u32::MAX));
                let mut slots = batch.iter_mut();
                p.move_front(n, |f| {
                    if let Some(s) = slots.next() {
                        *s = f;
                    }
                });
                (n, want > n)
            };
            drop(batch);
            self.0.released.fetch_add(u64::from(n), Ordering::Relaxed);
            freed = freed.saturating_add(n);
            if !more {
                return Ok(freed);
            }
        }
    }

    /// Frames freed by [`Self::release_before`] so far.
    #[must_use]
    pub fn released(&self) -> u64 {
        self.0.released.load(Ordering::Relaxed)
    }

    /// Loop-side calls that found the lock held ([`PoolBusy`]).
    #[must_use]
    pub fn busy(&self) -> u64 {
        self.0.busy.load(Ordering::Relaxed)
    }

    /// Holds the pool's lock until the guard is dropped, as a store thread in the middle of a push
    /// does: for tests that the loop's calls do not wait.
    #[cfg(any(test, feature = "test-util"))]
    #[must_use]
    pub fn hold(&self) -> PoolHold<'_> {
        PoolHold(lock(&self.0.pool))
    }

    /// Frames held now, taken ones included until they are released. Waits for the lock: not for
    /// the loop.
    #[must_use]
    pub fn len(&self) -> usize {
        lock(&self.0.pool).frames.len()
    }

    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Bytes of the frames held and not taken. Waits for the lock: not for the loop.
    #[must_use]
    pub fn bytes(&self) -> usize {
        lock(&self.0.pool).bytes
    }
}

impl Pool {
    fn end(&self) -> u32 {
        self.base.saturating_add(u32::try_from(self.frames.len()).unwrap_or(u32::MAX))
    }

    /// Moves the first `n` frames out to `to`: buffer moves only, the caller drops them after the
    /// lock.
    fn move_front(&mut self, n: u32, mut to: impl FnMut(Option<HistoryPacket>)) {
        for _ in 0..n {
            let Some(f) = self.frames.pop_front() else { break };
            self.bytes = self.bytes.saturating_sub(f.as_ref().map_or(0, |packet| packet.bytes().len()));
            self.base = self.base.saturating_add(1);
            to(f);
        }
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::indexing_slicing)]
mod tests {
    use std::sync::atomic::AtomicBool;
    use std::sync::mpsc::channel;
    use std::time::{Duration, Instant};

    use super::*;

    /// `n` frames of `len` bytes, each starting with its number in the response.
    fn frames(n: u8, len: usize) -> Vec<Vec<u8>> {
        (0..n).map(|k| std::iter::once(k).chain(std::iter::repeat_n(0, len - 1)).collect()).collect()
    }

    #[test]
    fn release_before_frees_the_frames_before_it_and_counts_them() {
        let pool = FramePool::with_cap(10_000);
        assert_eq!(pool.push(frames(3, 100)), Ok(FrameRange { first: 0, count: 3 }));
        assert_eq!(pool.push(frames(2, 50)), Ok(FrameRange { first: 3, count: 2 }));
        assert_eq!((pool.len(), pool.bytes()), (5, 400));
        assert_eq!(pool.release_before(4), Ok(4));
        assert_eq!((pool.len(), pool.bytes(), pool.released()), (1, 50, 4));
        assert_eq!(pool.get(3), Ok(None), "released");
        assert_eq!(pool.get(4).unwrap().unwrap()[0], 1, "the second frame of the second response");
        // Again, and past the end: nothing more to free.
        assert_eq!(pool.release_before(4), Ok(0));
        assert_eq!(pool.release_before(99), Ok(1));
        assert_eq!((pool.len(), pool.bytes(), pool.released(), pool.end()), (0, 0, 5, 5));
        // More than one batch in one call.
        let n = u8::try_from(RELEASE_BATCH * 2 + 3).unwrap();
        pool.push(frames(n, 10)).unwrap();
        assert_eq!(pool.release_before(pool.end()), Ok(u32::from(n)));
        assert!(pool.is_empty());
        assert_eq!(pool.busy(), 0);
    }

    #[test]
    fn take_moves_a_frame_out_once_and_release_frees_its_place() {
        let pool = FramePool::with_cap(10_000);
        pool.push(frames(3, 100)).unwrap();
        let f = pool.take(1).unwrap().unwrap();
        assert_eq!((f.bytes().len(), f.bytes()[0]), (100, 1));
        assert_eq!(pool.take(1), Ok(None), "taken once");
        assert_eq!(pool.get(1), Ok(None), "a taken frame is not held");
        assert_eq!((pool.len(), pool.bytes()), (3, 200), "its place stays until it is released");
        assert_eq!(pool.take(7), Ok(None), "not built");
        assert_eq!(pool.release_before(2), Ok(2));
        assert_eq!((pool.len(), pool.bytes(), pool.take(0)), (1, 100, Ok(None)));
        assert_eq!(pool.take(2).unwrap().unwrap().bytes()[0], 2);
        assert_eq!(pool.release_before(3), Ok(1));
        assert_eq!((pool.len(), pool.bytes()), (0, 0));
    }

    /// The frames held are announced and not yet sent: a response that does not fit beside them
    /// is refused whole, and they stay; once the transport has sent and freed them, it fits.
    #[test]
    fn a_push_that_does_not_fit_beside_the_unsent_frames_is_refused_and_evicts_nothing() {
        let pool = FramePool::with_cap(300);
        pool.push(frames(2, 100)).unwrap();
        assert_eq!(pool.push(frames(2, 100)), Err(PoolFull), "past the cap beside the 2 held");
        assert_eq!((pool.len(), pool.bytes(), pool.end()), (2, 200, 2), "nothing pushed out, no index used");
        assert_eq!(pool.push(frames(1, 100)), Ok(FrameRange { first: 2, count: 1 }), "it fits");
        assert_eq!(pool.push(frames(4, 100)), Err(PoolFull), "alone past the cap");
        // A taken frame's bytes are the link's: only its place stays until it is released.
        assert_eq!(pool.take(0).unwrap().unwrap().bytes().len(), 100);
        assert_eq!(pool.push(frames(1, 100)), Ok(FrameRange { first: 3, count: 1 }));
        assert_eq!(pool.release_before(4), Ok(4));
        assert_eq!(pool.push(frames(2, 100)), Ok(FrameRange { first: 4, count: 2 }));
        assert_eq!(pool.get(0), Ok(None));
    }

    #[test]
    fn the_loops_calls_do_not_wait_while_the_store_holds_the_lock() {
        let pool = FramePool::with_cap(10_000);
        pool.push(frames(3, 10)).unwrap();
        // Another thread holds the lock, as the store does while it moves a response in.
        let (held_tx, held) = channel();
        let (go_tx, go) = channel::<()>();
        let holder = {
            let pool = pool.clone();
            std::thread::spawn(move || {
                let _hold = pool.hold();
                held_tx.send(()).unwrap();
                let _ = go.recv();
            })
        };
        held.recv().unwrap();
        assert_eq!(pool.get(0), Err(PoolBusy), "not ready yet, not a wait");
        assert_eq!(pool.take(0), Err(PoolBusy));
        assert_eq!(pool.release_before(2), Err(PoolBusy));
        assert_eq!(pool.busy(), 3);
        go_tx.send(()).unwrap();
        holder.join().unwrap();
        // The next tick's try succeeds.
        assert_eq!(pool.release_before(2), Ok(2));
        assert_eq!(pool.get(2).unwrap().unwrap()[0], 2);
    }

    #[test]
    fn get_and_release_before_run_while_the_store_pushes_and_never_wait_on_it() {
        // A small cap, so pushes fill the pool and are refused until the loop's side frees frames.
        let pool = FramePool::with_cap(16 * 4_096);
        let done = Arc::new(AtomicBool::new(false));
        let store = {
            let (pool, done) = (pool.clone(), Arc::clone(&done));
            std::thread::spawn(move || {
                let mut pushed = 0;
                while pushed < 200 {
                    match pool.push(frames(8, 4_096)) {
                        Ok(_) => pushed += 1,
                        Err(PoolFull) => std::thread::yield_now(), // the loop's side frees frames
                    }
                }
                done.store(true, Ordering::Release);
            })
        };
        // The loop's side, until the store has pushed everything and a frame has been read. Only
        // the deadline ends it early: a store thread that panicked never sets `done`.
        let (mut ok, mut busy, mut i) = (0u32, 0u32, 0u32);
        let end = Instant::now() + Duration::from_secs(10);
        while !done.load(Ordering::Acquire) || ok == 0 {
            assert!(Instant::now() < end, "the store thread stalled or ended early");
            i = i.wrapping_add(1);
            // The newest frame's index, when the store is not in a push and has pushed something.
            let Some(last) = pool.0.pool.try_lock().ok().and_then(|p| p.end().checked_sub(1)) else { continue };
            match pool.get(last) {
                // A frame is the one its index names: the k-th of its response of 8.
                Ok(Some(f)) => {
                    assert_eq!(u32::from(f[0]), last % 8);
                    ok += 1;
                }
                Ok(None) => {}
                Err(PoolBusy) => busy += 1,
            }
            if i % 7 == 0 && pool.release_before(last.saturating_add(1)).is_err() {
                busy += 1;
            }
        }
        store.join().unwrap();
        assert_eq!(u64::from(busy), pool.busy());
        assert_eq!(pool.end(), 200 * 8);
        assert!(pool.bytes() <= 16 * 4_096);
    }
}
