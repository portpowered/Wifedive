//! The duplication's thread: takes each new desktop picture (`AcquireNextFrame`), copies it into a
//! free ring slot, draws the cursor in, lets the picture go (`ReleaseFrame`) and wakes the lane.
//!
//! A picture is new when the desktop changed (`LastPresentTime` set), when the pointer moved, showed,
//! hid or changed shape (a cursor move with no screen change is a new picture, as with Graphics
//! Capture), and the first one after the duplication was (re)made. Between pictures the thread waits
//! out 1/[`CAPTURE_MAX_RATE`] (Desktop Duplication has no rate cap of its own; what changes meanwhile
//! is in the next picture). `DXGI_ERROR_ACCESS_LOST` (a mode change, a secure desktop such as UAC or
//! the lock screen, a full-screen exclusive app) makes the duplication again, retrying until Windows
//! allows it; a new size rebuilds the ring and is reported once. A lost device, or a display that
//! comes back rotated or not 8-bit BGRA, ends the thread with an error: the lane rebuilds its
//! pipeline, which falls back to Graphics Capture if the duplication cannot start.

use windows::Win32::Foundation::{E_ACCESSDENIED, POINT};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_BIND_RENDER_TARGET, D3D11_BIND_SHADER_RESOURCE, D3D11_TEXTURE2D_DESC, D3D11_USAGE_DEFAULT, ID3D11Device, ID3D11DeviceContext,
    ID3D11RenderTargetView, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_MODE_ROTATION_IDENTITY, DXGI_MODE_ROTATION_UNSPECIFIED, DXGI_SAMPLE_DESC,
};
use windows::Win32::Graphics::Dxgi::{
    DXGI_ERROR_ACCESS_LOST, DXGI_ERROR_NOT_CURRENTLY_AVAILABLE, DXGI_ERROR_SESSION_DISCONNECTED, DXGI_ERROR_UNSUPPORTED,
    DXGI_ERROR_WAIT_TIMEOUT, DXGI_OUTDUPL_FRAME_INFO, DXGI_OUTDUPL_POINTER_SHAPE_INFO, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_COLOR,
    DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MASKED_COLOR, DXGI_OUTDUPL_POINTER_SHAPE_TYPE_MONOCHROME, IDXGIDevice, IDXGIOutput, IDXGIOutput1,
    IDXGIOutput5, IDXGIOutputDuplication, IDXGIResource,
};
use windows::Win32::Graphics::Gdi::HMONITOR;
use windows::core::Interface;

use super::super::cursor::{Painter, Shape, ShapeKind, target};
use super::super::{CAPTURE_MAX_RATE, Gpu, OUTPUTS_MAX, bind, os, refresh_ns};
use super::{RING, Shared, Stamp};
use crate::clock::{self, MonoTime};
use crate::{MediaError, Size};

/// The longest `AcquireNextFrame` waits, and the pause between attempts to make the duplication
/// again: the thread sees `stop` at least this often.
pub(super) const WAIT_MS: u32 = 20;
/// The shortest interval between pictures handed on.
const MIN_INTERVAL_NS: u64 = clock::NS_PER_S / CAPTURE_MAX_RATE;

/// Why a duplication could not be made, and whether trying again later may help.
struct Failed {
    error: MediaError,
    /// The display is not one a duplication shows as Graphics Capture does (rotated, not 8-bit
    /// BGRA): only a new pipeline (which falls back) helps.
    lasting: bool,
}

impl Failed {
    fn now(error: MediaError) -> Self {
        Self { error, lasting: false }
    }

    fn lasting(what: &'static str) -> Self {
        Self { error: MediaError::Unsupported(what), lasting: true }
    }
}

/// Where the pointer is and whether it shows, and the buffer its shapes are read into.
#[derive(Default)]
struct Pointer {
    visible: bool,
    at: POINT,
    buffer: Vec<u8>,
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
    painter: Painter,
    pointer: Pointer,
    /// The next picture is the first of a new duplication: always handed on.
    fresh: bool,
    refresh_ns: Option<u64>,
    /// When the last picture handed on arrived.
    last: MonoTime,
}

impl Acquire {
    /// The duplication of `monitor` on `gpu`'s adapter, with its ring (also returned for the lane)
    /// and the display's size.
    pub fn open(gpu: &Gpu, monitor: HMONITOR) -> Result<(Self, Vec<ID3D11Texture2D>, Size), MediaError> {
        let (duplication, size) = duplicate(&gpu.device, monitor).map_err(|f| f.error)?;
        let painter = Painter::new(&gpu.device, &gpu.context)?;
        let (ring, targets) = ring(&gpu.device, size)?;
        let acquire = Self {
            device: gpu.device.clone(),
            context: gpu.context.clone(),
            monitor: monitor.0 as isize,
            duplication: Some(duplication),
            ring: ring.clone(),
            targets,
            size,
            painter,
            pointer: Pointer::default(),
            fresh: true,
            refresh_ns: refresh_ns(monitor),
            last: MonoTime(0),
        };
        Ok((acquire, ring, size))
    }

    /// Takes pictures until `shared.stop`, or until an error the duplication cannot recover from,
    /// which the lane then gets.
    pub fn run(mut self, shared: &Shared) {
        raise_thread();
        while !shared.stop.load(std::sync::atomic::Ordering::Acquire) {
            if let Err(e) = self.turn(shared) {
                shared.state().failed = Some(e);
                shared.wake();
                return;
            }
        }
    }

    fn turn(&mut self, shared: &Shared) -> Result<(), MediaError> {
        let Some(duplication) = self.duplication.clone() else { return self.reopen(shared) };
        clock::sleep_until(self.last.add_ns(MIN_INTERVAL_NS));
        let mut info = DXGI_OUTDUPL_FRAME_INFO::default();
        let mut resource = None;
        // SAFETY: both out pointers are valid places; the duplication holds no picture (each one
        // taken is released below before the next call).
        let acquired = unsafe { duplication.AcquireNextFrame(WAIT_MS, &raw mut info, &raw mut resource) };
        let result = match acquired {
            Ok(()) => {
                let copied = self.picture(shared, &duplication, &info, resource, clock::now());
                // SAFETY: balances the successful AcquireNextFrame; the picture's resource is dropped.
                let released = unsafe { duplication.ReleaseFrame() };
                copied.and(released)
            }
            Err(e) if e.code() == DXGI_ERROR_WAIT_TIMEOUT => Ok(()),
            Err(e) => Err(e),
        };
        match result {
            Ok(()) => Ok(()),
            Err(e) if e.code() == DXGI_ERROR_ACCESS_LOST => {
                self.duplication = None;
                Ok(())
            }
            Err(e) => Err(os("desktop duplication picture")(e)),
        }
    }

    /// Copies a new picture into a free slot, draws the cursor in and queues it for the lane.
    fn picture(
        &mut self,
        shared: &Shared,
        duplication: &IDXGIOutputDuplication,
        info: &DXGI_OUTDUPL_FRAME_INFO,
        resource: Option<IDXGIResource>,
        arrived: MonoTime,
    ) -> windows::core::Result<()> {
        let moved = self.pointer_update(duplication, info)?;
        let fresh = std::mem::take(&mut self.fresh);
        let Some(resource) = resource.filter(|_| info.LastPresentTime != 0 || moved || fresh) else { return Ok(()) };
        let texture: ID3D11Texture2D = resource.cast()?;
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: plain COM call; `desc` is a valid place for the description.
        unsafe { texture.GetDesc(&raw mut desc) };
        if Size::new(desc.Width, desc.Height) != self.size {
            // The mode changed under us: make the duplication again.
            return Err(DXGI_ERROR_ACCESS_LOST.into());
        }
        let Some(slot) = shared.state().free_slot() else { return Ok(()) };
        let (Some(copy), Some(view)) = (self.ring.get(slot), self.targets.get(slot)) else { return Ok(()) };
        // SAFETY: two live textures of the same size and format (8-bit BGRA, checked when the
        // duplication was made) on one device; the picture is not released yet.
        unsafe { self.context.CopyResource(copy, &texture) };
        if self.pointer.visible {
            self.painter.draw(&self.context, view, self.pointer.at);
        }
        // A pointer-only picture carries the pointer's time instead of a present time.
        let stamp = if info.LastPresentTime != 0 { info.LastPresentTime } else { info.LastMouseUpdateTime };
        let time = clock::duplication_time(clock::from_qpc(stamp), arrived, self.refresh_ns);
        shared.state().push(Stamp { slot, time, arrived });
        shared.wake();
        self.last = arrived;
        Ok(())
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
    /// lane hears of it. Waits [`WAIT_MS`] before returning when Windows does not allow it yet.
    fn reopen(&mut self, shared: &Shared) -> Result<(), MediaError> {
        let monitor = HMONITOR(self.monitor as *mut core::ffi::c_void);
        let (duplication, size) = match duplicate(&self.device, monitor) {
            Ok(made) => made,
            // SAFETY: plain COM call.
            Err(f) if f.lasting || unsafe { self.device.GetDeviceRemovedReason() }.is_err() => return Err(f.error),
            Err(_) => {
                std::thread::sleep(std::time::Duration::from_millis(u64::from(WAIT_MS)));
                return Ok(());
            }
        };
        if size != self.size {
            let (ring, targets) = ring(&self.device, size)?;
            (self.ring, self.targets, self.size) = (ring.clone(), targets, size);
            let mut state = shared.state();
            (state.ring, state.size, state.held, state.resized) = (ring, size, 0, true);
            state.generation += 1;
            state.queue.clear();
            drop(state);
            shared.wake();
        }
        self.refresh_ns = refresh_ns(monitor);
        self.duplication = Some(duplication);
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

/// The output of `device`'s adapter that shows `monitor`.
fn output(device: &ID3D11Device, monitor: HMONITOR) -> Result<IDXGIOutput, MediaError> {
    let dxgi: IDXGIDevice = device.cast().map_err(os("DXGI device"))?;
    // SAFETY: plain COM call.
    let adapter = unsafe { dxgi.GetAdapter() }.map_err(os("the capture device's adapter"))?;
    for i in 0..OUTPUTS_MAX {
        // SAFETY: plain COM call; past the last output it returns an error.
        let Ok(output) = (unsafe { adapter.EnumOutputs(i) }) else { break };
        // SAFETY: plain COM call.
        if unsafe { output.GetDesc() }.is_ok_and(|d| d.Monitor == monitor) {
            return Ok(output);
        }
    }
    Err(MediaError::Unsupported("the display is not on the capture device's adapter"))
}

/// Duplicates `monitor`'s output on `device`, as 8-bit BGRA (`DuplicateOutput1`, which converts an
/// HDR desktop, where Windows has it; else `DuplicateOutput`).
fn duplicate(device: &ID3D11Device, monitor: HMONITOR) -> Result<(IDXGIOutputDuplication, Size), Failed> {
    let output = output(device, monitor).map_err(Failed::now)?;
    let formats = [DXGI_FORMAT_B8G8R8A8_UNORM];
    // SAFETY: a live device of the output's adapter; the format list outlives the call.
    let made = output.cast::<IDXGIOutput5>().and_then(|o| unsafe { o.DuplicateOutput1(device, 0, &formats) });
    let duplication = if let Ok(d) = made {
        d
    } else {
        let output: IDXGIOutput1 = output.cast().map_err(|e| Failed::now(os("DXGI output 1.1")(e)))?;
        // SAFETY: a live device of the output's adapter.
        unsafe { output.DuplicateOutput(device) }.map_err(|e| Failed::now(refused(e)))?
    };
    // SAFETY: plain COM call.
    let desc = unsafe { duplication.GetDesc() };
    if desc.ModeDesc.Format != DXGI_FORMAT_B8G8R8A8_UNORM {
        return Err(Failed::lasting("the duplicated desktop is not 8-bit BGRA"));
    }
    if desc.Rotation != DXGI_MODE_ROTATION_IDENTITY && desc.Rotation != DXGI_MODE_ROTATION_UNSPECIFIED {
        return Err(Failed::lasting("the duplicated display is rotated"));
    }
    Ok((duplication, Size::new(desc.ModeDesc.Width, desc.ModeDesc.Height)))
}

/// `DuplicateOutput`'s refusal, the reason named where Windows documents one.
fn refused(e: windows::core::Error) -> MediaError {
    let what = match e.code() {
        E_ACCESSDENIED => "duplicate the display (access denied)",
        DXGI_ERROR_UNSUPPORTED => "duplicate the display (unsupported)",
        DXGI_ERROR_NOT_CURRENTLY_AVAILABLE => "duplicate the display (too many duplications)",
        DXGI_ERROR_SESSION_DISCONNECTED => "duplicate the display (session disconnected)",
        _ => "duplicate the display",
    };
    MediaError::Os { what, message: e.message() }
}

/// The ring: [`RING`] 8-bit BGRA textures of `size` the cursor can be drawn into and the scaler
/// read, and their render targets.
fn ring(device: &ID3D11Device, size: Size) -> Result<(Vec<ID3D11Texture2D>, Vec<ID3D11RenderTargetView>), MediaError> {
    let desc = D3D11_TEXTURE2D_DESC {
        Width: size.width,
        Height: size.height,
        MipLevels: 1,
        ArraySize: 1,
        Format: DXGI_FORMAT_B8G8R8A8_UNORM,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Usage: D3D11_USAGE_DEFAULT,
        BindFlags: bind(D3D11_BIND_RENDER_TARGET.0 | D3D11_BIND_SHADER_RESOURCE.0),
        CPUAccessFlags: 0,
        MiscFlags: 0,
    };
    let (mut ring, mut targets) = (Vec::with_capacity(RING), Vec::with_capacity(RING));
    for _ in 0..RING {
        let mut texture = None;
        // SAFETY: `desc` is a valid description and `texture` a valid place for the result.
        unsafe { device.CreateTexture2D(&raw const desc, None, Some(&raw mut texture)) }.map_err(os("capture copy texture"))?;
        let texture = texture.ok_or(MediaError::Unsupported("no capture copy texture"))?;
        targets.push(target(device, &texture)?);
        ring.push(texture);
    }
    Ok((ring, targets))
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
