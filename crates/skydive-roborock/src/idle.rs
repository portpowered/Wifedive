//! `skydive-roborock idle`: the entrypoint of an attended container (AZ-2), which `join` starts runs
//! in with `docker exec`.
//!
//! `docker stop` signals the container's first process only. With `sleep` there, the runs `join`
//! started were killed without a word when Docker gave up waiting: the robot was not halted, remote
//! control was left to time out and the session's run log lost the run. `idle` passes the stop on
//! instead: on `SIGTERM` or `SIGINT` it sends `SIGTERM` to every other process in the container,
//! which each run takes as Ctrl-C (robot halted, remote control off, session saved), waits for them
//! to end, and exits 0. Give `docker stop` time for that (`--stop-timeout 30` on `docker run`).
//!
//! It passes the stop on only as the container's first process (PID 1 of its own PID namespace),
//! never on a host, where "every other process" would be the user's.

use std::time::Duration;

use crate::exit::Failure;

/// How long `idle` waits for the runs to end after passing the stop on. `docker stop` kills
/// whatever is left after its own timeout anyway.
pub const RUNS_GRACE: Duration = Duration::from_secs(60);

/// Waits for `SIGTERM` or `SIGINT`, passes it on to the runs in the container and waits for them
/// (see the module's notes). `say` tells each step.
///
/// # Errors
/// The signals cannot be watched.
#[cfg(target_os = "linux")]
pub fn run(say: &dyn Fn(&str)) -> Result<(), Failure> {
    use rustix::process::{Pid, Signal, getpid, kill_process_group, test_kill_process_group};
    use tokio::signal::unix::{SignalKind, signal};

    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()
        .map_err(|e| Failure::other("IDLE_FAILED", format!("idle: no runtime: {e}")))?;
    let first = getpid() == Pid::INIT;
    rt.block_on(async {
        let watch = |kind: SignalKind| signal(kind).map_err(|e| Failure::other("IDLE_FAILED", format!("idle: cannot watch signals: {e}")));
        let (mut term, mut int) = (watch(SignalKind::terminate())?, watch(SignalKind::interrupt())?);
        say(if first {
            "idle: waiting for join; docker stop passes its stop to the runs here"
        } else {
            "idle: waiting (not the container's first process: a stop ends idle alone)"
        });
        let mut reap = tokio::time::interval(Duration::from_secs(1));
        loop {
            tokio::select! {
                _ = term.recv() => break,
                _ = int.recv() => break,
                _ = reap.tick() => reap_children(),
            }
        }
        Ok::<(), Failure>(())
    })?;
    if !first {
        say("idle: stopped");
        return Ok(());
    }
    // kill(-1): every process this one may signal except itself, here the container's runs.
    if kill_process_group(Pid::INIT, Signal::TERM).is_err() {
        say("idle: stopped; no run was going");
        return Ok(());
    }
    say("idle: stopping: passed the stop to the runs here, waiting for them to end");
    let deadline = std::time::Instant::now() + RUNS_GRACE;
    loop {
        reap_children();
        if test_kill_process_group(Pid::INIT).is_err() {
            say("idle: stopped; every run ended");
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            say(&format!("idle: stopped; a run was still going after {} s", RUNS_GRACE.as_secs()));
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(100)); // a poll interval inside a deadline loop
    }
}

/// Collects any process that ended under `idle` (orphans come to the first process).
#[cfg(target_os = "linux")]
fn reap_children() {
    use rustix::process::{WaitOptions, waitpid};
    while let Ok(Some(_)) = waitpid(None, WaitOptions::NOHANG) {}
}

/// `idle` is for a Linux container.
///
/// # Errors
/// Always: a usage error.
#[cfg(not(target_os = "linux"))]
pub fn run(_say: &dyn Fn(&str)) -> Result<(), Failure> {
    Err(Failure::usage("idle is the entrypoint of a Linux container (docker run ... skydive-roborock:<tag> idle)"))
}
