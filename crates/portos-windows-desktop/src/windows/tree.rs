//! Ends a process and everything it started. `taskkill /T` lists the tree
//! first and ends it after, so it misses a process started in between, and
//! it finds nothing once the first process is gone. Here a process is ended
//! before what it started is looked for: it can start nothing more, and
//! nothing is missed.

use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
use std::time::{Duration, Instant};

use windows_sys::Win32::Foundation::{FILETIME, WAIT_OBJECT_0};
use windows_sys::Win32::System::Threading::{
    GetProcessTimes, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, PROCESS_TERMINATE, TerminateProcess,
    WaitForSingleObject,
};

use super::parents;

/// Ends process `root`, then what it started, what that started, and so on,
/// waiting up to `within` in all for them to exit; whether all of them have.
///
/// `root` may have exited already, but the caller must still hold a handle
/// to it (a child not yet reaped), so that its id names no other process. A
/// process whose parent's id was reused is told apart by its start time and
/// left alone.
#[must_use]
pub fn end_tree(root: u32, within: Duration) -> bool {
    let deadline = Instant::now() + within;
    let Some(first) = Process::open(root) else {
        return false;
    };
    let mut all = first.end(deadline);
    // Each stays open until the end, so its id is not reused meanwhile.
    let mut ended = vec![first];
    let mut i = 0;
    while i < ended.len() {
        let (parent, parent_started) = (ended[i].pid, ended[i].started);
        for (pid, _) in parents().into_iter().filter(|&(pid, of)| of == parent && pid != parent) {
            // One that cannot be opened has exited since, or is not this user's.
            let Some(process) = Process::open(pid) else { continue };
            if process.started < parent_started || ended.iter().any(|p| p.pid == pid) {
                continue;
            }
            all &= process.end(deadline);
            ended.push(process);
        }
        i += 1;
    }
    all
}

struct Process {
    pid: u32,
    handle: OwnedHandle,
    /// When it started, in the system's 100 ns units.
    started: u64,
}

impl Process {
    fn open(pid: u32) -> Option<Process> {
        let access = PROCESS_TERMINATE | PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION;
        // SAFETY: no pointers; a failure returns null, checked below.
        let raw = unsafe { OpenProcess(access, 0, pid) };
        if raw.is_null() {
            return None;
        }
        // SAFETY: OpenProcess succeeded, so `raw` is an open handle nothing else owns or closes.
        let handle = unsafe { OwnedHandle::from_raw_handle(raw) };
        let [mut created, mut exited, mut kernel, mut user] = [FILETIME::default(); 4];
        // SAFETY: the handle is open; all four are valid places.
        let known =
            unsafe { GetProcessTimes(handle.as_raw_handle(), &raw mut created, &raw mut exited, &raw mut kernel, &raw mut user) } != 0;
        let started = (u64::from(created.dwHighDateTime) << 32) | u64::from(created.dwLowDateTime);
        known.then_some(Process { pid, handle, started })
    }

    /// Ends it, and waits until it has exited or `deadline` passes; whether it has.
    fn end(&self, deadline: Instant) -> bool {
        // SAFETY: the handle is open. It fails for a process that has already exited, which the
        // wait then sees.
        let _ = unsafe { TerminateProcess(self.handle.as_raw_handle(), 1) };
        let left = u32::try_from(deadline.saturating_duration_since(Instant::now()).as_millis()).unwrap_or(u32::MAX - 1);
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(self.handle.as_raw_handle(), left) == WAIT_OBJECT_0 }
    }
}

#[cfg(test)]
mod tests {
    #![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

    use std::os::windows::process::CommandExt as _;
    use std::process::{Child, Command, Stdio};

    use super::super::{descendants, process_exe};
    use super::*;

    const WITHIN: Duration = Duration::from_secs(20);

    /// `cmd` waiting for a `ping` it started. Both are ended on drop: neither outlives a test.
    struct Tree {
        cmd: Child,
        ping: Option<Process>,
    }

    impl Drop for Tree {
        fn drop(&mut self) {
            if let Some(ping) = &self.ping {
                ping.end(Instant::now() + WITHIN);
            }
            let _ = self.cmd.kill();
            let _ = self.cmd.wait();
        }
    }

    impl Tree {
        /// Once the `ping` runs.
        fn start() -> Tree {
            const CREATE_NO_WINDOW: u32 = 0x0800_0000;
            let cmd = Command::new("cmd.exe")
                .args(["/d", "/c", "ping -n 60 127.0.0.1 >nul & rem"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .creation_flags(CREATE_NO_WINDOW)
                .spawn()
                .unwrap();
            let mut tree = Tree { cmd, ping: None };
            let deadline = Instant::now() + WITHIN;
            while tree.ping.is_none() {
                assert!(Instant::now() < deadline, "ping did not start");
                std::thread::sleep(Duration::from_millis(20)); // a poll interval inside a deadline loop
                // Its console host may be one of them.
                let is_ping = |pid: &u32| process_exe(*pid).is_some_and(|exe| exe.to_string_lossy().to_lowercase().ends_with("ping.exe"));
                tree.ping = descendants(tree.cmd.id()).into_iter().find(is_ping).and_then(Process::open);
            }
            tree
        }

        fn ping_exited(&self) -> bool {
            exited(self.ping.as_ref().unwrap())
        }
    }

    fn exited(process: &Process) -> bool {
        // SAFETY: the handle is open.
        unsafe { WaitForSingleObject(process.handle.as_raw_handle(), 0) == WAIT_OBJECT_0 }
    }

    #[test]
    fn a_process_and_what_it_started_are_ended() {
        let mut tree = Tree::start();
        assert!(!tree.ping_exited());
        assert!(end_tree(tree.cmd.id(), WITHIN));
        assert!(tree.ping_exited());
        assert!(tree.cmd.try_wait().unwrap().is_some());
    }

    /// `taskkill /T` finds nothing then.
    #[test]
    fn what_a_process_started_is_ended_when_it_has_already_exited() {
        let tree = Tree::start();
        assert!(Process::open(tree.cmd.id()).unwrap().end(Instant::now() + WITHIN));
        assert!(!tree.ping_exited(), "it outlives its parent");
        assert!(end_tree(tree.cmd.id(), WITHIN));
        assert!(tree.ping_exited());
    }
}
