//! The setup worker's CLI: one child at a time, cancelled and reaped on quit.

use std::io;
use std::process::{Command, ExitStatus, Stdio};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use tokio::io::{AsyncRead, AsyncReadExt as _};
use tokio_util::sync::CancellationToken;

use super::{Cli, Output, Portos, Problem};

const CLI_WAIT: Duration = Duration::from_secs(30);
pub const EXIT_OUTCOME_UNKNOWN: i32 = 6;
pub(crate) const SHUTDOWN_WAIT: Duration = Duration::from_secs(2);

/// The deadline and cleanup result shared by the tray and its setup CLI.
#[derive(Clone, Default)]
pub struct SetupStop(Arc<Shutdown>);

#[derive(Default)]
struct Shutdown {
    deadline: OnceLock<Instant>,
    cancelled: CancellationToken,
    failure: OnceLock<Problem>,
}

impl SetupStop {
    pub(crate) fn cancel(&self) -> Instant {
        let deadline = *self.0.deadline.get_or_init(|| Instant::now() + SHUTDOWN_WAIT);
        self.0.cancelled.cancel();
        deadline
    }

    pub(crate) fn is_cancelled(&self) -> bool {
        self.0.cancelled.is_cancelled()
    }

    pub(crate) fn fail(&self, message: &str) {
        let _ = self.0.failure.set(setup_outcome_unknown(message));
    }

    pub(crate) fn result(&self) -> Result<(), Problem> {
        self.0.failure.get().cloned().map_or(Ok(()), Err)
    }

    async fn deadline(&self) -> Instant {
        self.0.cancelled.cancelled().await;
        // Cancellation is always published after the deadline.
        self.0.deadline.get().copied().unwrap_or_else(Instant::now)
    }
}

pub(crate) fn setup_outcome_unknown(message: impl Into<String>) -> Problem {
    Problem::new("OUTCOME_UNKNOWN", "WIFEDIVE_SETUP_OUTCOME_UNKNOWN", message)
}

pub struct BoundedCli {
    cli: Cli,
    runtime: tokio::runtime::Runtime,
    stop: SetupStop,
}

impl BoundedCli {
    /// # Errors
    /// The subprocess runtime could not be created.
    pub fn new(cli: Cli, stop: SetupStop) -> io::Result<Self> {
        let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build()?;
        Ok(Self { cli, runtime, stop })
    }
}

impl Portos for BoundedCli {
    fn run(&self, args: &[&str]) -> io::Result<Output> {
        let mut command = self.cli.command(args);
        command.arg("--no-ephemeral").args(args);
        self.runtime.block_on(run(command, &self.stop))
    }

    fn start_daemon(&self) -> io::Result<()> {
        self.cli.start_daemon()
    }
}

pub(crate) async fn run(command: Command, stop: &SetupStop) -> io::Result<Output> {
    if stop.is_cancelled() {
        return Err(io::Error::from(io::ErrorKind::Interrupted));
    }
    if stop.result().is_err() {
        return Ok(Output { code: EXIT_OUTCOME_UNKNOWN, ..Output::default() });
    }
    let mut child = spawn(command)?;
    let (stdout, stderr) = (child.stdout.take(), child.stderr.take());
    Ok(run_child(&mut child, stdout, stderr, stop).await)
}

pub(crate) fn spawn(command: Command) -> io::Result<tokio::process::Child> {
    tokio::process::Command::from(command).stdin(Stdio::null()).stdout(Stdio::piped()).stderr(Stdio::piped()).kill_on_drop(true).spawn()
}

pub(crate) trait SetupChild {
    fn start_kill(&mut self) -> io::Result<()>;
    async fn wait(&mut self) -> io::Result<ExitStatus>;
}

impl SetupChild for tokio::process::Child {
    fn start_kill(&mut self) -> io::Result<()> {
        self.start_kill()
    }

    async fn wait(&mut self) -> io::Result<ExitStatus> {
        self.wait().await
    }
}

pub(crate) async fn run_child(
    child: &mut impl SetupChild,
    stdout: Option<impl AsyncRead + Unpin>,
    stderr: Option<impl AsyncRead + Unpin>,
    stop: &SetupStop,
) -> Output {
    let completed = tokio::select! {
        biased;
        _ = stop.deadline() => None,
        result = tokio::time::timeout(CLI_WAIT, async { tokio::try_join!(child.wait(), read(stdout), read(stderr)) }) => {
            result.ok().and_then(Result::ok)
        }
    };
    if let Some((status, stdout, stderr)) = completed {
        return Output { code: status.code().unwrap_or(EXIT_OUTCOME_UNKNOWN), stdout, stderr };
    }
    // The command may have reached the worker. Preserve its unknown outcome and pass any
    // cleanup failure separately to the tray, even if no page is left to take the answer.
    let kill = child.start_kill();
    if let Err(message) = reap(kill, child.wait(), stop).await {
        stop.fail(message);
    }
    Output { code: EXIT_OUTCOME_UNKNOWN, ..Output::default() }
}

async fn reap(kill: io::Result<()>, wait: impl Future<Output = io::Result<ExitStatus>>, stop: &SetupStop) -> Result<(), &'static str> {
    kill.map_err(|_| "Could not terminate the Wifedive setup command.")?;
    let cleanup_by = Instant::now() + SHUTDOWN_WAIT;
    tokio::pin!(wait);
    let (result, deadline) = tokio::select! {
        biased;
        quit_by = stop.deadline() => {
            let deadline = cleanup_by.min(quit_by);
            (tokio::time::timeout_at(deadline.into(), &mut wait).await, deadline)
        }
        result = tokio::time::timeout_at(cleanup_by.into(), &mut wait) => (result, cleanup_by),
    };
    match result {
        Ok(Ok(_)) if Instant::now() < deadline => Ok(()),
        Ok(Err(_)) => Err("Could not wait for the Wifedive setup command to exit."),
        _ => Err("The Wifedive setup command did not exit within the cleanup deadline."),
    }
}

async fn read(pipe: Option<impl AsyncRead + Unpin>) -> io::Result<String> {
    let mut bytes = Vec::new();
    if let Some(mut pipe) = pipe {
        pipe.read_to_end(&mut bytes).await?;
    }
    Ok(String::from_utf8_lossy(&bytes).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    struct LateExit(Instant);

    impl SetupChild for LateExit {
        fn start_kill(&mut self) -> io::Result<()> {
            Ok(())
        }

        async fn wait(&mut self) -> io::Result<ExitStatus> {
            tokio::time::sleep_until(self.0.into()).await;
            Ok(ExitStatus::default())
        }
    }

    #[tokio::test]
    async fn cleanup_refuses_exit_after_the_existing_quit_deadline() {
        let stop = SetupStop::default();
        let quit_by = Instant::now() + Duration::from_millis(50);
        stop.0.deadline.set(quit_by).unwrap();
        stop.cancel();
        // A restarted two-second timer would see a successful exit.
        let mut child = LateExit(quit_by + Duration::from_millis(50));
        let output = run_child(&mut child, None::<tokio::io::Empty>, None::<tokio::io::Empty>, &stop).await;
        let problem = stop.result().unwrap_err();
        assert_eq!(output.code, 6);
        assert_eq!((problem.kind, problem.reason), ("OUTCOME_UNKNOWN", "WIFEDIVE_SETUP_OUTCOME_UNKNOWN"));
        assert_eq!(problem.message, "The Wifedive setup command did not exit within the cleanup deadline.");
    }
}
