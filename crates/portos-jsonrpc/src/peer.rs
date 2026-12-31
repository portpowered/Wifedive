use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::sync::{Semaphore, mpsc, oneshot};
use tokio::task::JoinHandle;
use tokio_util::sync::CancellationToken;

use crate::frame::{FrameError, read_frame};
use crate::message::{Id, Incoming, RpcError, encode_notification, encode_request, encode_response, error_codes};

pub type BoxFuture<T> = Pin<Box<dyn Future<Output = T> + Send + 'static>>;

tokio::task_local! {
    static REQUEST_ID: Id;
}

/// The ID of the incoming request whose handler future is running, for
/// notifications about it (such as progress). `None` outside a handler,
/// and in tasks the handler spawns.
#[must_use]
pub fn current_request_id() -> Option<Id> {
    REQUEST_ID.try_with(Clone::clone).ok()
}

/// Handles requests and notifications arriving from the remote side.
///
/// Every call gets a [`Peer`] so the handler can issue reverse requests.
/// Handlers run on their own tasks; a slow handler never blocks the reader.
pub trait Handler: Send + Sync + 'static {
    fn request(&self, peer: Peer, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>>;

    fn notification(&self, _peer: Peer, _method: String, _params: Value) -> BoxFuture<()> {
        Box::pin(async {})
    }
}

/// Rejects every request with `METHOD_NOT_FOUND` and ignores notifications.
pub struct NoopHandler;

impl Handler for NoopHandler {
    fn request(&self, _peer: Peer, method: String, _params: Value) -> BoxFuture<Result<Value, RpcError>> {
        Box::pin(async move { Err(RpcError::method_not_found(&method)) })
    }
}

/// Bounds for one peer. Defaults follow architecture plan §5.
#[derive(Debug, Clone, Copy)]
pub struct Limits {
    pub max_frame_bytes: usize,
    pub max_incoming_inflight: usize,
    pub max_outgoing_inflight: usize,
    /// Slots within that limit reserved for [`Peer::request_priority`].
    /// At least one slot remains available for ordinary requests.
    pub reserved_outgoing: usize,
    pub outbound_queue: usize,
    /// At end of input, answer the requests already read before closing,
    /// instead of abandoning them. For stdio servers, whose client may
    /// write its requests and then close its end. Outgoing calls still
    /// fail at end of input, since no response can arrive after it.
    pub answer_before_close: bool,
    /// The notification, with params `{id}`, that cancels a request. When
    /// set, an outgoing request that times out is cancelled with it (best
    /// effort), and an incoming one it names stops: its handler's future is
    /// dropped and the request is answered with `TIMEOUT`. Cancelling is
    /// cooperative: nothing the handler already did is undone. `None` (the
    /// default) sends none and treats it as any other notification.
    pub cancel_method: Option<&'static str>,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            max_frame_bytes: 1024 * 1024,
            max_incoming_inflight: 32,
            max_outgoing_inflight: 32,
            reserved_outgoing: 0,
            outbound_queue: 256,
            answer_before_close: false,
            cancel_method: None,
        }
    }
}

impl Limits {
    /// The defaults for a server on stdio: see `answer_before_close`.
    #[must_use]
    pub fn stdio_server() -> Self {
        Self { answer_before_close: true, ..Self::default() }
    }
}

/// Failure of an outgoing call.
#[derive(Debug, Clone, PartialEq, thiserror::Error)]
pub enum CallError {
    /// The peer closed before the request was written: the remote side
    /// never saw it, so it is safe to retry elsewhere.
    #[error("peer closed before the request was sent")]
    NotSent,
    /// The peer closed after the request was written.
    #[error("peer closed")]
    Closed,
    #[error("request timed out")]
    Timeout,
    #[error("too many outstanding requests")]
    Overloaded,
    #[error(transparent)]
    Rpc(#[from] RpcError),
}

impl CallError {
    /// Maps to a typed RPC error for forwarding to another peer.
    ///
    /// A closed peer or a timeout after the request was written means the
    /// remote side may have acted, so callers that sent a side-effecting
    /// request should prefer [`CallError::into_outcome_error`]. A request
    /// that was never sent ([`CallError::NotSent`]) is `UNAVAILABLE`.
    #[must_use]
    pub fn into_rpc_error(self) -> RpcError {
        match self {
            CallError::NotSent | CallError::Closed => RpcError::new(error_codes::UNAVAILABLE, self.to_string()),
            CallError::Timeout => RpcError::new(error_codes::TIMEOUT, "request timed out"),
            CallError::Overloaded => RpcError::new(error_codes::OVERLOADED, "too many outstanding requests"),
            CallError::Rpc(e) => e,
        }
    }

    /// Like [`CallError::into_rpc_error`], but a lost peer or timeout becomes
    /// `OUTCOME_UNKNOWN`: the request was sent and may have taken effect.
    #[must_use]
    pub fn into_outcome_error(self) -> RpcError {
        match self {
            CallError::Closed | CallError::Timeout => {
                RpcError::new(error_codes::OUTCOME_UNKNOWN, format!("{self}; the command may or may not have taken effect"))
            }
            other => other.into_rpc_error(),
        }
    }
}

type Pending = Mutex<HashMap<String, oneshot::Sender<Result<Value, RpcError>>>>;

struct Inner {
    prefix: String,
    next_id: AtomicU64,
    out_tx: mpsc::Sender<String>,
    pending: Pending,
    outgoing_slots: Semaphore,
    ordinary_slots: Option<Semaphore>,
    shutdown: CancellationToken,
    writer: Mutex<Option<JoinHandle<()>>>,
    reader: Mutex<Option<JoinHandle<()>>>,
    cancel_method: Option<&'static str>,
    /// Incoming requests still being handled, by ID, when requests can be
    /// cancelled.
    incoming: Mutex<HashMap<String, CancellationToken>>,
}

/// A cheap, cloneable handle to a running JSON-RPC peer.
#[derive(Clone)]
pub struct Peer {
    inner: Arc<Inner>,
}

/// Alias kept for readability at call sites that only issue calls.
pub type PeerHandle = Peer;

impl Peer {
    /// Starts reader and writer tasks over the given streams.
    ///
    /// `prefix` scopes the IDs this side generates (`host`, `worker`, `client`).
    pub fn spawn<R, W>(reader: R, writer: W, prefix: impl Into<String>, handler: Arc<dyn Handler>, limits: Limits) -> Peer
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let (out_tx, out_rx) = mpsc::channel(limits.outbound_queue.max(1));
        let shutdown = CancellationToken::new();
        let total = limits.max_outgoing_inflight.max(1);
        let ordinary = total.saturating_sub(limits.reserved_outgoing).max(1);
        let inner = Arc::new(Inner {
            prefix: prefix.into(),
            next_id: AtomicU64::new(0),
            out_tx,
            pending: Mutex::new(HashMap::new()),
            outgoing_slots: Semaphore::new(total),
            ordinary_slots: (ordinary < total).then(|| Semaphore::new(ordinary)),
            shutdown: shutdown.clone(),
            writer: Mutex::new(None),
            reader: Mutex::new(None),
            cancel_method: limits.cancel_method,
            incoming: Mutex::new(HashMap::new()),
        });
        let peer = Peer { inner };
        let writer_task = tokio::spawn(write_loop(writer, out_rx, shutdown));
        if let Ok(mut slot) = peer.inner.writer.lock() {
            *slot = Some(writer_task);
        }
        let reader_task = tokio::spawn(read_loop(BufReader::new(reader), peer.clone(), handler, limits));
        if let Ok(mut slot) = peer.inner.reader.lock() {
            *slot = Some(reader_task);
        }
        peer
    }

    /// Sends a request and waits for its terminal response.
    pub async fn request(&self, method: &str, params: Value, timeout: Option<Duration>) -> Result<Value, CallError> {
        if self.is_closed() {
            return Err(CallError::NotSent);
        }
        let _ordinary = self.inner.ordinary_slots.as_ref().map(Semaphore::try_acquire).transpose().map_err(|_| CallError::Overloaded)?;
        let _slot = self.inner.outgoing_slots.try_acquire().map_err(|_| CallError::Overloaded)?;
        let queue = self.inner.out_tx.reserve().await.map_err(|_| CallError::NotSent)?;
        self.send_request(queue, method, params, timeout).await
    }

    /// A control request may use any slot, including the reserved ones.
    /// Wait for capacity in FIFO order, counting admission against the same
    /// budget as the reply. An admission timeout is safe to report as
    /// overload: nothing has been enqueued. Never resend a timed-out call.
    pub async fn request_priority(&self, method: &str, params: Value, within: Duration) -> Result<Value, CallError> {
        let started = tokio::time::Instant::now();
        let admission = async {
            let slot = self.inner.outgoing_slots.acquire().await.map_err(|_| CallError::NotSent)?;
            let queue = self.inner.out_tx.reserve().await.map_err(|_| CallError::NotSent)?;
            Ok::<_, CallError>((slot, queue))
        };
        let (_slot, queue) = tokio::select! {
            () = self.closed() => return Err(CallError::NotSent),
            result = tokio::time::timeout(within, admission) => result.map_err(|_| CallError::Overloaded)??,
        };
        let left = within.checked_sub(started.elapsed()).filter(|d| !d.is_zero()).ok_or(CallError::Overloaded)?;
        self.send_request(queue, method, params, Some(left)).await
    }

    async fn send_request(
        &self,
        queue: mpsc::Permit<'_, String>,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, CallError> {
        if self.is_closed() {
            return Err(CallError::NotSent);
        }
        let n = self.inner.next_id.fetch_add(1, Ordering::Relaxed) + 1;
        let id = Id::Str(format!("{}:{n}", self.inner.prefix));
        let key = id.key();
        let (tx, rx) = oneshot::channel();
        self.lock_pending().insert(key.clone(), tx);
        queue.send(encode_request(&id, method, &params));
        let wait = async {
            tokio::select! {
                r = rx => r.map_err(|_| CallError::Closed),
                () = self.inner.shutdown.cancelled() => Err(CallError::Closed),
            }
        };
        let outcome = match timeout {
            Some(d) => match tokio::time::timeout(d, wait).await {
                Ok(r) => r,
                Err(_) => Err(CallError::Timeout),
            },
            None => wait.await,
        };
        if outcome.is_err() {
            self.lock_pending().remove(&key);
        }
        if let (Err(CallError::Timeout), Some(cancel)) = (&outcome, self.inner.cancel_method) {
            // Best effort: never wait for room in the queue.
            let _ = self.inner.out_tx.try_send(encode_notification(cancel, &serde_json::json!({"id": key})));
        }
        outcome?.map_err(CallError::Rpc)
    }

    /// Sends a notification (no reply).
    pub async fn notify(&self, method: &str, params: Value) -> Result<(), CallError> {
        if self.is_closed() {
            return Err(CallError::NotSent);
        }
        self.inner.out_tx.send(encode_notification(method, &params)).await.map_err(|_| CallError::NotSent)
    }

    #[must_use]
    pub fn is_closed(&self) -> bool {
        self.inner.shutdown.is_cancelled()
    }

    /// Resolves when the peer has closed (EOF, protocol violation or `close`).
    pub async fn closed(&self) {
        self.inner.shutdown.cancelled().await;
    }

    /// Stops reading, fails pending calls, flushes queued output and waits
    /// for the writer and the reader to finish, so both halves of the
    /// stream are dropped when it returns. (On Windows a named pipe instance
    /// stays open until both halves are gone, and a listener cannot create a
    /// new first instance of that name before then.)
    pub async fn close(&self) {
        self.inner.shutdown.cancel();
        self.fail_pending();
        for slot in [&self.inner.writer, &self.inner.reader] {
            let task = slot.lock().ok().and_then(|mut t| t.take());
            if let Some(task) = task {
                let _ = task.await;
            }
        }
    }

    fn lock_pending(&self) -> std::sync::MutexGuard<'_, HashMap<String, oneshot::Sender<Result<Value, RpcError>>>> {
        match self.inner.pending.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn lock_incoming(&self) -> std::sync::MutexGuard<'_, HashMap<String, CancellationToken>> {
        match self.inner.incoming.lock() {
            Ok(g) => g,
            Err(poisoned) => poisoned.into_inner(),
        }
    }

    fn fail_pending(&self) {
        // Dropping the senders makes each waiter see `CallError::Closed`,
        // which callers can map to OUTCOME_UNKNOWN.
        drop(self.lock_pending().drain().collect::<Vec<_>>());
    }

    async fn send_response(&self, id: Option<&Id>, result: &Result<Value, RpcError>) {
        let _ = self.inner.out_tx.send(encode_response(id, result)).await;
    }
}

async fn write_loop<W>(mut writer: W, mut rx: mpsc::Receiver<String>, shutdown: CancellationToken)
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    loop {
        let line = tokio::select! {
            biased;
            line = rx.recv() => line,
            () = shutdown.cancelled() => {
                // Flush what is already queued, then stop.
                while let Ok(line) = rx.try_recv() {
                    if write_line(&mut writer, &line).await.is_err() {
                        break;
                    }
                }
                break;
            }
        };
        let Some(line) = line else { break };
        if let Err(e) = write_line(&mut writer, &line).await {
            tracing::debug!(error = %e, "jsonrpc writer stopped");
            shutdown.cancel();
            break;
        }
    }
    let _ = writer.shutdown().await;
}

async fn write_line<W: AsyncWrite + Unpin>(writer: &mut W, line: &str) -> std::io::Result<()> {
    writer.write_all(line.as_bytes()).await?;
    writer.write_all(b"\n").await?;
    writer.flush().await
}

async fn read_loop<R>(mut reader: BufReader<R>, peer: Peer, handler: Arc<dyn Handler>, limits: Limits)
where
    R: AsyncRead + Unpin + Send + 'static,
{
    let slots = Arc::new(Semaphore::new(limits.max_incoming_inflight.max(1)));
    loop {
        let frame = tokio::select! {
            f = read_frame(&mut reader, limits.max_frame_bytes) => f,
            () = peer.inner.shutdown.cancelled() => break,
        };
        let frame = match frame {
            Ok(Some(f)) => f,
            Ok(None) if limits.answer_before_close => {
                // No response can arrive any more, so a handler waiting on
                // a reverse call must not wait for one.
                peer.fail_pending();
                let all = u32::try_from(limits.max_incoming_inflight.max(1)).unwrap_or(u32::MAX);
                tokio::select! {
                    // Every slot back: each request read has been answered.
                    _ = slots.acquire_many(all) => {}
                    () = peer.inner.shutdown.cancelled() => {}
                }
                break;
            }
            Ok(None) => break,
            Err(FrameError::InvalidUtf8) => {
                let err = RpcError::new(error_codes::PARSE_ERROR, "frame is not valid UTF-8");
                peer.send_response(None, &Err(err)).await;
                continue;
            }
            Err(e) => {
                tracing::warn!(error = %e, "closing jsonrpc peer after frame error");
                if matches!(e, FrameError::TooLarge { .. }) {
                    let err = RpcError::new(error_codes::INVALID_REQUEST, e.to_string());
                    peer.send_response(None, &Err(err)).await;
                }
                break;
            }
        };
        if frame.trim().is_empty() {
            continue;
        }
        dispatch_frame(&peer, &handler, &slots, &frame).await;
    }
    peer.inner.shutdown.cancel();
    peer.fail_pending();
}

async fn dispatch_frame(peer: &Peer, handler: &Arc<dyn Handler>, slots: &Arc<Semaphore>, frame: &str) {
    match Incoming::parse(frame) {
        Incoming::Response { id, result } => {
            let tx = peer.lock_pending().remove(&id.key());
            if let Some(tx) = tx {
                let _ = tx.send(result);
            } else {
                tracing::debug!(id = %id.key(), "dropping late or unknown response");
            }
        }
        Incoming::Request { id, method, params } => {
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                let err = RpcError::new(error_codes::OVERLOADED, "too many concurrent requests");
                peer.send_response(Some(&id), &Err(err)).await;
                return;
            };
            let fut = REQUEST_ID.scope(id.clone(), handler.request(peer.clone(), method, params));
            let peer = peer.clone();
            let cancel = CancellationToken::new();
            if peer.inner.cancel_method.is_some() {
                peer.lock_incoming().insert(id.key(), cancel.clone());
            }
            tokio::spawn(async move {
                let result = tokio::select! {
                    r = fut => r,
                    () = cancel.cancelled() => Err(RpcError::new(error_codes::TIMEOUT, "cancelled by the caller")),
                    () = peer.inner.shutdown.cancelled() => return,
                };
                if peer.inner.cancel_method.is_some() {
                    peer.lock_incoming().remove(&id.key());
                }
                peer.send_response(Some(&id), &result).await;
                drop(permit);
            });
        }
        Incoming::Notification { method, params } if peer.inner.cancel_method == Some(method.as_str()) => {
            let key = match &params["id"] {
                Value::String(s) => Some(s.clone()),
                Value::Number(n) => Some(n.to_string()),
                _ => None,
            };
            if let Some(cancel) = key.and_then(|k| peer.lock_incoming().remove(&k)) {
                cancel.cancel();
            }
        }
        Incoming::Notification { method, params } => {
            let Ok(permit) = slots.clone().try_acquire_owned() else {
                tracing::warn!(%method, "dropping notification: handler capacity exhausted");
                return;
            };
            let fut = handler.notification(peer.clone(), method, params);
            tokio::spawn(async move {
                fut.await;
                drop(permit);
            });
        }
        Incoming::Invalid { id, error } => {
            peer.send_response(id.as_ref(), &Err(error)).await;
        }
    }
}

#[cfg(test)]
mod tests;
