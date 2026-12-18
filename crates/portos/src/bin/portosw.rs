//! `portosw`: runs the `portos` beside it with the same arguments and no
//! console window, writing its output to a log file unless the daemon
//! owns that file. The Windows logon
//! task from `portos service install` starts the daemon through it, since
//! a console program started at logon would open a window
//! (architecture plan §11a).
//!
//! ```text
//! portosw --log <file> <portos arguments>...
//! ```
//!
//! It waits for `portos` and exits with its exit code, so Task Scheduler
//! restarts the daemon only after a failure. Built for the Windows
//! subsystem there; elsewhere it is an ordinary wrapper.
#![cfg_attr(windows, windows_subsystem = "windows")]

use std::ffi::OsString;
use std::fs::OpenOptions;
use std::process::{Command, ExitCode, Stdio};

fn main() -> ExitCode {
    let mut args = std::env::args_os().skip(1);
    let log = match (args.next(), args.next()) {
        (Some(flag), Some(path)) if flag == "--log" => path,
        _ => return ExitCode::from(2),
    };
    let rest: Vec<OsString> = args.collect();
    match run(&log, &rest) {
        Ok(code) => ExitCode::from(code),
        Err(()) => ExitCode::FAILURE,
    }
}

fn run(log: &OsString, args: &[OsString]) -> Result<u8, ()> {
    let portos = std::env::current_exe().map_err(|_| ())?.with_file_name(format!("portos{}", std::env::consts::EXE_SUFFIX));
    let mut command = Command::new(portos);
    let (out, err) = streams(std::path::Path::new(log), args)?;
    command.args(args).stdin(Stdio::null()).stdout(out).stderr(err);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt as _;
        /// `CREATE_NO_WINDOW`: no console for the child either.
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NO_WINDOW);
    }
    let status = command.status().map_err(|_| ())?;
    Ok(status.code().and_then(|c| u8::try_from(c).ok()).unwrap_or(1))
}

fn streams(path: &std::path::Path, args: &[OsString]) -> Result<(Stdio, Stdio), ()> {
    // This is the command line used by both the tray and existing Windows logon tasks.
    // The daemon owns this file, including rotation. Its stderr must not point back to it.
    if let [mode, flag, home] = args
        && mode == "daemon"
        && flag == "--home"
        && path == std::path::Path::new(home).join("logs").join("daemon.log")
    {
        return Ok((Stdio::null(), Stdio::null()));
    }
    if let Some(dir) = path.parent() {
        let _ = std::fs::create_dir_all(dir);
    }
    let out = OpenOptions::new().create(true).append(true).open(path).map_err(|_| ())?;
    let err = out.try_clone().map_err(|_| ())?;
    Ok((out.into(), err.into()))
}
