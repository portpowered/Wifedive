use portos_jsonrpc::{RpcError, error_codes};

// The Wifedive worker's emergency process exit status, documented in the plugin protocol.
const OVERLAY_TEARDOWN_EXIT: i32 = 86;
/// A worker exit that carries a specific failure.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WorkerExit {
    WifediveOverlayTeardown,
}

impl WorkerExit {
    pub(super) fn from_status(wifedive: bool, status: Option<std::process::ExitStatus>) -> Option<Self> {
        (wifedive && status.and_then(|s| s.code()) == Some(OVERLAY_TEARDOWN_EXIT)).then_some(Self::WifediveOverlayTeardown)
    }

    const fn reason(self) -> &'static str {
        match self {
            Self::WifediveOverlayTeardown => "SKYDIVE_OVERLAY_TEARDOWN_FAILED",
        }
    }

    const fn message(self) -> &'static str {
        match self {
            Self::WifediveOverlayTeardown => "the Wifedive call ended because Windows could not confirm removal of its annotation window",
        }
    }

    /// A call that can no longer be reached.
    #[must_use]
    pub fn rpc_error(self) -> RpcError {
        RpcError::new(error_codes::UNAVAILABLE, self.message()).with_data("reason", self.reason().into())
    }

    pub(super) fn annotate(self, mut error: RpcError) -> RpcError {
        error.message = format!("{}: {}", self.message(), error.message);
        error.with_data("reason", self.reason().into())
    }
}

#[cfg(test)]
#[allow(clippy::unwrap_used)]
mod tests {
    use std::process::Stdio;
    use std::sync::Arc;

    use crate::supervisor::{ExitReport, InterruptibleWriter, Supervisor};
    use crate::{WorkerEvent, WorkerProcess};
    use portos_jsonrpc::{CallError, Limits, NoopHandler, Peer};
    use std::time::Duration;
    use tokio::process::Command;
    use tokio::sync::mpsc;

    use super::*;

    fn exiting(code: &str) -> Command {
        #[cfg(windows)]
        {
            let mut cmd = Command::new("cmd.exe");
            cmd.args(["/d", "/c", "exit", "/b", code]).creation_flags(0x0800_0000);
            cmd
        }
        #[cfg(not(windows))]
        {
            let mut cmd = Command::new("sh");
            cmd.args(["-c", "exit \"$1\"", "sh", code]);
            cmd
        }
    }

    #[tokio::test]
    async fn supervisor_reports_the_wifedive_overlay_exit_with_a_typed_reason() {
        for (plugin, code, expected) in
            [("wifedive", "86", Some(WorkerExit::WifediveOverlayTeardown)), ("wifedive", "1", None), ("other", "86", None)]
        {
            let mut child = exiting(code).kill_on_drop(true).stdout(Stdio::piped()).spawn().unwrap();
            let reader = child.stdout.take().unwrap();
            let (writer, interrupt) = InterruptibleWriter::new(tokio::io::sink());
            let peer = Peer::spawn(reader, writer, "test", Arc::new(NoopHandler), Limits::default());
            let (events, mut observed) = mpsc::channel(1);
            let report = ExitReport { instance_id: "test".into(), generation_id: "gen".into(), wifedive: plugin == "wifedive", events };
            let budget = Duration::from_secs(5);
            let process = Supervisor::start(WorkerProcess::Child(child), peer, interrupt, budget, report, Arc::default(), None);
            let event = tokio::time::timeout(budget, observed.recv()).await.unwrap().unwrap();
            assert_eq!(event, WorkerEvent::Exited { instance_id: "test".into(), generation_id: "gen".into(), reason: expected });
            tokio::time::timeout(budget, process.wait_for_cleanup()).await.unwrap();
            assert_eq!(process.exit_reason().await, expected);
        }
    }

    #[test]
    fn an_in_flight_dispatch_keeps_outcome_unknown_and_the_close_reason() {
        let reason = WorkerExit::WifediveOverlayTeardown;
        let e = reason.annotate(CallError::Closed.into_outcome_error());
        assert_eq!(e.kind(), Some("OUTCOME_UNKNOWN"));
        assert_eq!(e.data.unwrap()["reason"], "SKYDIVE_OVERLAY_TEARDOWN_FAILED");
        let e = reason.rpc_error();
        assert_eq!(e.kind(), Some("UNAVAILABLE"));
        assert_eq!(e.data.unwrap()["reason"], "SKYDIVE_OVERLAY_TEARDOWN_FAILED");
    }
}
