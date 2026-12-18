//! The event queue of an asynchronous (hardware) encoder: `BeginGetEvent` with a callback that
//! signals a Win32 event, so every wait has a deadline.

use std::sync::Mutex;

use windows::Win32::Foundation::{CloseHandle, E_NOTIMPL, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Media::MediaFoundation::{IMFAsyncCallback, IMFAsyncCallback_Impl, IMFAsyncResult, IMFMediaEventGenerator};
use windows::Win32::System::Threading::{CreateEventW, SetEvent, WaitForSingleObject};
use windows::core::{ComObject, IUnknown, Ref, implement};

use crate::MediaError;
use crate::capture::os;
use crate::clock::{self, MonoTime};

/// A Win32 event handle; usable from any thread.
struct Signal(HANDLE);

// SAFETY: a kernel event handle may be waited on and set from any thread.
unsafe impl Send for Signal {}
// SAFETY: as above; the handle is only read.
unsafe impl Sync for Signal {}

/// The result Media Foundation hands the callback.
struct AsyncResult(IMFAsyncResult);

// SAFETY: Media Foundation's asynchronous results are free-threaded; the
// callback runs on a work-queue thread and the result is ended on ours.
unsafe impl Send for AsyncResult {}

#[implement(IMFAsyncCallback)]
struct EventSink {
    signal: Signal,
    result: Mutex<Option<AsyncResult>>,
}

impl IMFAsyncCallback_Impl for EventSink_Impl {
    fn GetParameters(&self, _flags: *mut u32, _queue: *mut u32) -> windows::core::Result<()> {
        Err(E_NOTIMPL.into())
    }

    fn Invoke(&self, result: Ref<IMFAsyncResult>) -> windows::core::Result<()> {
        if let Ok(mut slot) = self.result.lock() {
            *slot = result.cloned().map(AsyncResult);
        }
        // SAFETY: the event handle is owned by this object and open until it drops.
        unsafe { SetEvent(self.signal.0) }
    }
}

impl Drop for EventSink {
    fn drop(&mut self) {
        // SAFETY: the handle came from CreateEventW and is closed only here.
        let _ = unsafe { CloseHandle(self.signal.0) };
    }
}

/// The event queue of an asynchronous transform, one request at a time.
pub(super) struct Events {
    generator: IMFMediaEventGenerator,
    sink: ComObject<EventSink>,
    callback: IMFAsyncCallback,
    pending: bool,
}

impl Events {
    pub(super) fn new(generator: IMFMediaEventGenerator) -> Result<Self, MediaError> {
        // SAFETY: plain call: an unnamed auto-reset event, not signalled.
        let signal = unsafe { CreateEventW(None, false, false, None) }.map_err(os("event"))?;
        let sink = ComObject::new(EventSink { signal: Signal(signal), result: Mutex::new(None) });
        let callback: IMFAsyncCallback = sink.to_interface();
        Ok(Self { generator, sink, callback, pending: false })
    }

    /// The next event's type, or `None` if none came by `deadline`.
    pub(super) fn next(&mut self, deadline: MonoTime) -> Result<Option<u32>, MediaError> {
        if !self.pending {
            // SAFETY: plain COM call with a live callback; no state object.
            unsafe { self.generator.BeginGetEvent(&self.callback, None::<&IUnknown>) }.map_err(os("encoder event"))?;
            self.pending = true;
        }
        let left_ms = u32::try_from(deadline.since(clock::now()).div_ceil(clock::NS_PER_MS)).unwrap_or(u32::MAX);
        // SAFETY: the handle is open for as long as `sink` lives.
        if unsafe { WaitForSingleObject(self.sink.signal.0, left_ms) } != WAIT_OBJECT_0 {
            return Ok(None);
        }
        self.pending = false;
        let result = self.sink.result.lock().ok().and_then(|mut r| r.take()).ok_or(MediaError::Unsupported("encoder event lost"))?;
        // SAFETY: plain COM call with the result of our BeginGetEvent.
        let event = unsafe { self.generator.EndGetEvent(&result.0) }.map_err(os("encoder event"))?;
        // SAFETY: plain COM call.
        let status = unsafe { event.GetStatus() }.map_err(os("encoder event"))?;
        status.ok().map_err(os("encoder"))?;
        // SAFETY: plain COM call.
        unsafe { event.GetType() }.map(Some).map_err(os("encoder event"))
    }
}

impl Events {
    /// Waits (until `deadline`) for an outstanding request to complete and ends it.
    pub(super) fn finish(&mut self, deadline: MonoTime) {
        if !self.pending {
            return;
        }
        let left_ms = u32::try_from(deadline.since(clock::now()).div_ceil(clock::NS_PER_MS)).unwrap_or(u32::MAX);
        // SAFETY: the handle is open for as long as `sink` lives.
        if unsafe { WaitForSingleObject(self.sink.signal.0, left_ms) } != WAIT_OBJECT_0 {
            return;
        }
        self.pending = false;
        if let Some(result) = self.sink.result.lock().ok().and_then(|mut r| r.take()) {
            // SAFETY: plain COM call with the result of our BeginGetEvent; after
            // shutdown it returns an error, which is expected.
            let _ = unsafe { self.generator.EndGetEvent(&result.0) };
        }
    }
}
