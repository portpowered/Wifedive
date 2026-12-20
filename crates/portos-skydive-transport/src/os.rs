//! The `skydive-rtc` thread's scheduling. It sends every datagram of the call (video, audio, the
//! data channel's acks and results) and spends almost all its time waiting, so running it above
//! normal priority costs the rest of the machine little; at normal priority a busy machine (the
//! encoder, the recorder, a build) can hold it off the CPU, and a recorded call showed it silent
//! for 0.9 s. Windows may also run a windowless process's threads under `EcoQoS` (efficiency cores,
//! lower clocks): this thread opts out.
//!
//! Best effort: a failure leaves the thread as it was and is logged once per process.

#![allow(unsafe_code)] // two Win32 calls on the calling thread's pseudo-handle

/// Raises the calling thread to `THREAD_PRIORITY_ABOVE_NORMAL` and opts it out of power
/// throttling. Nothing on other systems.
#[cfg(windows)]
pub(crate) fn favour_this_thread() {
    use std::sync::atomic::{AtomicBool, Ordering};

    use windows_sys::Win32::System::Threading::{
        GetCurrentThread, SetThreadInformation, SetThreadPriority, THREAD_POWER_THROTTLING_CURRENT_VERSION,
        THREAD_POWER_THROTTLING_EXECUTION_SPEED, THREAD_POWER_THROTTLING_STATE, THREAD_PRIORITY_ABOVE_NORMAL, ThreadPowerThrottling,
    };

    static LOGGED: AtomicBool = AtomicBool::new(false);

    // SAFETY: no arguments; the pseudo-handle of this thread, which needs no closing.
    let this = unsafe { GetCurrentThread() };
    // SAFETY: `this` is a live thread handle; a failure leaves the priority as it was.
    let priority = unsafe { SetThreadPriority(this, THREAD_PRIORITY_ABOVE_NORMAL) } != 0;
    // Control the execution-speed policy and turn it off (StateMask 0): never throttle this thread.
    let state = THREAD_POWER_THROTTLING_STATE {
        Version: THREAD_POWER_THROTTLING_CURRENT_VERSION,
        ControlMask: THREAD_POWER_THROTTLING_EXECUTION_SPEED,
        StateMask: 0,
    };
    let size = u32::try_from(std::mem::size_of::<THREAD_POWER_THROTTLING_STATE>()).unwrap_or(u32::MAX);
    // SAFETY: `state` is a live THREAD_POWER_THROTTLING_STATE of `size` bytes, read only during the call.
    let throttling = unsafe { SetThreadInformation(this, ThreadPowerThrottling, (&raw const state).cast(), size) } != 0;
    if (priority && throttling) || LOGGED.swap(true, Ordering::Relaxed) {
        return;
    }
    let error = std::io::Error::last_os_error();
    tracing::warn!(priority, throttling, %error, "skydive transport: the rtc thread keeps its normal scheduling");
}

#[cfg(not(windows))]
pub(crate) fn favour_this_thread() {}
