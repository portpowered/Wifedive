//! The duplication's thread: takes each new desktop picture (`AcquireNextFrame`), copies it into a
//! free ring slot, draws the cursor in, lets the picture go (`ReleaseFrame`) and wakes the lane.
//!
//! A picture is new when the desktop changed (`LastPresentTime` set), when the pointer moved, showed,
//! hid or changed shape (a cursor move with no screen change is a new picture, as with Graphics
//! Capture), and the first one after the duplication was (re)made. Each one queued is the last good
//! desktop picture ([`Desktop`]) with the pointer drawn in: a pointer-only picture's own texture is
//! not read (Windows may hand it unconverted, in 16-bit float). Between pictures the thread waits out
//! 1/[`CAPTURE_MAX_RATE`] (Desktop Duplication has no rate cap of its own; what changes meanwhile is
//! in the next picture). It asks for a picture without waiting ([`ACQUIRE_TIMEOUT_MS`]) and, when
//! there is none, asks again [`POLL_NS`] later ([`next_ask`]): it never waits inside a Windows call
//! that holds the device's lock.
//!
//! A failure drops the duplication and makes it again, as [`give_up`] decides: while Windows does not
//! allow it for now (`DXGI_ERROR_ACCESS_LOST` on a mode change or a full-screen exclusive app,
//! `E_ACCESSDENIED` on a secure desktop such as UAC or the lock screen, too many duplications) for
//! as long as that lasts; after any other failure (the display no longer on the adapter, pictures at
//! another size) for [`OUTAGE_MAX_NS`] from the outage's start. A new size rebuilds the ring and is
//! reported once. A lost device, a display that comes back rotated (or HDR with no
//! `DuplicateOutput1`), a new desktop picture in a format neither copied nor converted
//! ([`desktop::refusal`]), an HDR display with no converted picture within
//! [`desktop::FIRST_PRESENT_MAX_NS`], an outage past that, or a panic, ends the
//! thread with an error: the lane rebuilds its pipeline, which finds the display again and falls back
//! to Graphics Capture if the duplication cannot start.

use windows::Win32::Foundation::{E_ACCESSDENIED, POINT, RECT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_TEXTURE2D_DESC, ID3D11Device, ID3D11DeviceContext, ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIDevice, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutput6, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::{DeleteObject, HMONITOR};
use windows::Win32::UI::WindowsAndMessaging::{CURSOR_SHOWING, CURSORINFO, GetCursorInfo, GetIconInfo, HICON, ICONINFO};
use windows::core::{HRESULT, Interface};

use super::super::cursor::{Painter, Shape, ShapeKind};
use super::super::{CAPTURE_MAX_RATE, Gpu, OUTPUTS_MAX, os, refresh_ns};
use super::desktop::{self, Desktop};
use super::{RING, Shared, Stamp};
use crate::clock::{self, MonoTime};
use crate::{MediaError, Size};

/// The pause between attempts to make the duplication again, and the longest any wait of the thread
/// lasts: it sees `stop` at least this often.
pub(super) const WAIT_MS: u32 = 20;
/// How long `AcquireNextFrame` may wait for a picture: not at all. DXGI holds the device's lock
/// while it waits, and the device is shared (multithread-protected) with the encoder, which would
/// then wait for the next composition too (measured: take to encoded p50 31–54 ms with a 20 ms
/// wait, under 2 ms without).
pub(super) const ACQUIRE_TIMEOUT_MS: u32 = 0;
/// The pause between asking for a picture and asking again, holding no lock: about half of it is
/// added to a picture's arrival on average, and a still desktop costs about 1000 wakeups a second
/// (each an `AcquireNextFrame` that returns at once).
pub(super) const POLL_NS: u64 = clock::NS_PER_MS;
/// The shortest interval between pictures handed on.
pub(super) const MIN_INTERVAL_NS: u64 = clock::NS_PER_S / CAPTURE_MAX_RATE;

/// When the thread next asks for a picture: [`POLL_NS`] after it last asked (`asked`), and not
/// before [`MIN_INTERVAL_NS`] after the last picture handed on arrived (`last`).
pub(super) fn next_ask(last: MonoTime, asked: MonoTime) -> MonoTime {
    last.add_ns(MIN_INTERVAL_NS).max(asked.add_ns(POLL_NS))
}

/// The longest the duplication may stay lost after a failure Windows does not call temporary,
/// counted from the outage's start: long enough for a display change to settle.
pub(super) const OUTAGE_MAX_NS: u64 = 3 * clock::NS_PER_S;

/// How a failure of the duplication is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Outage {
    /// Windows does not allow a duplication for now: retried until it does.
    Transient,
    /// Anything else: retried until [`OUTAGE_MAX_NS`] has passed since the outage began.
    Other,
    /// Retrying cannot help (rotated, a picture format neither copied nor converted, the device
    /// lost): ended at once.
    Lasting,
}

/// The retry policy: whether an outage of `outage_ns` so far, last failed as `kind`, is handed to
/// the lane (which rebuilds its pipeline) instead of making the duplication again.
pub(super) fn give_up(kind: Outage, outage_ns: u64) -> bool {
    match kind {
        Outage::Transient => false,
        Outage::Other => outage_ns >= OUTAGE_MAX_NS,
        Outage::Lasting => true,
    }
}

/// The kind of a failed Windows call: the duplication lost (`DXGI_ERROR_ACCESS_LOST`), a secure
/// desktop shown (`E_ACCESSDENIED`) and too many duplications are temporary.
pub(super) fn outage_of(code: HRESULT) -> Outage {
    match code {
        E_ACCESSDENIED | DXGI_ERROR_NOT_CURRENTLY_AVAILABLE | DXGI_ERROR_ACCESS_LOST => Outage::Transient,
        _ => Outage::Other,
    }
}

/// Why the duplication failed, and how it is retried.
struct Failed {
    error: MediaError,
    outage: Outage,
}

impl Failed {
    fn other(error: MediaError) -> Self {
        Self { error, outage: Outage::Other }
    }

    fn lasting(error: MediaError) -> Self {
        Self { error, outage: Outage::Lasting }
    }

    fn call(what: &'static str, e: &windows::core::Error) -> Self {
        Self { error: os(what)(e.clone()), outage: outage_of(e.code()) }
    }
}

/// What became of a picture `AcquireNextFrame` gave.
enum Taken {
    /// Copied and queued for the lane.
    Queued,
    /// Nothing new in it, or no slot free: dropped.
    Skipped,
    /// It cannot be copied as it is.
    Wrong(Failed),
}

/// Where the pointer is and whether it shows, and the buffer its shapes are read into.
#[derive(Default)]
struct Pointer {
    visible: bool,
    at: POINT,
    buffer: Vec<u8>,
}

impl Pointer {
    /// The pointer as Windows has it now, on the display whose top-left corner is `origin`.
    fn seeded(origin: POINT) -> Self {
        let mut pointer = Self::default();
        pointer.seed(origin);
        pointer
    }

    /// Takes the pointer's place and visibility from Windows (`GetCursorInfo`): a new duplication's
    /// first picture need not report them, and the pointer would stay hidden until it moved.
    fn seed(&mut self, origin: POINT) {
        let mut info = CURSORINFO { cbSize: u32::try_from(size_of::<CURSORINFO>()).unwrap_or(0), ..Default::default() };
        // SAFETY: `info` is a CURSORINFO with its size set.
        if unsafe { GetCursorInfo(&raw mut info) }.is_err() {
            return;
        }
        self.visible = info.flags.0 & CURSOR_SHOWING.0 != 0;
        let hot = if self.visible { hot_spot(HICON(info.hCursor.0)) } else { POINT::default() };
        // Desktop Duplication places the shape's top-left corner, Windows the hot spot.
        self.at = POINT { x: info.ptScreenPos.x - origin.x - hot.x, y: info.ptScreenPos.y - origin.y - hot.y };
    }
}

/// The hot spot of `cursor`, `(0, 0)` if Windows does not give it.
fn hot_spot(cursor: HICON) -> POINT {
    let mut icon = ICONINFO::default();
    // SAFETY: a cursor handle from `GetCursorInfo`; `icon` is a valid place for the result.
    if unsafe { GetIconInfo(cursor, &raw mut icon) }.is_err() {
        return POINT::default();
    }
    for bitmap in [icon.hbmMask, icon.hbmColor] {
        if !bitmap.is_invalid() {
            // SAFETY: `GetIconInfo` made this bitmap for the caller, who deletes it.
            let _ = unsafe { DeleteObject(bitmap.into()) };
        }
    }
    POINT { x: i32::try_from(icon.xHotspot).unwrap_or(0), y: i32::try_from(icon.yHotspot).unwrap_or(0) }
}

/// One duplication of the display and the ring's render targets, owned by the thread.
pub(super) struct Acquire {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    /// The display's `HMONITOR`, kept as a number: the handle type is not `Send`.
    monitor: isize,
    duplication: Option<IDXGIOutputDuplication>,
    ring: Vec<ID3D11Texture2D>,
    targets: Vec<ID3D11RenderTargetView>,
    size: Size,
    /// The last good desktop picture, each queued picture's background.
    desktop: Desktop,
    painter: Painter,
    pointer: Pointer,
    /// The next picture is the first of a new duplication: always handed on.
    fresh: bool,
    /// When the duplication was last made.
    opened: MonoTime,
    refresh_ns: Option<u64>,
    /// The last present's composition time: the refresh grid a pointer-only picture is put on.
    grid: Option<MonoTime>,
    /// When the last picture handed on arrived.
    last: MonoTime,
    /// When the thread last asked for a picture.
    asked: MonoTime,
    /// When the duplication first failed since the last picture handed on.
    outage_since: Option<MonoTime>,
}

impl Acquire {
    /// The duplication of `monitor` on `gpu`'s adapter, with its ring (also returned for the lane)
    /// and the display's size.
    pub fn open(gpu: &Gpu, monitor: HMONITOR) -> Result<(Self, Vec<ID3D11Texture2D>, Size), MediaError> {
        let Made { duplication, size, origin, hdr } = duplicate(&gpu.device, monitor).map_err(|f| f.error)?;
        let painter = Painter::new(&gpu.device, &gpu.context)?;
        let desktop = Desktop::new(&gpu.device, &gpu.context, size, hdr)?;
        let (ring, targets) = ring(&gpu.device, size)?;
        let acquire = Self {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            monitor: monitor.0 as isize,
            duplication: Some(duplication),
            ring: ring.clone(),
            targets,
            size,
            desktop,
            painter,
            pointer: Pointer::seeded(origin),
            fresh: true,
            opened: clock::now(),
            refresh_ns: refresh_ns(monitor),
            grid: None,
            last: MonoTime(0),
            asked: MonoTime(0),
            outage_since: None,
        };
        Ok((acquire, ring, size))
    }

    /// Takes pictures until `shared.stop`, or until an error the duplication cannot recover from,
    /// which the lane then gets.
    pub fn run(mut self, shared: &Shared) {
        raise_thread();
        let ended = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            while !shared.stop.load(std::sync::atomic::Ordering::Acquire) {
                self.turn(shared)?;
            }
            Ok(())
        }));
        let error = match ended {
            Ok(Ok(())) => return,
            Ok(Err(e)) => e,
            Err(_) => MediaError::Unsupported("the desktop duplication thread panicked"),
        };
        shared.state().failed = Some(error);
        shared.wake();
    }

    fn turn(&mut self, shared: &Shared) -> Result<(), MediaError> {
        let Some(duplication) = self.duplication.clone() else { return self.reopen(shared) };
        if desktop::first_present_overdue(self.desktop.hdr(), self.desktop.ready(), self.opened, clock::now()) {
            return self.lost(Failed::lasting(MediaError::Unsupported(desktop::NO_HDR_PRESENT)));
        }
        // No lock is held here: the encoder runs on while the thread waits.
        clock::sleep_until(next_ask(self.last, self.asked));
        self.asked = clock::now();
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: both out pointers are valid places; the duplication holds no picture (each one
        // taken is released below before the next call).
        let acquired = unsafe { duplication.AcquireNextFrame(ACQUIRE_TIMEOUT_MS, &raw mut info, &raw mut resource) };
        let result = match acquired {
            Ok(()) => {
                let copied = self.picture(shared, &duplication, &info, resource, clock::now());
                // SAFETY: balances the successful AcquireNextFrame; the picture's resource is dropped.
                let released = unsafe { duplication.ReleaseFrame() };
                released.and(copied)
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(Taken::Skipped),
            Err(e) => Err(e),
        };
        match result {
            Ok(Taken::Queued) => {
                self.outage_since = None;
                Ok(())
            }
            Ok(Taken::Skipped) => Ok(()),
            Ok(Taken::Wrong(failed)) => self.lost(failed),
            Err(e) => self.lost(Failed::call("desktop duplication picture", &e)),
        }
    }

    /// Drops the failed duplication so the next turn makes it again, or returns the failure when
    /// [`give_up`] says retrying no longer helps (a lost device always does).
    fn lost(&mut self, failed: Failed) -> Result<(), MediaError> {
        self.duplication = None;
        let now = clock::now();
        let since = *self.outage_since.get_or_insert(now);
        // SAFETY: plain COM call.
        let removed = unsafe { self.device.GetDeviceRemovedReason() }.is_err();
        let kind = if removed { Outage::Lasting } else { failed.outage };
        if give_up(kind, now.0.saturating_sub(since.0)) { Err(failed.error) } else { Ok(()) }
    }

    /// Takes a new picture as the desktop if it carries one ([`Desktop::update`]), copies the desktop
    /// into a free slot, draws the cursor in and queues it for the lane.
    fn picture(
        &mut self,
        shared: &Shared,
        duplication: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
        arrived: MonoTime,
    ) -> windows::core::Result<Taken> {
        let moved = self.pointer_update(duplication, info)?;
        let fresh = std::mem::take(&mut self.fresh);
        let present = info.LastPresentTime != 0;
        let Some(resource) = resource.filter(|_| present || moved || fresh) else { return Ok(Taken::Skipped) };
        let texture: ID3D11Texture2D = resource.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain COM call; `desc` is a valid place for the description.
        unsafe { texture.GetDesc(&raw mut desc) };
        if Size::new(desc.Width, desc.Height) != self.size {
            // The mode changed under us: make the duplication again, for a while.
            return Ok(Taken::Wrong(Failed::other(MediaError::Unsupported("the duplicated picture is not the display's size"))));
        }
        // Read before the picture is released (below, by the caller).
        let new = desktop::takes_desktop(present, fresh, self.desktop.hdr(), desc.Format);
        if let Err(e) = self.desktop.update(&self.context, &texture, desc.Format, new) {
            return Ok(Taken::Wrong(Failed::lasting(e)));
        }
        let Some(slot) = shared.state().free_slot() else { return Ok(Taken::Skipped) };
        let (Some(copy), Some(view)) = (self.ring.get(slot), self.targets.get(slot)) else { return Ok(Taken::Skipped) };
        if !self.desktop.copy_to(&self.context, copy) {
            return Ok(Taken::Skipped);
        }
        if self.pointer.visible {
            self.painter.draw(&self.context, view, self.pointer.at);
        }
        let time = if present {
            let time = clock::duplication_time(clock::from_qpc(info.LastPresentTime), arrived, self.refresh_ns);
            self.grid = Some(time);
            time
        } else {
            // The pointer's move time, put on the refresh grid: the composite that showed it.
            clock::pointer_time(clock::from_qpc(info.LastMouseUpdateTime), self.grid, arrived, self.refresh_ns)
        };
        shared.state().push(Stamp { slot, time, arrived, pointer_only: !present });
        shared.wake();
        self.last = arrived;
        Ok(Taken::Queued)
    }

    /// Takes the pointer's position and shape from the picture's report; true if what a picture
    /// shows of it changed.
    fn pointer_update(&mut self, duplication: &IDXGIOutputDuplication, info: &DXGI_OUTDUPL_FRAME_INFO) -> windows::core::Result<bool> {
        let p = &mut self.pointer;
        let mut moved = false;
        // Position and visibility are reported only with a pointer update.
        if info.LastMouseUpdateTime != 0 {
            let visible = info.PointerPosition.Visible.as_bool();
            moved = visible != p.visible || (visible && info.PointerPosition.Position != p.at);
            p.visible = visible;
            p.at = info.PointerPosition.Position;
        }
        if info.PointerShapeBufferSize == 0 {
            return Ok(moved);
        }
        p.buffer.resize(usize::try_from(info.PointerShapeBufferSize).unwrap_or(0), 0);
        let mut required = 0;
        let mut shape = DXGI_OUTDUPL_POINTER_SHAPE_INFO::default();
        let len = u32::try_from(p.buffer.len()).unwrap_or(0);
        // SAFETY: the buffer holds `len` writable bytes; the other out pointers are valid places.
        unsafe { duplication.GetFramePointerShape(len, p.buffer.as_mut_ptr().cast(), &raw mut required, &raw mut shape) }?;
        let converted = shape_kind(shape.Type).and_then(|k| Shape::convert(k, shape.Width, shape.Height, shape.Pitch, &p.buffer));
        // A shape that cannot be drawn leaves the last one: the pictures still come.
        if let Some(converted) = converted
            && self.painter.set_shape(&self.device, &converted).is_ok()
        {
            moved |= p.visible;
        }
        Ok(moved)
    }

    /// Makes the duplication again after it was lost; a new display size rebuilds the ring, and the
    /// lane hears of it. Waits [`WAIT_MS`] before returning when it cannot be made yet.
    fn reopen(&mut self, shared: &Shared) -> Result<(), MediaError> {
        let monitor = HMONITOR(self.monitor as *mut core::ffi::c_void);
        let Made { duplication, size, origin, hdr } = match duplicate(&self.device, monitor) {
            Ok(made) => made,
            Err(failed) => {
                self.lost(failed)?;
                std::thread::sleep(std::time::Duration::from_millis(u64::from(WAIT_MS)));
                return Ok(());
            }
        };
        if size != self.size {
            self.desktop.resize(&self.device, size)?;
            let (ring, targets) = ring(&self.device, size)?;
            (self.ring, self.targets, self.size) = (ring.clone(), targets, size);
            let mut state = shared.state();
            (state.ring, state.size, state.held, state.resized) = (ring, size, 0, true);
            state.generation += 1;
            state.queue.clear();
            drop(state);
            shared.wake();
        }
        (self.refresh_ns, self.grid, self.opened) = (refresh_ns(monitor), None, clock::now());
        self.desktop.set_hdr(hdr);
        self.duplication = Some(duplication);
        self.pointer.seed(origin);
        self.fresh = true;
        Ok(())
    }
}

fn shape_kind(kind: u32) -> Option<ShapeKind> {
    let kind = i32::try_from(kind).ok()?;
    match kind {
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR.0 => Some(ShapeKind::Color),
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR.0 => Some(ShapeKind::MaskedColor),
        k if k == DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME.0 => Some(ShapeKind::Monochrome),
        _ => None,
    }
}

/// The output of `device`'s adapter that shows `monitor`, and where it is on the virtual desktop.
fn output(device: &ID3D11Device, monitor: HMONITOR) -> Result<(IDXGIOutput, RECT), MediaError> {
    let dxgi: IDXGIDevice = device.cast().map_err(os("DXGI device"))?;
    // SAFETY: plain COM call.
    let adapter = unsafe { dxgi.GetAdapter() }.map_err(os("the capture device's adapter"))?;
    for i in 0..OUTPUTS_MAX {
        // SAFETY: plain COM call; past the last output it returns an error.
        let Ok(output) = (unsafe { adapter.EnumOutputs(i) }) else { break };
        // SAFETY: plain COM call.
        if let Ok(desc) = unsafe { output.GetDesc() }
            && desc.Monitor == monitor
        {
            return Ok((output, desc.DesktopCoordinates));
        }
    }
    Err(MediaError::Unsupported("the display is not on the capture device's adapter"))
}

/// A new duplication of a display.
struct Made {
    duplication: IDXGIOutputDuplication,
    size: Size,
    /// The output's top-left corner on the virtual desktop.
    origin: POINT,
    /// The display is in HDR (colour space G2084).
    hdr: bool,
}

/// Duplicates `monitor`'s output on `device`, as 8-bit BGRA (`DuplicateOutput1`, which converts the
/// pictures that carry a present from a 16-bit float or HDR desktop, where Windows has it; else
/// `DuplicateOutput`, which does the same on a 16-bit float SDR desktop but not on an HDR one, so it
/// is refused there).
fn duplicate(device: &ID3D11Device, monitor: HMONITOR) -> Result<Made, Failed> {
    let (output, at) = output(device, monitor).map_err(Failed::other)?;
    // SAFETY: plain COM call. Without `IDXGIOutput6` (before Windows 10 1703) the display is not HDR.
    let colour = output.cast::<IDXGIOutput6>().and_then(|o| unsafe { o.GetDesc1() }).map(|d| d.ColorSpace);
    let hdr = colour.is_ok_and(|c| c == DXGI_COLOR_SPACE_RGB_FULL_G2084_NONE_P2020);
    let formats = [DXGI_FORMAT_B8G8R8A8_UNORM];
    let output5 = output.cast::<IDXGIOutput5>();
    // SAFETY: a live device of the output's adapter; the format list outlives the call.
    let made = output5.as_ref().map_err(Clone::clone).and_then(|o| unsafe { o.DuplicateOutput1(device, 0, &formats) });
    let duplication = match made {
        Ok(d) => d,
        // HDR needs Windows's conversion: a refusal is retried as such (a secure desktop), not
        // answered with plain `DuplicateOutput`.
        Err(e) if hdr && output5.is_ok() => return Err(Failed::call(refused(e.code()), &e)),
        Err(_) if hdr => {
            return Err(Failed::lasting(MediaError::Unsupported(
                "the display is HDR and Windows offers no converting duplication (DuplicateOutput1)",
            )));
        }
        Err(_) => {
            let output: IDXGIOutput1 = output.cast().map_err(|e| Failed::call("DXGI output 1.1", &e))?;
            // SAFETY: a live device of the output's adapter.
            unsafe { output.DuplicateOutput(device) }.map_err(|e| Failed::call(refused(e.code()), &e))?
        }
    };
    // SAFETY: plain COM call.
    let desc = unsafe { duplication.GetDesc() };
    // The mode's format says little (a 16-bit float SDR desktop's is, while its presents come as
    // BGRA): each new desktop picture's own format is checked as it comes ([`Desktop::update`]).
    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
        return Err(Failed::lasting(MediaError::Unsupported("the duplicated display is rotated")));
    }
    Ok(Made { duplication, size: Size::new(desc.ModeDesc.Width, desc.ModeDesc.Height), origin: POINT { x: at.left, y: at.top }, hdr })
}

/// The step a refused `DuplicateOutput` names, the reason named where Windows documents one.
fn refused(code: HRESULT) -> &'static str {
    match code {
        E_ACCESSDENIED => "duplicate the display (access denied)",
        DXGI_ERROR_UNSUPPORTED => "duplicate the display (unsupported)",
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => "duplicate the display (too many duplications)",
        DXGI_ERROR_SESSION_DISCONNECTED => "duplicate the display (session disconnected)",
        _ => "duplicate the display",
    }
}

/// The ring: [`RING`] 8-bit BGRA textures of `size` the cursor can be drawn into and the scaler
/// read, and their render targets.
fn ring(device: &ID3D11Device, size: Size) -> Result<(Vec<ID3D11Texture2D>, Vec<ID3D11RenderTargetView>), MediaError> {
    (0..RING).map(|_| desktop::bgra(device, size)).collect::<Result<Vec<_>, _>>().map(|made| made.into_iter().unzip())
}

/// Runs this thread above normal priority and out of power throttling (`EcoQoS`), as the media
/// lane's thread is: a picture should be copied and handed on the moment it is composed. A refusal
/// leaves the thread as it was.
fn raise_thread() {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL, ThreadPowerThrottling,
    };
    // SAFETY: no preconditions; the calling thread's pseudo handle.
    let thread = unsafe { GetCurrentThread() };
    // SAFETY: the calling thread's pseudo handle.
    let _ = unsafe { SetThreadPriority(thread, THREAD_PRIORITY_ABOVE_NORMAL) };
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    let size = u32::try_from(size_of_val(&state)).unwrap_or(0);
    // SAFETY: the calling thread's pseudo handle and a structure of the class's type and size.
    let _ = unsafe { SetThreadInformation(thread, ThreadPowerThrottling, (&raw const state).cast(), size) };
}
