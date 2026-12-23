//! ScreenCaptureKit: the Screen Recording check, the displays and one display's stream. The only
//! module with `unsafe` (foreign calls); each block says why it holds.
//!
//! Each new picture arrives on a serial dispatch queue as an IOSurface-backed `CVPixelBuffer`
//! from a pool of [`QUEUE_DEPTH`] that ScreenCaptureKit reuses. Its rows are locked read-only and
//! lent to the callback as they are, with no copy of our own; the `skydive` adapter scales them
//! into the surface's one reused buffer.

use std::panic::{self, AssertUnwindSafe};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex, PoisonError, mpsc};
use std::time::{Duration, Instant};

use block2::{DynBlock, RcBlock};
use dispatch2::{DispatchQueue, DispatchRetained};
use objc2::rc::Retained;
use objc2::runtime::ProtocolObject;
use objc2::{AllocAnyThread, DefinedClass, define_class, msg_send};
use objc2_core_foundation::CFDictionary;
use objc2_core_graphics::{
    CGDisplayCopyDisplayMode, CGDisplayMode, CGMainDisplayID, CGPreflightScreenCaptureAccess, CGRequestScreenCaptureAccess,
};
use objc2_core_media::{CMSampleBuffer, CMTime};
use objc2_core_video::{
    CVPixelBuffer, CVPixelBufferGetBaseAddress, CVPixelBufferGetBytesPerRow, CVPixelBufferGetHeight, CVPixelBufferGetPixelFormatType,
    CVPixelBufferGetWidth, CVPixelBufferLockBaseAddress, CVPixelBufferLockFlags, CVPixelBufferUnlockBaseAddress, kCVPixelFormatType_32BGRA,
    kCVReturnSuccess,
};
use objc2_foundation::{NSArray, NSError, NSNumber, NSObject, NSObjectProtocol, NSString};
use objc2_screen_capture_kit::{
    SCContentFilter, SCDisplay, SCFrameStatus, SCRunningApplication, SCShareableContent, SCStream, SCStreamConfiguration, SCStreamDelegate,
    SCStreamErrorDomain, SCStreamFrameInfoStatus, SCStreamOutput, SCStreamOutputType,
};

use crate::capture::{CAPTURE_EVERY, Display, OnFrame, State};
use crate::error::{self, CaptureError};
use crate::frame::{self, BgraFrame};

/// How long ScreenCaptureKit may take to answer a request (the displays, start, stop).
const ANSWER_WITHIN: Duration = Duration::from_secs(5);
/// Pictures ScreenCaptureKit may have in flight: its pool of reused buffers (3 is its smallest).
const QUEUE_DEPTH: isize = 3;

pub(crate) fn granted() -> bool {
    CGPreflightScreenCaptureAccess()
}

pub(crate) fn request() -> bool {
    CGRequestScreenCaptureAccess()
}

/// Refuses before any ScreenCaptureKit call when Screen Recording is not granted: those calls
/// would show the system prompt by themselves, and only the host may decide to ask.
fn preflight() -> Result<(), CaptureError> {
    // Makes sure this process has its window-server connection before ScreenCaptureKit is asked
    // (cheap, and nothing changes when it already has one).
    let _ = CGMainDisplayID();
    if granted() { Ok(()) } else { Err(CaptureError::NotGranted { app: error::app_name() }) }
}

pub(crate) fn displays() -> Result<Vec<Display>, CaptureError> {
    preflight()?;
    let content = shareable_content()?;
    let main = CGMainDisplayID();
    // SAFETY: a getter on a valid SCShareableContent.
    let list = unsafe { content.displays() };
    Ok(list.iter().map(|d| display_of(&d, main)).collect())
}

fn display_of(d: &SCDisplay, main: u32) -> Display {
    // SAFETY: a getter on a valid SCDisplay.
    let id = unsafe { d.displayID() };
    let mode = CGDisplayCopyDisplayMode(id);
    let pixels = (CGDisplayMode::pixel_width(mode.as_deref()), CGDisplayMode::pixel_height(mode.as_deref()));
    let (w, h) = if pixels.0 > 0 && pixels.1 > 0 {
        pixels
    } else {
        // SAFETY: getters on a valid SCDisplay (its size in points: the mode is gone).
        let points = unsafe { (d.width(), d.height()) };
        (usize::try_from(points.0).unwrap_or(0), usize::try_from(points.1).unwrap_or(0))
    };
    let side = |v: usize| u32::try_from(v).unwrap_or(u32::MAX);
    Display { id, width: side(w), height: side(h), main: id == main }
}

/// The shareable content, handed from its completion handler to the thread waiting for it.
struct SendableContent(Retained<SCShareableContent>);

// SAFETY: `SCShareableContent` is an immutable snapshot; it is moved once, from the completion
// handler to the one thread that waits for it, and Objective-C reference counting is atomic.
unsafe impl Send for SendableContent {}

/// A ScreenCaptureKit error, read inside the completion handler.
struct Failure {
    code: Option<isize>,
    text: String,
}

impl Failure {
    fn of(e: &NSError) -> Failure {
        // SAFETY: reading an immutable framework constant.
        let domain: &NSString = unsafe { SCStreamErrorDomain };
        let code = (*e.domain() == *domain).then(|| e.code());
        Failure { code, text: e.localizedDescription().to_string() }
    }

    fn into_error(self, display: Option<u32>) -> CaptureError {
        match self.code {
            Some(code) => error::from_stream_error(code, &self.text, display, error::app_name),
            None => CaptureError::Failed(self.text),
        }
    }
}

fn no_answer(what: &str) -> CaptureError {
    CaptureError::Failed(format!("ScreenCaptureKit did not {what} within {} s", ANSWER_WITHIN.as_secs()))
}

fn shareable_content() -> Result<Retained<SCShareableContent>, CaptureError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handler = RcBlock::new(move |content: *mut SCShareableContent, error: *mut NSError| {
        // SAFETY: ScreenCaptureKit passes a valid content object or null; retaining keeps it past
        // the handler.
        let content = unsafe { Retained::retain(content) };
        // SAFETY: a valid error or null, read before the handler returns.
        let failure = unsafe { error.as_ref() }.map(Failure::of);
        let _ = tx.try_send(content.map(SendableContent).ok_or(failure));
    });
    // SAFETY: the handler has the declared signature; ScreenCaptureKit copies the block.
    unsafe { SCShareableContent::getShareableContentWithCompletionHandler(&handler) };
    match rx.recv_timeout(ANSWER_WITHIN) {
        Ok(Ok(SendableContent(content))) => Ok(content),
        Ok(Err(Some(failure))) => Err(failure.into_error(None)),
        Ok(Err(None)) => Err(CaptureError::Failed("ScreenCaptureKit listed nothing to capture".into())),
        Err(_) => Err(no_answer("list the displays")),
    }
}

/// Makes a request that answers through a `(NSError?)` completion handler, and waits for it.
fn answered(what: &str, display: Option<u32>, call: impl FnOnce(&DynBlock<dyn Fn(*mut NSError)>)) -> Result<(), CaptureError> {
    let (tx, rx) = mpsc::sync_channel(1);
    let handler = RcBlock::new(move |error: *mut NSError| {
        // SAFETY: a valid error or null, read before the handler returns.
        let _ = tx.try_send(unsafe { error.as_ref() }.map(Failure::of));
    });
    call(&handler);
    match rx.recv_timeout(ANSWER_WITHIN) {
        Ok(None) => Ok(()),
        Ok(Some(failure)) => Err(failure.into_error(display)),
        Err(_) => Err(no_answer(what)),
    }
}

/// The receiver's state: the host's callback and the stream's counts.
struct Ivars {
    display: u32,
    state: Arc<State>,
    on_frame: Mutex<OnFrame>,
}

define_class!(
    // SAFETY: NSObject has no subclassing requirements, and `Receiver` does not implement `Drop`.
    #[unsafe(super(NSObject))]
    #[name = "SkydiveMacosStreamReceiver"]
    #[ivars = Ivars]
    struct Receiver;

    // SAFETY: NSObjectProtocol has no requirements beyond NSObject's.
    unsafe impl NSObjectProtocol for Receiver {}

    // SAFETY: the method's signature matches `stream:didOutputSampleBuffer:ofType:`.
    unsafe impl SCStreamOutput for Receiver {
        #[unsafe(method(stream:didOutputSampleBuffer:ofType:))]
        fn did_output(&self, _stream: &SCStream, sample: &CMSampleBuffer, kind: SCStreamOutputType) {
            if kind == SCStreamOutputType::Screen {
                deliver(self.ivars(), sample);
            }
        }
    }

    // SAFETY: the method's signature matches `stream:didStopWithError:`.
    unsafe impl SCStreamDelegate for Receiver {
        #[unsafe(method(stream:didStopWithError:))]
        fn did_stop(&self, _stream: &SCStream, error: &NSError) {
            let ivars = self.ivars();
            ivars.state.stop(Failure::of(error).into_error(Some(ivars.display)));
        }
    }
);

impl Receiver {
    fn new(ivars: Ivars) -> Retained<Receiver> {
        let this = Receiver::alloc().set_ivars(ivars);
        // SAFETY: NSObject's `init` on a freshly allocated object.
        unsafe { msg_send![super(this), init] }
    }
}

/// The frame's `SCFrameStatus`, from its attachments. `None` when it has none.
fn frame_status(sample: &CMSampleBuffer) -> Option<SCFrameStatus> {
    // SAFETY: a getter on a valid sample buffer; `false` creates nothing.
    let attachments = unsafe { sample.sample_attachments_array(false) }?;
    if attachments.count() < 1 {
        return None;
    }
    // SAFETY: index 0 is in range; the array holds one CFDictionary per sample, alive as long as
    // `attachments`.
    let dict = unsafe { attachments.value_at_index(0) }.cast::<CFDictionary>();
    // SAFETY: a valid dictionary or null.
    let dict = unsafe { dict.as_ref() }?;
    // SAFETY: reading an immutable framework constant (an NSString, toll-free bridged to the
    // CFString key).
    let key: &NSString = unsafe { SCStreamFrameInfoStatus };
    // SAFETY: looking up a valid key in a valid dictionary; the value stays owned by it.
    let value = unsafe { dict.value(std::ptr::from_ref(key).cast()) }.cast::<NSNumber>();
    // SAFETY: the status is a CFNumber (toll-free bridged to NSNumber) or absent.
    let number = unsafe { value.as_ref() }?;
    Some(SCFrameStatus(number.integerValue()))
}

/// Frames that carry no new picture: nothing changed (idle), the display is asleep (blank), the
/// stream is paused or over.
const NO_PICTURE: [SCFrameStatus; 4] = [SCFrameStatus::Idle, SCFrameStatus::Blank, SCFrameStatus::Suspended, SCFrameStatus::Stopped];

/// One sample from the stream: a new picture (complete, or the first after the start) goes to the
/// callback; a frame without one is skipped.
fn deliver(ivars: &Ivars, sample: &CMSampleBuffer) {
    let captured = Instant::now();
    if frame_status(sample).is_some_and(|s| NO_PICTURE.contains(&s)) {
        return;
    }
    // SAFETY: a getter on a valid sample buffer.
    let Some(pixels) = (unsafe { sample.image_buffer() }) else {
        return;
    };
    let state = &ivars.state;
    let lent = with_rows(&pixels, |width, height, stride, rows| {
        state.pictures.fetch_add(1, Ordering::Relaxed);
        let frame = BgraFrame { width, height, stride, pixels: rows, captured };
        let mut on_frame = ivars.on_frame.lock().unwrap_or_else(PoisonError::into_inner);
        // A panic must not unwind into ScreenCaptureKit's queue.
        if panic::catch_unwind(AssertUnwindSafe(|| on_frame(frame))).is_err() {
            state.failures.fetch_add(1, Ordering::Relaxed);
        }
    });
    if !lent {
        state.failures.fetch_add(1, Ordering::Relaxed);
    }
}

/// Locks `pixels` read-only and lends its BGRA rows to `f`; false (and `f` not called) when the
/// buffer cannot be locked or is not the BGRA asked for.
fn with_rows(pixels: &CVPixelBuffer, f: impl FnOnce(u32, u32, usize, &[u8])) -> bool {
    if CVPixelBufferGetPixelFormatType(pixels) != kCVPixelFormatType_32BGRA {
        return false;
    }
    // SAFETY: locking a valid pixel buffer read-only; unlocked below on every path.
    if unsafe { CVPixelBufferLockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) } != kCVReturnSuccess {
        return false;
    }
    let (width, height) = (CVPixelBufferGetWidth(pixels), CVPixelBufferGetHeight(pixels));
    let stride = CVPixelBufferGetBytesPerRow(pixels);
    let base = CVPixelBufferGetBaseAddress(pixels).cast::<u8>();
    let size = u32::try_from(width).ok().zip(u32::try_from(height).ok());
    let len = size.and_then(|(w, h)| frame::bgra_len(w, h, stride));
    let lent = match (size, len) {
        (Some((w, h)), Some(len)) if !base.is_null() => {
            // SAFETY: while locked, the base address points at `stride` × `height` readable bytes,
            // of which `len` is a prefix; the slice is not used past the unlock.
            let rows = unsafe { std::slice::from_raw_parts(base, len) };
            f(w, h, stride, rows);
            true
        }
        _ => false,
    };
    // SAFETY: matches the lock above.
    unsafe { CVPixelBufferUnlockBaseAddress(pixels, CVPixelBufferLockFlags::ReadOnly) };
    lent
}

fn find_display(content: &SCShareableContent, id: u32) -> Option<Retained<SCDisplay>> {
    // SAFETY: a getter on a valid SCShareableContent.
    let list = unsafe { content.displays() };
    // SAFETY: a getter on a valid SCDisplay.
    list.iter().find(|d| unsafe { d.displayID() } == id)
}

/// This process's entries among the capturable applications (none or one).
fn own_apps(content: &SCShareableContent) -> Vec<Retained<SCRunningApplication>> {
    let pid = i32::try_from(std::process::id()).unwrap_or(-1);
    // SAFETY: a getter on a valid SCShareableContent.
    let apps = unsafe { content.applications() };
    // SAFETY: a getter on a valid SCRunningApplication.
    apps.iter().filter(|a| unsafe { a.processID() } == pid).collect()
}

/// A running stream. Dropping it stops the stream and waits for the callbacks to finish.
pub(crate) struct Stream {
    handle: Retained<SCStream>,
    queue: DispatchRetained<DispatchQueue>,
    // The output and delegate, kept alive as long as the stream: ScreenCaptureKit is not relied
    // on to retain them.
    _receiver: Retained<Receiver>,
}

// SAFETY: the stream is only started (before this value exists) and stopped (in `drop`); both are
// asynchronous ScreenCaptureKit requests that may be made from any thread, and the receiver's
// state is `Send` and `Sync` (an `Arc`, atomics and mutexes).
unsafe impl Send for Stream {}

pub(crate) fn start(display: u32, width: u32, height: u32, state: Arc<State>, on_frame: OnFrame) -> Result<Stream, CaptureError> {
    preflight()?;
    let content = shareable_content()?;
    let target = find_display(&content, display).ok_or(CaptureError::NoDisplay { id: Some(display) })?;
    // This process's own windows (an overlay, a tray menu) stay out of the pictures.
    let ours = NSArray::from_retained_slice(&own_apps(&content));
    // SAFETY: initialising a freshly allocated filter with valid arguments.
    let filter = unsafe {
        SCContentFilter::initWithDisplay_excludingApplications_exceptingWindows(SCContentFilter::alloc(), &target, &ours, &NSArray::new())
    };
    // SAFETY: a new configuration, set before the stream uses it.
    let config = unsafe { SCStreamConfiguration::new() };
    let every = i64::try_from(CAPTURE_EVERY.as_millis()).unwrap_or(100);
    // SAFETY: plain setters on a configuration nothing else holds yet.
    unsafe {
        config.setWidth(width as usize);
        config.setHeight(height as usize);
        config.setPixelFormat(kCVPixelFormatType_32BGRA);
        config.setMinimumFrameInterval(CMTime::new(every, 1000));
        config.setQueueDepth(QUEUE_DEPTH);
        config.setShowsCursor(true);
    }
    let receiver = Receiver::new(Ivars { display, state, on_frame: Mutex::new(on_frame) });
    // SAFETY: initialising a freshly allocated stream with valid arguments; the delegate is kept
    // alive by `Stream`.
    let stream = unsafe {
        SCStream::initWithFilter_configuration_delegate(
            SCStream::alloc(),
            &filter,
            &config,
            Some(ProtocolObject::<dyn SCStreamDelegate>::from_ref(&*receiver)),
        )
    };
    let queue = DispatchQueue::new("skydive-macos-capture", None);
    let output = ProtocolObject::<dyn SCStreamOutput>::from_ref(&*receiver);
    // SAFETY: adding a valid output on a serial queue, both kept alive by `Stream`.
    unsafe { stream.addStreamOutput_type_sampleHandlerQueue_error(output, SCStreamOutputType::Screen, Some(&queue)) }
        .map_err(|e| Failure::of(&e).into_error(Some(display)))?;
    // From here a failed or unanswered start is stopped again by the drop.
    let stream = Stream { handle: stream, queue, _receiver: receiver };
    // SAFETY: the handler has the declared signature; ScreenCaptureKit copies the block.
    answered("start capturing", Some(display), |h| unsafe { stream.handle.startCaptureWithCompletionHandler(Some(h)) })?;
    Ok(stream)
}

impl Drop for Stream {
    fn drop(&mut self) {
        // SAFETY: the handler has the declared signature; ScreenCaptureKit copies the block.
        let _ = answered("stop capturing", None, |h| unsafe { self.handle.stopCaptureWithCompletionHandler(Some(h)) });
        // A picture already queued finishes before the callback (and what it holds) is dropped.
        self.queue.exec_sync(|| {});
    }
}
