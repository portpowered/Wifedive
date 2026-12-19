//! `portos-fake-portos --home <HOME> [--no-ephemeral] [--json] <COMMAND>…`:
//! a stand-in for `portos`, for the droid's wifedive call link tests. A
//! test sets it as the droid's `portos_path`. It works in `HOME`:
//!
//! - every run appends a line to `fake-portos.log`: `{"args": [...], "body":
//!   ...}`, its arguments after `--home <HOME>`, and with `--body-file -`
//!   the JSON body it read on standard input (else `null`);
//! - `devices control <TARGET> <CAPABILITY> <MESSAGE> [--body-file -] …`
//!   prints a dispatch result, as `portos --json devices control` does,
//!   whose response body is `fake-portos-<MESSAGE>.json` when that exists,
//!   else `{"callState": "idle"}`. While `fake-portos-fail` exists it fails
//!   instead: its first word is the exit code, then an optional
//!   `[REASON]` (or `[REASON/STATUS]`), the rest the message, which goes to
//!   stderr as `error: <message>`; with `PORTOS_ERROR_FORMAT=json` a line of
//!   JSON follows with the reason, as `portos` writes it. While `fake-portos-hang` exists
//!   it never answers (it exits after two minutes);
//! - `events …` writes its process ID as a line to `fake-portos-events.pid`,
//!   then prints each line of `fake-portos-events.jsonl` (those already
//!   there, then each one appended) until it is killed, or for two minutes:
//!   long enough for a test to see one left behind, short enough that one a
//!   failing test leaks does not hold up the run for long.

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::{Duration, Instant};

/// How long a run that does not end by itself lasts.
const LIFETIME: Duration = Duration::from_mins(2);

fn main() -> ExitCode {
    let all: Vec<String> = std::env::args().skip(1).collect();
    let Some(at) = all.iter().position(|a| a == "--home") else {
        eprintln!("error: portos-fake-portos: no --home");
        return ExitCode::from(2);
    };
    let Some(home) = all.get(at + 1).map(PathBuf::from) else {
        eprintln!("error: portos-fake-portos: --home needs a folder");
        return ExitCode::from(2);
    };
    let args: Vec<&str> = all.iter().enumerate().filter(|(i, _)| *i != at && *i != at + 1).map(|(_, a)| a.as_str()).collect();
    let _ = std::fs::create_dir_all(&home);
    let body = args
        .windows(2)
        .any(|w| w == ["--body-file", "-"])
        .then(|| serde_json::from_str::<serde_json::Value>(&std::io::read_to_string(std::io::stdin()).unwrap_or_default()).ok())
        .flatten();
    if let Ok(mut log) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("fake-portos.log")) {
        // One write per line: the `events` run and a command run can log at the same moment, and
        // `writeln!` of a JSON value is many writes, which could interleave into a broken line.
        let _ = log.write_all(format!("{}\n", serde_json::json!({"args": args, "body": body})).as_bytes());
    }
    let command: Vec<&str> = args.iter().copied().filter(|a| !matches!(*a, "--no-ephemeral" | "--json")).collect();
    match command.as_slice() {
        ["devices", "control", _target, _capability, message, ..] => control(&home, message),
        ["events", ..] => events(&home),
        _ => {
            eprintln!("error: portos-fake-portos: unexpected command {command:?}");
            ExitCode::from(2)
        }
    }
}

fn control(home: &Path, message: &str) -> ExitCode {
    if home.join("fake-portos-hang").exists() {
        std::thread::sleep(LIFETIME);
        return ExitCode::FAILURE;
    }
    if let Ok(fail) = std::fs::read_to_string(home.join("fake-portos-fail")) {
        let (code, said) = fail.trim().split_once(' ').unwrap_or((fail.trim(), "failed"));
        let code = code.parse::<u8>().unwrap_or(1);
        let (typed, said) = match said.strip_prefix('[').and_then(|s| s.split_once("] ")) {
            Some((typed, said)) => (Some(typed), said),
            None => (None, said),
        };
        eprintln!("error: {said}");
        if std::env::var("PORTOS_ERROR_FORMAT").is_ok_and(|v| v == "json") {
            let mut error = serde_json::json!({"message": said});
            if let Some(typed) = typed {
                let (reason, status) = typed.split_once('/').map_or((typed, None), |(r, s)| (r, s.parse::<u64>().ok()));
                error["reason"] = reason.into();
                if let Some(status) = status {
                    error["status"] = status.into();
                }
            }
            eprintln!("{}", serde_json::json!({"error": error, "exit": code}));
        }
        return ExitCode::from(code);
    }
    let body = std::fs::read_to_string(home.join(format!("fake-portos-{message}.json")))
        .ok()
        .and_then(|s| serde_json::from_str::<serde_json::Value>(&s).ok())
        .unwrap_or_else(|| serde_json::json!({"callState": "idle"}));
    let header = serde_json::json!({"namespace": "capability/wifedive", "name": format!("{message}-response"), "version": "1.0"});
    println!("{}", serde_json::json!({"outcome": "completed", "response": {"header": header, "body": body}}));
    ExitCode::SUCCESS
}

fn events(home: &Path) -> ExitCode {
    if let Ok(mut pids) = std::fs::OpenOptions::new().create(true).append(true).open(home.join("fake-portos-events.pid")) {
        let _ = pids.write_all(format!("{}\n", std::process::id()).as_bytes());
    }
    let source = home.join("fake-portos-events.jsonl");
    let mut printed = 0;
    let until = Instant::now() + LIFETIME;
    let mut out = std::io::stdout();
    while Instant::now() < until {
        let text = std::fs::read_to_string(&source).unwrap_or_default();
        // Whole lines only: a test appends each with one write.
        let whole = text.rfind('\n').map_or(0, |end| end + 1);
        if whole > printed {
            if out.write_all(&text.as_bytes()[printed..whole]).and_then(|()| out.flush()).is_err() {
                return ExitCode::FAILURE;
            }
            printed = whole;
        }
        std::thread::sleep(Duration::from_millis(20));
    }
    ExitCode::SUCCESS
}
