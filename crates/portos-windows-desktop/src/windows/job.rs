//! A job object that ends the processes put in it when its last handle
//! closes: when it is dropped, and also when the process holding it ends
//! however it ends (killed outright included), since Windows closes a dead
//! process's handles. The agent worker puts the `portos` commands it runs
//! for a wifedive call in one, so none outlives it.

use std::io;
use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle, RawHandle};
use std::ptr;

use windows_sys::Win32::System::JobObjects::{
    AssignProcessToJobObject, CreateJobObjectW, JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE, JOBOBJECT_EXTENDED_LIMIT_INFORMATION,
    JobObjectExtendedLimitInformation, SetInformationJobObject,
};

/// Processes that end when this is dropped, or when this process ends.
#[derive(Debug)]
pub struct ChildJob(OwnedHandle);

impl ChildJob {
    /// A new, empty job whose processes are killed when it closes.
    pub fn new() -> io::Result<ChildJob> {
        // SAFETY: no security attributes and no name (both may be null); the result is checked.
        let raw = unsafe { CreateJobObjectW(ptr::null(), ptr::null()) };
        if raw.is_null() {
            return Err(io::Error::last_os_error());
        }
        // SAFETY: `raw` is a fresh job handle this function owns; it is closed exactly once, by the
        // `OwnedHandle`.
        let job = ChildJob(unsafe { OwnedHandle::from_raw_handle(raw) });
        let mut limits = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        limits.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        let size = u32::try_from(size_of::<JOBOBJECT_EXTENDED_LIMIT_INFORMATION>()).unwrap_or(u32::MAX);
        // SAFETY: the job handle is open; `limits` is a valid extended limit record of `size` bytes
        // that outlives the call.
        let set =
            unsafe { SetInformationJobObject(job.0.as_raw_handle(), JobObjectExtendedLimitInformation, (&raw const limits).cast(), size) };
        if set == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(job)
    }

    /// Puts the process `process` (its handle, such as a child's from
    /// `Child::raw_handle`, with the access a child's handle has) in the
    /// job. What it starts from now on is in the job too.
    ///
    /// A child is put in the job just after it is spawned, not suspended: it
    /// is outside the job for that moment. That is safe for the commands this
    /// is for, which start no process of their own; were the holder killed in
    /// that moment, that one child alone would outlive it.
    // The handle is only passed to the kernel, which checks it: a closed or
    // wrong one fails the call (an error, never memory unsafety).
    #[allow(clippy::not_unsafe_ptr_arg_deref)]
    pub fn adopt(&self, process: RawHandle) -> io::Result<()> {
        // SAFETY: the job handle is open; the kernel validates `process`.
        let assigned = unsafe { AssignProcessToJobObject(self.0.as_raw_handle(), process) };
        if assigned == 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::os::windows::process::CommandExt as _;
    use std::process::{Command, Stdio};
    use std::time::{Duration, Instant};

    use super::*;

    /// A process put in the job ends when the job is dropped.
    #[test]
    fn a_process_in_the_job_ends_with_it() {
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        let job = ChildJob::new().unwrap();
        let ping = std::env::var_os("SystemRoot")
            .map_or_else(|| "ping.exe".into(), |r| std::path::Path::new(&r).join("System32").join("ping.exe"));
        let mut child = Command::new(ping)
            .args(["-n", "120", "127.0.0.1"])
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .creation_flags(CREATE_NO_WINDOW)
            .spawn()
            .unwrap();
        job.adopt(child.as_raw_handle()).unwrap();
        assert!(child.try_wait().unwrap().is_none(), "it runs while the job is open");
        drop(job);
        let deadline = Instant::now() + Duration::from_secs(10);
        while child.try_wait().unwrap().is_none() {
            if Instant::now() > deadline {
                let _ = child.kill();
                let _ = child.wait();
                panic!("the process outlived its job");
            }
            std::thread::sleep(Duration::from_millis(20));
        }
    }

    /// A handle that is not a process is refused, as an I/O error.
    #[test]
    fn a_handle_that_is_no_process_is_refused() {
        let job = ChildJob::new().unwrap();
        let other = ChildJob::new().unwrap();
        assert!(job.adopt(other.0.as_raw_handle()).is_err());
    }
}
