//! Media Foundation and COM start-up, and the Direct3D device manager encoders share.

use windows::Win32::Media::MediaFoundation::{
    IMFDXGIDeviceManager, MF_VERSION, MFCreateDXGIDeviceManager, MFSTARTUP_NOSOCKET, MFShutdown, MFStartup,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoIncrementMTAUsage, CoInitializeEx, CoUninitialize};

use crate::MediaError;
use crate::capture::{Gpu, os};

/// Media Foundation started on this thread (COM multithreaded apartment);
/// shut down on drop.
///
/// The process's multithreaded apartment is also held open for good, once:
/// capture, Media Foundation and the GPU driver finish work on their own
/// threads after the objects are released, and if the thread that ran the
/// pipeline exits and takes the apartment down meanwhile, the next pipeline
/// crashes (seen live: an access violation in the next device creation in
/// about one run in three, on a fresh thread per pipeline).
pub(crate) struct MfRuntime {
    com: bool,
}

static MTA: std::sync::OnceLock<()> = std::sync::OnceLock::new();

impl MfRuntime {
    pub fn start() -> Result<Self, MediaError> {
        MTA.get_or_init(|| {
            // SAFETY: plain call; the usage cookie is kept (never released) on purpose.
            let _ = unsafe { CoIncrementMTAUsage() };
        });
        // SAFETY: initializes COM on this thread; a thread already in an
        // apartment keeps it (and is not uninitialized by us).
        let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.is_ok();
        // SAFETY: plain call; balanced by MFShutdown in Drop.
        if let Err(e) = unsafe { MFStartup(MF_VERSION, MFSTARTUP_NOSOCKET) } {
            if com {
                // SAFETY: balances the CoInitializeEx above on this thread.
                unsafe { CoUninitialize() };
            }
            return Err(os("Media Foundation startup")(e));
        }
        Ok(Self { com })
    }
}

impl Drop for MfRuntime {
    fn drop(&mut self) {
        // SAFETY: balances the MFStartup in `start`.
        let _ = unsafe { MFShutdown() };
        if self.com {
            // SAFETY: balances the CoInitializeEx in `start`; the pipeline
            // drops on the thread that made it (it is not `Send`).
            unsafe { CoUninitialize() };
        }
    }
}

/// Shares the Direct3D device with hardware encoders.
pub(crate) fn device_manager(gpu: &Gpu) -> Result<IMFDXGIDeviceManager, MediaError> {
    let mut token = 0u32;
    let mut manager = None;
    // SAFETY: both out pointers are valid places for the results.
    unsafe { MFCreateDXGIDeviceManager(&raw mut token, &raw mut manager) }.map_err(os("DXGI device manager"))?;
    let manager: IMFDXGIDeviceManager = manager.ok_or(MediaError::Unsupported("no DXGI device manager"))?;
    // SAFETY: plain COM call with a live device and the token just returned.
    unsafe { manager.ResetDevice(&gpu.device, token) }.map_err(os("DXGI device manager"))?;
    Ok(manager)
}
