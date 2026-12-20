//! DXGI Desktop Duplication of one display: the default capture method (`video_capture =
//! "duplication"`). While a Graphics Capture session runs, Windows holds every mouse button press
//! until just after the next display refresh (about 10 ms a click at 60 Hz, measured); while a
//! duplication runs, it does not.
//!
//! `AcquireNextFrame` waits for a picture holding the device's lock (so the thread asks without
//! waiting and polls), and the desktop picture it lends is valid only until `ReleaseFrame`, one at a
//! time. So a thread of its own ([`acquire`]) takes each new picture, keeps it as the last
//! good desktop picture when it carries one ([`desktop`]), copies that into one of a ring of [`RING`]
//! textures this module owns, draws the cursor into the copy ([`super::cursor`]), lets the picture
//! go at once and wakes the lane. [`Duplication::latest_each`] then hands on what
//! the thread produced, oldest first, as Graphics Capture's does.
//!
//! The ring's slots: the one the lane holds (its newest picture, which it may scale again), any it
//! is handing on, the ones queued (at most [`QUEUE`], the oldest dropped first), and one the thread
//! writes. Commands from both threads go to one immediate context in order, so a picture the lane
//! scaled is read before the thread can write its slot again.
//!
//! Windows leaves windows marked `WDA_EXCLUDEFROMCAPTURE` (the avatar's, see
//! `portos-windows-desktop`'s `layered.rs`) out of a duplication as it does out of Graphics Capture.

mod acquire;
mod desktop;

use std::collections::VecDeque;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;

use windows::Win32::Graphics::Direct3D11::ID3D11Texture2D;
use windows::Win32::Graphics::Gdi::HMONITOR;

use super::{Gpu, Latest};
use crate::clock::MonoTime;
use crate::{MediaError, Size};

/// Textures in the ring: the lane's held picture, up to [`QUEUE`] it is handing on, and one being
/// written. Four, as the scaler keeps input views for four textures.
const RING: usize = 4;
/// Pictures queued for the lane; when it is full the oldest is dropped (the newest is always kept:
/// a still screen sends no next one).
const QUEUE: usize = 2;

/// A picture the thread copied into a ring slot.
#[derive(Debug, Clone, Copy)]
struct Stamp {
    slot: usize,
    /// The composition time ([`crate::clock::duplication_time`]).
    time: MonoTime,
    /// When `AcquireNextFrame` returned it.
    arrived: MonoTime,
    /// Only the pointer changed (no `LastPresentTime`): `time` is the move's, put on the grid.
    pointer_only: bool,
}

/// What the thread and the lane share, under one lock held for a few field updates.
struct State {
    /// The ring's textures, [`RING`] of them at `size`.
    ring: Vec<ID3D11Texture2D>,
    size: Size,
    /// Counts the ring's rebuilds, so a slot taken from an old ring is not marked held in a new one.
    generation: u64,
    /// Pictures for the lane, oldest first.
    queue: VecDeque<Stamp>,
    /// The slots the lane holds or is handing on (bit `1 << slot`).
    held: u8,
    /// The ring was rebuilt at a new `size`: the lane reports it once.
    resized: bool,
    /// The thread ended on an error (or a panic); the lane returns it, then that the thread ended.
    failed: Option<MediaError>,
}

impl State {
    /// A slot the thread may write: one nobody holds or waits for, else the oldest queued picture's
    /// (that picture is dropped). There always is one: the lane holds at most 1 + [`QUEUE`] slots.
    fn free_slot(&mut self) -> Option<usize> {
        let queued = self.queue.iter().fold(0u8, |m, s| m | bit(s.slot));
        let busy = self.held | queued;
        (0..RING).find(|&i| busy & bit(i) == 0).or_else(|| self.queue.pop_front().map(|s| s.slot))
    }

    /// Queues `stamp`, dropping the oldest picture if the queue is full.
    fn push(&mut self, stamp: Stamp) {
        if self.queue.len() == QUEUE {
            self.queue.pop_front();
        }
        self.queue.push_back(stamp);
    }
}

fn bit(slot: usize) -> u8 {
    1 << slot
}

struct Shared {
    state: Mutex<State>,
    stop: AtomicBool,
    wake: Mutex<Option<Arc<dyn Fn() + Send + Sync>>>,
}

impl Shared {
    fn state(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn wake(&self) {
        let wake = self.wake.lock().unwrap_or_else(PoisonError::into_inner).clone();
        if let Some(wake) = wake {
            wake();
        }
    }
}

/// The picture the lane holds.
struct Held {
    texture: ID3D11Texture2D,
    stamp: Stamp,
}

/// Desktop Duplication of one display, its pictures copied (cursor drawn in) by a thread of its own.
pub(crate) struct Duplication {
    shared: Arc<Shared>,
    thread: Option<JoinHandle<()>>,
    size: Size,
    current: Option<Held>,
}

impl Duplication {
    /// Duplicates the output of `gpu`'s adapter that shows `monitor` and starts the thread. Fails
    /// (and the caller falls back to Graphics Capture) when the display is not on that adapter (a
    /// hybrid-GPU laptop), Windows refuses (`E_ACCESSDENIED`, `DXGI_ERROR_UNSUPPORTED`, too many
    /// duplications), the display is rotated, it is HDR and Windows has no `DuplicateOutput1`, or the
    /// cursor or conversion shaders do not compile. A first picture in a format neither copied nor
    /// converted, or on HDR no converted picture within 1 s, ends the thread with that reason.
    pub fn new(gpu: &Gpu, monitor: HMONITOR) -> Result<Self, MediaError> {
        let (acquire, ring, size) = acquire::Acquire::open(gpu, monitor)?;
        let state = State { ring, size, generation: 0, queue: VecDeque::with_capacity(QUEUE + 1), held: 0, resized: false, failed: None };
        let shared = Arc::new(Shared { state: Mutex::new(state), stop: AtomicBool::new(false), wake: Mutex::new(None) });
        let theirs = Arc::clone(&shared);
        let thread = std::thread::Builder::new()
            .name("skydive-duplication".into())
            .spawn(move || acquire.run(&theirs))
            .map_err(|_| MediaError::Unsupported("no desktop duplication thread"))?;
        Ok(Self { shared, thread: Some(thread), size, current: None })
    }

    /// The display's size as the duplication last saw it.
    pub fn size(&self) -> Size {
        self.size
    }

    /// Calls `wake` from the duplication's thread whenever a picture arrives, replacing an earlier one.
    pub fn on_arrival(&mut self, wake: Arc<dyn Fn() + Send + Sync>) {
        *self.shared.wake.lock().unwrap_or_else(PoisonError::into_inner) = Some(wake);
    }

    /// [`super::DisplayCapture::latest_each`] for Desktop Duplication.
    pub fn latest_each(&mut self, each: &mut dyn FnMut(&ID3D11Texture2D, MonoTime, bool)) -> Result<Option<Latest<'_>>, MediaError> {
        // References to the pictures to hand on, taken under the lock; at most QUEUE, no allocation.
        let mut taken: [Option<Held>; QUEUE] = Default::default();
        let generation = {
            let mut state = self.shared.state();
            if let Some(e) = state.failed.take() {
                return Err(e);
            }
            // Ended without saying why (its error was returned already): the pictures stopped.
            if self.thread.as_ref().is_some_and(JoinHandle::is_finished) {
                return Err(MediaError::Unsupported("the desktop duplication thread ended"));
            }
            if std::mem::take(&mut state.resized) {
                state.held = 0;
                self.current = None;
                self.size = state.size;
                return Ok(None);
            }
            let State { ring, queue, held, generation, .. } = &mut *state;
            for (place, stamp) in taken.iter_mut().zip(queue.drain(..)) {
                *held |= bit(stamp.slot);
                *place = ring.get(stamp.slot).map(|t| Held { texture: t.clone(), stamp });
            }
            *generation
        };
        let mut any = false;
        for held in taken.into_iter().flatten() {
            each(&held.texture, held.stamp.time, held.stamp.pointer_only);
            self.current = Some(held);
            any = true;
        }
        if any {
            // Only the newest stays held; the others' slots are free again.
            let mut state = self.shared.state();
            if state.generation == generation {
                state.held = self.current.as_ref().map_or(0, |h| bit(h.stamp.slot));
            }
        }
        Ok(self.current.as_ref().map(|h| Latest { texture: &h.texture, time: h.stamp.time, arrived: h.stamp.arrived }))
    }
}

impl Drop for Duplication {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        if let Some(thread) = self.thread.take() {
            // The thread checks `stop` at least every `acquire::WAIT_MS`.
            let _ = thread.join();
        }
    }
}

#[cfg(test)]
mod tests;
