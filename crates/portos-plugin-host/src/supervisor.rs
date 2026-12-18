//! One task owns each child, including reaping it and reporting its exit.

use std::future::Future;
use std::io;
use std::pin::{Pin, pin};
use std::process::ExitStatus;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::task::{Context, Poll};
use std::time::Duration;

use portos_jsonrpc::{BoxFuture, Peer};
use tokio::io::AsyncWrite;
use tokio::process::Child;
use tokio::sync::{mpsc, oneshot, watch};

use crate::stderr::{self, Redactor};
use crate::{WorkerEvent, WorkerExit, WorkerProcess};

pub(crate) struct ExitReport {
    pub instance_id: String,
    pub generation_id: String,
    pub wifedive: bool,
    pub events: mpsc::Sender<WorkerEvent>,
}

pub(crate) type OnCrash = Box<dyn FnOnce(ExitStatus) -> BoxFuture<()> + Send>;

pub(crate) struct Supervisor {
    stop: mpsc::Sender<Stop>,
    state: watch::Receiver<State>,
    stopping: Arc<AtomicBool>,
    wifedive: bool,
}

#[derive(Clone, Copy)]
pub(crate) enum Stop {
    Graceful,
    Kill,
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ProcessExit {
    status: Option<ExitStatus>,
    reason: Option<WorkerExit>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum State {
    Running,
    Reaped(ProcessExit),
    Ready(ProcessExit),
    Cleaned(ProcessExit),
}

/// Lets the supervisor interrupt an underlying write even while Peer is draining its queue.
pub(crate) struct InterruptibleWriter<W> {
    writer: W,
    interrupt: Option<oneshot::Receiver<()>>,
}

impl<W> InterruptibleWriter<W> {
    pub(crate) fn new(writer: W) -> (Self, oneshot::Sender<()>) {
        let (abort, interrupt) = oneshot::channel();
        (Self { writer, interrupt: Some(interrupt) }, abort)
    }
}

impl<W: AsyncWrite + Unpin> InterruptibleWriter<W> {
    fn poll_io<T>(
        &mut self,
        cx: &mut Context<'_>,
        operation: impl FnOnce(Pin<&mut W>, &mut Context<'_>) -> Poll<io::Result<T>>,
    ) -> Poll<io::Result<T>> {
        if !self.interrupt.as_mut().is_some_and(|interrupt| Pin::new(interrupt).poll(cx).is_pending()) {
            self.interrupt = None;
            return Poll::Ready(Err(io::ErrorKind::BrokenPipe.into()));
        }
        operation(Pin::new(&mut self.writer), cx)
    }
}

impl<W: AsyncWrite + Unpin> AsyncWrite for InterruptibleWriter<W> {
    fn poll_write(mut self: Pin<&mut Self>, cx: &mut Context<'_>, buf: &[u8]) -> Poll<io::Result<usize>> {
        self.poll_io(cx, |writer, cx| writer.poll_write(cx, buf))
    }

    fn poll_flush(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_io(cx, AsyncWrite::poll_flush)
    }

    fn poll_shutdown(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<io::Result<()>> {
        self.poll_io(cx, AsyncWrite::poll_shutdown)
    }
}

struct Transport {
    peer: Peer,
    drain: Option<BoxFuture<()>>,
    budget: Duration,
}

impl Transport {
    fn new(peer: Peer, interrupt: oneshot::Sender<()>, budget: Duration) -> Self {
        let stream = peer.clone();
        let drain = Box::pin(async move {
            let mut close = pin!(stream.close());
            if tokio::time::timeout(budget, &mut close).await.is_err() {
                let _ = interrupt.send(());
                close.await;
            }
        });
        Self { peer, drain: Some(drain), budget }
    }

    async fn close(&mut self) {
        // Peer::close takes ownership of the I/O tasks on its first poll. If the child exits
        // mid-drain, keep that future and its original deadline for cleanup after reporting.
        if let Some(drain) = &mut self.drain {
            drain.await;
            self.drain = None;
        }
    }
}

impl Supervisor {
    pub(crate) fn start(
        process: WorkerProcess,
        peer: Peer,
        interrupt: oneshot::Sender<()>,
        budget: Duration,
        report: ExitReport,
        redactor: Arc<Redactor>,
        crash: Option<OnCrash>,
    ) -> Self {
        let (stop, commands) = mpsc::channel(1);
        let (state_tx, state) = watch::channel(State::Running);
        let stopping = Arc::new(AtomicBool::new(false));
        let acknowledged = stopping.clone();
        let ExitReport { instance_id, generation_id, events, wifedive } = report;
        tokio::spawn(async move {
            let mut transport = Transport::new(peer, interrupt, budget);
            let (stderr, status) = match process {
                WorkerProcess::Child(mut child) => {
                    let stderr = child.stderr.take().map(|pipe| tokio::spawn(stderr::forward(instance_id.clone(), pipe, redactor)));
                    (stderr, supervise_child(&mut child, &mut transport, commands).await)
                }
                WorkerProcess::InMemory(worker) => {
                    let mut commands = commands;
                    tokio::select! {
                        () = transport.peer.closed() => {}
                        _ = commands.recv() => {}
                    }
                    drop(commands);
                    transport.close().await;
                    worker.close().await;
                    (None, None)
                }
            };
            // Dispatch waits only for the OS result. Both normal exit delivery and startup
            // replay must wait for crash history before the runtime can restart the worker.
            let reason = WorkerExit::from_status(wifedive, status);
            let exit = ProcessExit { status, reason };
            state_tx.send_replace(State::Reaped(exit));
            if let Some(status) = exit.status
                && !(status.success() && acknowledged.load(Ordering::Acquire))
                && let Some(crash) = crash
            {
                crash(status).await;
            }
            state_tx.send_replace(State::Ready(exit));
            let event = WorkerEvent::Exited { instance_id, generation_id, reason };
            let cleanup = async {
                tokio::join!(transport.close(), drain_stderr(stderr, budget));
                state_tx.send_replace(State::Cleaned(exit));
            };
            // Report before draining transport. A full event queue must not hold up cleanup.
            let _ = tokio::join!(biased; events.send(event), cleanup);
        });
        Self { stop, state, stopping, wifedive }
    }

    pub(crate) fn is_reaped(&self) -> bool {
        *self.state.borrow() != State::Running
    }

    pub(crate) fn exit_ready(&self) -> bool {
        matches!(*self.state.borrow(), State::Ready(_) | State::Cleaned(_))
    }

    pub(crate) async fn exit_reason(&self) -> Option<WorkerExit> {
        if !self.wifedive {
            return None;
        }
        // RPC EOF can precede the OS exit status. Only the supervisor waits on the child.
        let mut state = self.state.clone();
        let reaped = state.wait_for(|s| *s != State::Running);
        match *tokio::time::timeout(Duration::from_secs(1), reaped).await.ok()?.ok()? {
            State::Running => None,
            State::Reaped(exit) | State::Ready(exit) | State::Cleaned(exit) => exit.reason,
        }
    }

    pub(crate) fn acknowledge_stop(&self) {
        self.stopping.store(true, Ordering::Release);
    }

    pub(crate) async fn wait_for_cleanup(&self) {
        let mut state = self.state.clone();
        let _ = state.wait_for(|state| matches!(state, State::Cleaned(_))).await;
    }

    pub(crate) async fn stop(&self, mode: Stop) {
        let _ = self.stop.send(mode).await;
        self.wait_for_cleanup().await;
    }
}

async fn drain_stderr(reader: Option<tokio::task::JoinHandle<()>>, budget: Duration) {
    if let Some(mut reader) = reader
        && tokio::time::timeout(budget, &mut reader).await.is_err()
    {
        reader.abort();
        let _ = reader.await;
    }
}

/// A returned status is from a natural exit, never from a kill initiated here.
async fn supervise_child(child: &mut Child, transport: &mut Transport, mut commands: mpsc::Receiver<Stop>) -> Option<ExitStatus> {
    let budget = transport.budget;
    let command = tokio::select! {
        biased;
        status = child.wait() => return status.ok(),
        command = commands.recv() => command,
        () = transport.peer.closed() => {
            tokio::select! {
                biased;
                status = child.wait() => return status.ok(),
                command = commands.recv() => command,
                () = tokio::time::sleep(budget) => None,
            }
        }
    };
    drop(commands);
    // Detect an exit that became observable as the host asked us to stop.
    if let Ok(Some(status)) = child.try_wait() {
        return Some(status);
    }
    if matches!(command, Some(Stop::Graceful)) {
        tokio::select! {
            biased;
            status = child.wait() => return status.ok(),
            () = transport.close() => {}
        }
        if let Ok(status) = tokio::time::timeout(budget, child.wait()).await {
            return status.ok();
        }
    }
    let _ = child.kill().await;
    None
}

#[cfg(test)]
#[allow(clippy::unwrap_used, clippy::panic)] // The process fixtures and deadline checks must succeed.
mod tests;
