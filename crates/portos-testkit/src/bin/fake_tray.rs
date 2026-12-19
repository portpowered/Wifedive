//! `portos-fake-tray`: a stand-in for `portos-tray`, for the droid's tests
//! of its window menu. A test copies it beside `portos` as `portos-tray`.
//! It works in `PORTOS_HOME` (the droid sets it) and exits at once:
//!
//! - every run appends its arguments, space-separated, as a line to
//!   `fake-tray.log`;
//! - `--status` prints `{"running", "startAtSignIn"}`: running while
//!   `fake-tray-running` exists, starting at sign-in while
//!   `fake-tray-sign-in` exists;
//! - `--start-at-sign-in on|off` creates or removes `fake-tray-sign-in`;
//! - `--choose-agent`, `--settings` and `--setup` succeed, or fail with a
//!   message on stderr while `fake-tray-fail` exists.

use std::io::Write as _;
use std::path::PathBuf;
use std::process::ExitCode;

fn main() -> ExitCode {
    let Some(home) = std::env::var_os("PORTOS_HOME").map(PathBuf::from) else {
        eprintln!("portos-fake-tray: no PORTOS_HOME");
        return ExitCode::from(2);
    };
    let args: Vec<String> = std::env::args().skip(1).collect();
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("fake-tray.log")) {
        // One write, so that lines from runs at the same moment never interleave.
        let _ = log.write_all(format!("{}\n", args.join(" ")).as_bytes());
    }
    let sign_in = home.join("fake-tray-sign-in");
    match args.iter().map(String::as_str).collect::<Vec<_>>().as_slice() {
        ["--status"] => {
            let running = home.join("fake-tray-running").exists();
            println!("{}", serde_json::json!({"running": running, "startAtSignIn": sign_in.exists()}));
            ExitCode::SUCCESS
        }
        ["--start-at-sign-in", "on"] => match std::fs::write(&sign_in, b"") {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("cannot change start at sign-in: {e}");
                ExitCode::FAILURE
            }
        },
        ["--start-at-sign-in", "off"] => {
            let _ = std::fs::remove_file(&sign_in);
            ExitCode::SUCCESS
        }
        ["--choose-agent" | "--settings" | "--screen" | "--setup"] if home.join("fake-tray-fail").exists() => {
            eprintln!("the running tray did not answer");
            ExitCode::FAILURE
        }
        ["--choose-agent" | "--settings" | "--screen" | "--setup"] => ExitCode::SUCCESS,
        _ => {
            eprintln!("portos-fake-tray: unexpected arguments {args:?}");
            ExitCode::from(2)
        }
    }
}
