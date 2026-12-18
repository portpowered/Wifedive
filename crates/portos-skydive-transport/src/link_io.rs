//! The link thread's inputs, without a timed socket read (W7b).
//!
//! On Windows a UDP `recv_from` whose read timeout fires can lose a datagram that arrives at that
//! moment (W24b measured about one in 150 in the fake server). So nothing here reads the socket
//! with a timeout. Two helper threads feed the link thread through one bounded channel, which it
//! waits on up to str0m's next deadline:
//!
//! - the receive thread blocks on the socket with no timeout and passes each datagram on in a
//!   buffer from a fixed pool (the link thread hands it back), so the link thread never
//!   allocates for a datagram. When the link thread is behind and the pool is empty, datagrams
//!   wait in the socket's receive buffer, not in memory here.
//! - the forwarder blocks on the caller's [`Outbound`] queue and moves each message across as it
//!   comes, so an outbound message wakes the link thread at once. It holds at most
//!   [`OUTBOUND_CREDIT`] messages in the wake channel (the link thread hands a credit back as it
//!   takes one), so messages wait in the [`crate::Link`]'s queue, which holds
//!   [`crate::transport::LINK_CAPACITY`], and not here.
//!
//! A timed wait on a channel loses nothing. On Windows such a wait (and the old 1 to 2 ms socket
//! timeout) lasts at least one timer tick, about 15.6 ms, which is why the outbound queue gets a
//! thread of its own rather than a short poll.
//!
//! Nothing polls. The [`crate::Link`] wakes the link thread when it asks to stop ([`StopWaker`]).
//! To stop the forwarder, the link thread puts one empty text on the outbound queue; to stop the
//! receive thread, it sends one empty datagram to its socket. The session socket is bound to every
//! interface (the host candidate names one), so that datagram goes over loopback and gets through
//! even once the interface's address is gone (Wi-Fi drop, VPN toggle, sleep).

use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, Ipv6Addr, SocketAddr, UdpSocket};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use crate::transport::Outbound;

/// The largest datagram read whole; a longer one fails the read.
const MAX_DATAGRAM: usize = 2000;
/// Datagram buffers in the pool: datagrams read but not yet handled by the link thread.
pub(crate) const POOL: usize = 128;
/// Outbound messages the forwarder may have in the wake channel at once.
pub(crate) const OUTBOUND_CREDIT: usize = 4;
/// Messages the wake channel holds: every pool buffer, every outbound credit, a stop and a failure.
const WAKE_CAPACITY: usize = POOL + OUTBOUND_CREDIT + 2;
/// How long the link thread waits for the receive thread after each wake datagram.
const STOP_WAIT: Duration = Duration::from_millis(50);
/// Wake datagrams sent before the receive thread is given up on.
const STOP_TRIES: u32 = 5;

/// Receive threads running in this process.
static RECEIVE_THREADS: AtomicUsize = AtomicUsize::new(0);

/// Session receive threads running in this process: back to 0 once every link has closed, unless
/// one was left behind (which is logged).
#[must_use]
pub fn receive_threads() -> usize {
    RECEIVE_THREADS.load(Ordering::SeqCst)
}

/// Counts one receive thread in [`RECEIVE_THREADS`] until dropped.
struct Running;

impl Running {
    fn new() -> Running {
        RECEIVE_THREADS.fetch_add(1, Ordering::SeqCst);
        Running
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        RECEIVE_THREADS.fetch_sub(1, Ordering::SeqCst);
    }
}

/// One datagram as read, in a pool buffer.
pub(crate) struct Datagram {
    buf: Box<[u8]>,
    len: usize,
    pub source: SocketAddr,
    /// When the receive thread's read returned.
    pub at: Instant,
}

impl Datagram {
    pub fn bytes(&self) -> &[u8] {
        &self.buf[..self.len]
    }
}

/// What wakes the link thread.
pub(crate) enum Wake {
    Datagram(Datagram),
    Outbound(Outbound),
    /// The [`crate::Link`] asked to stop.
    Stop,
    /// The socket failed (not a reset from an ICMP port unreachable, which is skipped).
    ReceiveFailed(io::Error),
    /// The helper threads and the [`StopWaker`] are all gone.
    HelpersGone,
}

/// The [`crate::Link`]'s way to wake the link thread when it asks to stop.
pub(crate) struct StopWaker(SyncSender<Wake>);

impl StopWaker {
    /// Never blocks: a full wake channel means the link thread is busy and sees the stop flag on
    /// its next turn.
    pub fn wake(&self) {
        let _ = self.0.try_send(Wake::Stop);
    }
}

/// The two helper threads and the link thread's ends of their channels. Dropping it stops and
/// joins both.
pub(crate) struct LinkIo {
    wake: Receiver<Wake>,
    free: SyncSender<Box<[u8]>>,
    /// Outbound credits handed back to the forwarder.
    credit: SyncSender<()>,
    /// A sender on the outbound queue, to wake the forwarder when stopping.
    nudge: SyncSender<Outbound>,
    /// Set when the link thread is done: the helpers stop.
    stop: Arc<AtomicBool>,
    /// A handle on the session socket, to send the receive thread its wake datagram.
    waker: UdpSocket,
    receiver: Option<JoinHandle<()>>,
    /// Disconnects when the receive thread ends.
    receiver_done: Receiver<()>,
    forwarder: Option<JoinHandle<()>>,
}

impl LinkIo {
    /// Starts the receive thread on `socket` and the forwarder on `outbound` (`nudge` is a sender
    /// on that queue). The [`StopWaker`] is for the [`crate::Link`].
    pub fn start(socket: &UdpSocket, outbound: Receiver<Outbound>, nudge: SyncSender<Outbound>) -> io::Result<(LinkIo, StopWaker)> {
        let (wake_tx, wake) = mpsc::sync_channel(WAKE_CAPACITY);
        let (free, free_rx) = mpsc::sync_channel(POOL);
        for _ in 0..POOL {
            let _ = free.try_send(vec![0u8; MAX_DATAGRAM].into_boxed_slice());
        }
        let (credit, credit_rx) = mpsc::sync_channel(OUTBOUND_CREDIT);
        for _ in 0..OUTBOUND_CREDIT {
            let _ = credit.try_send(());
        }
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, receiver_done) = mpsc::sync_channel(0);
        let (reader, waker) = (socket.try_clone()?, socket.try_clone()?);
        let stop_waker = StopWaker(wake_tx.clone());
        let forward = Forward { outbound, wake: wake_tx.clone(), credit: credit_rx, stop: Arc::clone(&stop) };
        let forwarder = thread::Builder::new().name("skydive-rtc-out".into()).spawn(move || forward.run())?;
        let mut io =
            LinkIo { wake, free, credit, nudge, stop: Arc::clone(&stop), waker, receiver: None, receiver_done, forwarder: Some(forwarder) };
        let receiver = ReceiveLoop { socket: reader, wake: wake_tx, free: free_rx, stop, _done: done_tx, _running: Running::new() };
        // On failure `io` drops here, which stops the forwarder.
        io.receiver = Some(thread::Builder::new().name("skydive-rtc-rx".into()).spawn(move || receiver.run())?);
        Ok((io, stop_waker))
    }

    /// The next input, waiting up to `deadline`; `None` once it has passed. A datagram already
    /// waiting comes first even then. An outbound message hands its credit back.
    pub fn next(&self, deadline: Instant) -> Option<Wake> {
        let wait = deadline.saturating_duration_since(Instant::now());
        let wake = if wait.is_zero() {
            self.wake.try_recv().ok()?
        } else {
            match self.wake.recv_timeout(wait) {
                Ok(wake) => wake,
                Err(RecvTimeoutError::Timeout) => return None,
                Err(RecvTimeoutError::Disconnected) => Wake::HelpersGone,
            }
        };
        if matches!(wake, Wake::Outbound(_)) {
            let _ = self.credit.try_send(());
        }
        Some(wake)
    }

    /// Hands a datagram's buffer back to the pool (never blocks: the pool has room for all).
    pub fn recycle(&self, datagram: Datagram) {
        let _ = self.free.try_send(datagram.buf);
    }

    /// Stops both threads and joins them. The receive thread is woken by a datagram to its own
    /// socket; if none gets through it is left behind (with the socket) rather than hang.
    fn shut(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        // A helper blocked handing something over wakes to a closed channel; one waiting for a
        // pool buffer or a credit, to a closed pool.
        drop(std::mem::replace(&mut self.wake, mpsc::sync_channel(0).1));
        drop(std::mem::replace(&mut self.free, mpsc::sync_channel(0).0));
        drop(std::mem::replace(&mut self.credit, mpsc::sync_channel(0).0));
        // The forwarder blocks on the outbound queue only while it is empty, so this gets in.
        let _ = self.nudge.try_send(Outbound::Text(String::new()));
        if let Some(forwarder) = self.forwarder.take() {
            let _ = forwarder.join();
        }
        let Some(receiver) = self.receiver.take() else { return };
        let target = self.waker.local_addr().map(wake_address);
        for _ in 0..STOP_TRIES {
            if let Ok(target) = target {
                let _ = self.waker.send_to(&[], target);
            }
            if matches!(self.receiver_done.recv_timeout(STOP_WAIT), Err(RecvTimeoutError::Disconnected)) {
                let _ = receiver.join();
                return;
            }
        }
        tracing::warn!("the session's receive thread did not stop; leaving it behind");
    }
}

impl Drop for LinkIo {
    fn drop(&mut self) {
        self.shut();
    }
}

/// Where a wake datagram for a socket bound to `local` goes: itself, or loopback on its port
/// when it is bound to every interface (as the session socket is).
fn wake_address(local: SocketAddr) -> SocketAddr {
    match local.ip() {
        IpAddr::V4(ip) if ip.is_unspecified() => SocketAddr::new(Ipv4Addr::LOCALHOST.into(), local.port()),
        IpAddr::V6(ip) if ip.is_unspecified() => SocketAddr::new(Ipv6Addr::LOCALHOST.into(), local.port()),
        _ => local,
    }
}

/// The forwarder's state.
struct Forward {
    outbound: Receiver<Outbound>,
    wake: SyncSender<Wake>,
    credit: Receiver<()>,
    stop: Arc<AtomicBool>,
}

impl Forward {
    /// The caller's messages onto the wake channel as they come, one credit each.
    fn run(self) {
        while self.credit.recv().is_ok() {
            // `LinkIo` holds a sender, so the queue stays open until the nudge.
            let Ok(message) = self.outbound.recv() else { return };
            if self.stop.load(Ordering::SeqCst) || self.wake.send(Wake::Outbound(message)).is_err() {
                return;
            }
        }
    }
}

/// The receive thread's state.
struct ReceiveLoop {
    socket: UdpSocket,
    wake: SyncSender<Wake>,
    free: Receiver<Box<[u8]>>,
    stop: Arc<AtomicBool>,
    /// Dropped when the thread ends, which [`LinkIo::shut`] waits for.
    _done: SyncSender<()>,
    _running: Running,
}

impl ReceiveLoop {
    fn run(self) {
        // A pool buffer, or the link thread is gone.
        while let Ok(mut buf) = self.free.recv() {
            let (len, source) = loop {
                match self.socket.recv_from(&mut buf) {
                    Ok(read) => break read,
                    // An ICMP port unreachable for something sent earlier: nothing was lost.
                    Err(e) if is_transient(e.kind()) && !self.stop.load(Ordering::SeqCst) => {}
                    Err(_) if self.stop.load(Ordering::SeqCst) => return,
                    Err(e) => {
                        let _ = self.wake.send(Wake::ReceiveFailed(e));
                        return;
                    }
                }
            };
            let at = Instant::now();
            if self.stop.load(Ordering::SeqCst) || self.wake.send(Wake::Datagram(Datagram { buf, len, source, at })).is_err() {
                return;
            }
        }
    }
}

fn is_transient(kind: ErrorKind) -> bool {
    matches!(kind, ErrorKind::ConnectionReset | ErrorKind::Interrupted | ErrorKind::WouldBlock | ErrorKind::TimedOut)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LIMIT: Duration = Duration::from_secs(5);
    /// The outbound queue's room in these tests.
    const QUEUE: usize = 16;

    struct Started {
        io: LinkIo,
        stop_waker: StopWaker,
        socket: UdpSocket,
        out_tx: SyncSender<Outbound>,
    }

    fn started_on(address: SocketAddr) -> Started {
        let socket = UdpSocket::bind(address).unwrap();
        let (out_tx, out_rx) = mpsc::sync_channel(QUEUE);
        let (io, stop_waker) = LinkIo::start(&socket, out_rx, out_tx.clone()).unwrap();
        Started { io, stop_waker, socket, out_tx }
    }

    fn started() -> Started {
        started_on((Ipv4Addr::LOCALHOST, 0).into())
    }

    fn next_within(io: &LinkIo) -> Wake {
        io.next(Instant::now() + LIMIT).expect("an input before the deadline")
    }

    /// Queues messages without waiting until `total` have been taken, up to [`LIMIT`].
    fn queue_until(out_tx: &SyncSender<Outbound>, sent: &mut usize, total: usize) {
        let deadline = Instant::now() + LIMIT;
        while *sent < total {
            assert!(Instant::now() < deadline, "only {sent} of {total} messages taken");
            if out_tx.try_send(Outbound::Text(sent.to_string())).is_ok() {
                *sent += 1;
            }
            thread::yield_now();
        }
    }

    #[test]
    fn datagrams_and_messages_wake_the_link_thread_in_order() {
        let Started { io, socket, out_tx, .. } = started();
        let peer = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let count = u8::try_from(POOL + 10).unwrap();
        for n in 0..count {
            peer.send_to(&[n; 3], socket.local_addr().unwrap()).unwrap();
        }
        // More datagrams than pool buffers: each comes back once its buffer is recycled.
        for n in 0..count {
            let Wake::Datagram(d) = next_within(&io) else { panic!("expected datagram {n}") };
            assert_eq!((d.bytes(), d.source), (&[n; 3][..], peer.local_addr().unwrap()));
            io.recycle(d);
        }
        out_tx.send(Outbound::Text("hi".into())).unwrap();
        assert!(matches!(next_within(&io), Wake::Outbound(Outbound::Text(t)) if t == "hi"));
        assert!(io.next(Instant::now()).is_none(), "nothing more: the deadline has passed");
    }

    #[test]
    fn the_forwarder_holds_only_its_credit_of_messages() {
        let Started { io, out_tx, .. } = started();
        let mut sent = 0;
        // The queue fills and the forwarder takes its credit's worth: then it waits.
        queue_until(&out_tx, &mut sent, QUEUE + OUTBOUND_CREDIT);
        assert!(out_tx.try_send(Outbound::Text("over".into())).is_err(), "the forwarder took more than its credit");
        // Each message the link thread takes lets one more across, in order.
        for n in 0..QUEUE + OUTBOUND_CREDIT + 4 {
            assert!(matches!(next_within(&io), Wake::Outbound(Outbound::Text(t)) if t == n.to_string()), "message {n}");
            if n < 4 {
                queue_until(&out_tx, &mut sent, QUEUE + OUTBOUND_CREDIT + n + 1);
            }
        }
        assert!(io.next(Instant::now()).is_none());
    }

    #[test]
    fn the_stop_waker_wakes_the_link_thread() {
        let Started { io, stop_waker, .. } = started();
        stop_waker.wake();
        assert!(matches!(next_within(&io), Wake::Stop));
    }

    #[test]
    fn dropping_stops_both_threads_at_the_first_wake() {
        let Started { io, .. } = started();
        let started = Instant::now();
        drop(io);
        // The receive thread joined on the first wake datagram, not after the retries.
        assert!(started.elapsed() < STOP_WAIT * (STOP_TRIES - 1), "{:?}", started.elapsed());
    }

    #[test]
    fn a_socket_bound_to_every_interface_stops_over_loopback() {
        let Started { io, socket, .. } = started_on((Ipv4Addr::UNSPECIFIED, 0).into());
        assert!(socket.local_addr().unwrap().ip().is_unspecified());
        let started = Instant::now();
        drop(io);
        assert!(started.elapsed() < STOP_WAIT * (STOP_TRIES - 1), "{:?}", started.elapsed());
    }

    #[test]
    fn a_wake_datagram_for_a_wildcard_socket_goes_to_loopback() {
        let any: SocketAddr = "0.0.0.0:5000".parse().unwrap();
        assert_eq!(wake_address(any), "127.0.0.1:5000".parse().unwrap());
        let any6: SocketAddr = "[::]:5000".parse().unwrap();
        assert_eq!(wake_address(any6), "[::1]:5000".parse().unwrap());
        let host: SocketAddr = "192.0.2.7:5000".parse().unwrap();
        assert_eq!(wake_address(host), host);
    }
}
