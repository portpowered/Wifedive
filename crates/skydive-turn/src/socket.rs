//! A blocking TURN socket: [`TurnClient`] around a UDP socket or a TCP connection to the server, with
//! a background thread that reads it and keeps the allocation, permissions and channels refreshed.

use std::collections::VecDeque;
use std::io;
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::wire::{TcpWire, Wire};
use crate::{TurnClient, TurnError, TurnEvent};

/// The longest the background thread blocks in one read, so it notices a stop promptly.
const MAX_READ_WAIT: Duration = Duration::from_millis(50);
const MIN_READ_WAIT: Duration = Duration::from_millis(1);
/// Relayed datagrams kept for `recv_from`; beyond this the oldest are dropped (UDP semantics).
const INBOX_CAP: usize = 4096;
const RECV_BUF: usize = 65_536;

#[derive(Default)]
struct Inbox {
    packets: VecDeque<(SocketAddr, Vec<u8>)>,
    /// The newest failure the client raised, and how many it has raised.
    last_error: Option<TurnError>,
    errors: u64,
    /// The background thread stopped on a socket error.
    closed: Option<TurnError>,
}

struct Shared {
    wire: Wire,
    client: Mutex<TurnClient>,
    inbox: Mutex<Inbox>,
    changed: Condvar,
    stop: AtomicBool,
}

impl Shared {
    fn client(&self) -> MutexGuard<'_, TurnClient> {
        self.client.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn inbox(&self) -> MutexGuard<'_, Inbox> {
        self.inbox.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn deliver(&self, event: TurnEvent) {
        let mut inbox = self.inbox();
        match event {
            TurnEvent::Data { peer, data } => {
                if inbox.packets.len() >= INBOX_CAP {
                    inbox.packets.pop_front();
                    tracing::debug!("TURN socket: inbox full, dropped the oldest datagram");
                }
                inbox.packets.push_back((peer, data));
            }
            TurnEvent::Failed(error) => {
                tracing::warn!(%error, "TURN socket: request failed");
                inbox.last_error = Some(error);
                inbox.errors += 1;
            }
            TurnEvent::Allocated(_) | TurnEvent::PermissionCreated(_) => {}
        }
        self.changed.notify_all();
    }
}

/// Sends every datagram the client has queued.
fn flush(wire: &Wire, client: &mut TurnClient) -> io::Result<()> {
    while let Some((to, bytes)) = client.poll_transmit() {
        wire.send(to, bytes)?;
    }
    Ok(())
}

fn read_wait(now: Instant, wake: Option<Instant>) -> Duration {
    wake.map_or(MAX_READ_WAIT, |at| at.saturating_duration_since(now)).clamp(MIN_READ_WAIT, MAX_READ_WAIT)
}

fn to_io(error: TurnError) -> io::Error {
    let kind = match error {
        TurnError::NoAllocation => io::ErrorKind::NotConnected,
        TurnError::NoPermission(_) => io::ErrorKind::PermissionDenied,
        TurnError::Malformed(_) => io::ErrorKind::InvalidInput,
        TurnError::Timeout => io::ErrorKind::TimedOut,
        _ => io::ErrorKind::Other,
    };
    io::Error::new(kind, error)
}

/// A datagram socket whose traffic goes through a TURN relay. Send + Sync: share it by reference or `Arc`.
///
/// A background thread named `skydive-turn` reads the socket (STUN traffic is consumed there; relayed
/// peer data is queued for [`recv_from`](TurnSocket::recv_from)) and refreshes the allocation,
/// permissions and channels. Dropping the socket stops and joins the thread, then releases the
/// allocation.
pub struct TurnSocket {
    shared: Arc<Shared>,
    relayed: SocketAddr,
    local: SocketAddr,
    timeout: Duration,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for TurnSocket {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnSocket").field("local", &self.local).field("relayed", &self.relayed).finish_non_exhaustive()
    }
}

impl TurnSocket {
    /// Allocates a relay on `server` over UDP through `local`, waiting up to `timeout`. `timeout` also bounds
    /// [`add_peer`](TurnSocket::add_peer).
    pub fn allocate(
        local: UdpSocket,
        server: SocketAddr,
        username: String,
        password: String,
        timeout: Duration,
    ) -> Result<TurnSocket, TurnError> {
        let local_addr = local.local_addr()?;
        let client = TurnClient::new(server, username, password);
        TurnSocket::start(Wire::Udp(local), local_addr, client, Instant::now() + timeout, timeout)
    }

    /// [`allocate`](TurnSocket::allocate) over a TCP connection to `server`
    /// (`turn:...?transport=tcp`), for a relay or a network that lets no UDP through. `timeout`
    /// covers the connection too.
    ///
    /// The stream delivers late rather than never, which live media has no use for: when the
    /// connection falls behind, the oldest relayed datagrams still waiting are dropped, as UDP would.
    /// A lost connection ends the socket: [`send_to`](TurnSocket::send_to) and
    /// [`recv_from`](TurnSocket::recv_from) then fail, and a new one has to be allocated.
    pub fn allocate_tcp(server: SocketAddr, username: String, password: String, timeout: Duration) -> Result<TurnSocket, TurnError> {
        let deadline = Instant::now() + timeout;
        let wire = TcpWire::connect(server, timeout)?;
        let local = wire.local_addr()?;
        let client = TurnClient::new_reliable(server, username, password);
        TurnSocket::start(Wire::Tcp(wire), local, client, deadline, timeout)
    }

    fn start(
        wire: Wire,
        local_addr: SocketAddr,
        mut client: TurnClient,
        deadline: Instant,
        timeout: Duration,
    ) -> Result<TurnSocket, TurnError> {
        client.allocate(Instant::now());
        flush(&wire, &mut client)?;
        let mut buf = vec![0u8; RECV_BUF];
        let relayed = loop {
            if let Some(TurnEvent::Failed(error)) = client.poll_event() {
                return Err(error);
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(TurnError::Timeout);
            }
            let wake = client.poll_timeout().map_or(deadline, |at| at.min(deadline));
            match wire.recv(&mut buf, wake.saturating_duration_since(now).max(MIN_READ_WAIT)) {
                Ok(Some((n, from))) => match client.handle_input(from, &buf[..n], Instant::now()) {
                    Some(TurnEvent::Allocated(relayed)) => break relayed,
                    Some(TurnEvent::Failed(error)) => return Err(error),
                    _ => {}
                },
                Ok(None) => {}
                Err(e) => return Err(e.into()),
            }
            let now = Instant::now();
            if client.poll_timeout().is_some_and(|at| at <= now) {
                client.handle_timeout(now);
            }
            flush(&wire, &mut client)?;
        };
        flush(&wire, &mut client)?;
        let shared = Arc::new(Shared {
            wire,
            client: Mutex::new(client),
            inbox: Mutex::new(Inbox::default()),
            changed: Condvar::new(),
            stop: AtomicBool::new(false),
        });
        let thread = std::thread::Builder::new().name("skydive-turn".into()).spawn({
            let shared = Arc::clone(&shared);
            move || run(&shared)
        })?;
        tracing::debug!(%relayed, "TURN socket: allocated");
        Ok(TurnSocket { shared, relayed, local: local_addr, timeout, thread: Some(thread) })
    }

    /// The relayed transport address peers send to.
    #[must_use]
    pub fn relayed_addr(&self) -> SocketAddr {
        self.relayed
    }

    /// The local address of the underlying socket.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Installs a permission for `peer` (every port of that address) and waits until the server
    /// confirms it, up to the timeout given to [`allocate`](TurnSocket::allocate).
    pub fn add_peer(&self, peer: IpAddr) -> Result<(), TurnError> {
        let deadline = Instant::now() + self.timeout;
        let mut inbox = self.shared.inbox();
        let errors_before = inbox.errors;
        {
            let mut client = self.shared.client();
            if client.has_permission(peer) {
                return Ok(());
            }
            if client.relayed_addr().is_none() {
                return Err(TurnError::NoAllocation);
            }
            client.create_permission(peer, Instant::now());
            flush(&self.shared.wire, &mut client)?;
        }
        loop {
            {
                let client = self.shared.client();
                if client.has_permission(peer) {
                    return Ok(());
                }
                if !client.is_permission_pending(peer) {
                    let error = inbox.last_error.clone().filter(|_| inbox.errors > errors_before);
                    return Err(error.unwrap_or(TurnError::NoPermission(peer)));
                }
            }
            if let Some(error) = &inbox.closed {
                return Err(error.clone());
            }
            let now = Instant::now();
            if now >= deadline {
                return Err(TurnError::Timeout);
            }
            inbox = self.shared.changed.wait_timeout(inbox, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }

    /// Sends `data` to `peer` through the relay. Needs a permission for the peer's address
    /// ([`add_peer`](TurnSocket::add_peer)); fails with `PermissionDenied` otherwise.
    pub fn send_to(&self, data: &[u8], peer: SocketAddr) -> io::Result<()> {
        let mut client = self.shared.client();
        client.send_to(peer, data).map_err(to_io)?;
        flush(&self.shared.wire, &mut client)
    }

    /// Waits up to `timeout` for a datagram from a peer. Returns its length (truncated to `buf`) and
    /// the peer's address, or `None` on timeout.
    pub fn recv_from(&self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(usize, SocketAddr)>> {
        let deadline = Instant::now() + timeout;
        let mut inbox = self.shared.inbox();
        loop {
            if let Some((peer, data)) = inbox.packets.pop_front() {
                let n = data.len().min(buf.len());
                buf[..n].copy_from_slice(&data[..n]);
                return Ok(Some((n, peer)));
            }
            if let Some(error) = &inbox.closed {
                return Err(to_io(error.clone()));
            }
            if self.shared.client().relayed_addr().is_none() {
                let error = inbox.last_error.clone().unwrap_or(TurnError::NoAllocation);
                return Err(io::Error::new(io::ErrorKind::NotConnected, error));
            }
            let now = Instant::now();
            if now >= deadline {
                return Ok(None);
            }
            inbox = self.shared.changed.wait_timeout(inbox, deadline - now).unwrap_or_else(PoisonError::into_inner).0;
        }
    }
}

impl Drop for TurnSocket {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
        let mut client = self.shared.client();
        client.deallocate(Instant::now());
        if let Err(e) = flush(&self.shared.wire, &mut client) {
            tracing::debug!("TURN socket: could not release the allocation: {e}");
        }
    }
}

/// The background thread: reads the socket, feeds the client, runs its timers.
fn run(shared: &Shared) {
    let mut buf = vec![0u8; RECV_BUF];
    while !shared.stop.load(Ordering::Relaxed) {
        let wake = shared.client().poll_timeout();
        let received = shared.wire.recv(&mut buf, read_wait(Instant::now(), wake));
        let mut events = Vec::new();
        let mut sent = Ok(());
        {
            let mut client = shared.client();
            match received {
                Ok(Some((n, from))) => events.extend(client.handle_input(from, &buf[..n], Instant::now())),
                Ok(None) => {}
                Err(e) => {
                    drop(client);
                    tracing::warn!("TURN socket: read failed, stopping: {e}");
                    let mut inbox = shared.inbox();
                    inbox.closed = Some(TurnError::Io(e.to_string()));
                    shared.changed.notify_all();
                    return;
                }
            }
            let now = Instant::now();
            if client.poll_timeout().is_some_and(|at| at <= now) {
                client.handle_timeout(now);
            }
            while let Some(event) = client.poll_event() {
                events.push(event);
            }
            if let Err(e) = flush(&shared.wire, &mut client) {
                sent = Err(e);
            }
        }
        if let Err(e) = sent {
            tracing::debug!("TURN socket: send failed: {e}");
        }
        for event in events {
            shared.deliver(event);
        }
    }
}
