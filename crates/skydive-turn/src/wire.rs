//! What carries the messages between the client and the TURN server: a UDP socket, or a TCP
//! connection cut into messages.

use std::collections::VecDeque;
use std::io::{self, ErrorKind, Read as _, Write as _};
use std::net::{Shutdown, SocketAddr, TcpStream, UdpSocket};
use std::sync::{Arc, Condvar, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use crate::stun;

/// Relayed data waiting for a TCP connection that has fallen behind: about a second of video. Beyond
/// it the oldest is dropped.
const MAX_WAITING: usize = 256 * 1024;
/// How long one write may stand still before the connection counts as lost.
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long closing waits for what is still queued (the release of the allocation).
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);
const READ_CHUNK: usize = 16 * 1024;
/// On Windows a read that times out just as data arrives can fail the connection, with an error that
/// means nothing ("Overlapped I/O operation is in progress"). So no read has a timeout there: the
/// connection does not block, and is looked at this often. (A thread that reads without a timeout
/// would not do: closing the connection does not wake it there while the server is silent.)
const POLLED: bool = cfg!(windows);
const POLL: Duration = Duration::from_millis(1);

/// The way to the server.
pub(crate) enum Wire {
    Udp(UdpSocket),
    Tcp(TcpWire),
}

impl Wire {
    /// Sends one message to the server. Over TCP it is queued: a send never waits for the network.
    pub(crate) fn send(&self, to: SocketAddr, message: Vec<u8>) -> io::Result<()> {
        match self {
            Wire::Udp(socket) => socket.send_to(&message, to).map(drop),
            Wire::Tcp(tcp) => tcp.queue.push(message),
        }
    }

    /// Waits up to `wait` for one message; `None` when none came. An error is final.
    pub(crate) fn recv(&self, buf: &mut [u8], wait: Duration) -> io::Result<Option<(usize, SocketAddr)>> {
        match self {
            Wire::Udp(socket) => match skydive_udp::recv_from(socket, buf, wait) {
                Ok(got) => Ok(Some(got)),
                // A Windows UDP socket reports an ICMP port unreachable from an earlier send as
                // ConnectionReset.
                Err(e) if quiet(&e) || e.kind() == ErrorKind::ConnectionReset => Ok(None),
                Err(e) => Err(e),
            },
            Wire::Tcp(tcp) => tcp.recv(buf, wait).inspect_err(|_| tcp.abandon()),
        }
    }
}

/// Nothing came in time.
pub(crate) fn quiet(e: &io::Error) -> bool {
    matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::Interrupted)
}

/// A TCP connection to the server, with a thread that writes what is queued (`skydive-turn-tcp`).
/// Dropping it writes what is left, for at most a second, and closes the connection.
pub(crate) struct TcpWire {
    stream: TcpStream,
    server: SocketAddr,
    /// Bytes read and not yet a whole message.
    partial: Mutex<Vec<u8>>,
    queue: Arc<Queue>,
    writer: Option<JoinHandle<()>>,
}

impl TcpWire {
    pub(crate) fn connect(server: SocketAddr, timeout: Duration) -> io::Result<TcpWire> {
        let stream = TcpStream::connect_timeout(&server, timeout)?;
        // Media goes out as it comes, not gathered into full segments.
        stream.set_nodelay(true)?;
        stream.set_write_timeout(Some(WRITE_TIMEOUT))?;
        // For the writing thread too: it shares the connection.
        stream.set_nonblocking(POLLED)?;
        let queue = Arc::new(Queue::default());
        let writer = std::thread::Builder::new().name("skydive-turn-tcp".into()).spawn({
            let (queue, mut stream) = (Arc::clone(&queue), stream.try_clone()?);
            move || {
                while let Some(message) = queue.next() {
                    if let Err(e) = if POLLED { write_polled(&mut stream, &message) } else { stream.write_all(&message) } {
                        // Part of a message may have gone out: the stream cannot be used any more.
                        tracing::warn!("TURN over TCP: write failed: {e}");
                        let _ = stream.shutdown(Shutdown::Both);
                        break;
                    }
                }
                queue.finished();
            }
        })?;
        Ok(TcpWire { stream, server, partial: Mutex::new(Vec::new()), queue, writer: Some(writer) })
    }

    pub(crate) fn local_addr(&self) -> io::Result<SocketAddr> {
        self.stream.local_addr()
    }

    /// Ends the connection both ways: once nothing can be read from the relay, nothing more is to
    /// be sent to it either.
    fn abandon(&self) {
        self.queue.abandon();
        let _ = self.stream.shutdown(Shutdown::Both);
    }

    fn recv(&self, buf: &mut [u8], wait: Duration) -> io::Result<Option<(usize, SocketAddr)>> {
        let mut partial = self.partial.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(n) = take_message(&mut partial, buf)? {
            return Ok(Some((n, self.server)));
        }
        let mut chunk = [0u8; READ_CHUNK];
        match self.read(&mut chunk, wait) {
            Ok(0) => Err(io::Error::new(ErrorKind::UnexpectedEof, "the TURN server closed the connection")),
            Ok(n) => {
                partial.extend_from_slice(&chunk[..n]);
                Ok(take_message(&mut partial, buf)?.map(|n| (n, self.server)))
            }
            Err(e) if quiet(&e) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Waits up to `wait` for some bytes; the error is a [`quiet`] one when none came.
    fn read(&self, chunk: &mut [u8], wait: Duration) -> io::Result<usize> {
        if !POLLED {
            self.stream.set_read_timeout(Some(wait))?;
            return (&self.stream).read(chunk);
        }
        let deadline = Instant::now() + wait;
        loop {
            let got = (&self.stream).read(chunk);
            let left = deadline.saturating_duration_since(Instant::now());
            if left.is_zero() || !got.as_ref().is_err_and(|e| e.kind() == ErrorKind::WouldBlock) {
                return got;
            }
            std::thread::sleep(left.min(POLL)); // a poll interval inside a deadline loop
        }
    }
}

/// `write_all` for a connection that does not block. It fails once nothing could be written for
/// [`WRITE_TIMEOUT`].
pub(crate) fn write_polled(stream: &mut TcpStream, mut data: &[u8]) -> io::Result<()> {
    let mut moved = Instant::now();
    while !data.is_empty() {
        match stream.write(data) {
            Ok(0) => return Err(ErrorKind::WriteZero.into()),
            Ok(n) => (data, moved) = (&data[n..], Instant::now()),
            Err(e) if e.kind() == ErrorKind::Interrupted => {}
            Err(e) if e.kind() == ErrorKind::WouldBlock && moved.elapsed() < WRITE_TIMEOUT => {
                std::thread::sleep(POLL); // a poll interval inside a deadline loop
            }
            Err(e) => return Err(e),
        }
    }
    Ok(())
}

impl Drop for TcpWire {
    fn drop(&mut self) {
        let _ = self.stream.set_write_timeout(Some(CLOSE_TIMEOUT));
        self.queue.close();
        if !self.queue.wait_finished(CLOSE_TIMEOUT) {
            // A write that stands still ends with the connection.
            let _ = self.stream.shutdown(Shutdown::Both);
        }
        if let Some(writer) = self.writer.take() {
            let _ = writer.join();
        }
        let _ = self.stream.shutdown(Shutdown::Both);
    }
}

/// Moves the first whole message of `stream` into `buf`.
pub(crate) fn take_message(stream: &mut Vec<u8>, buf: &mut [u8]) -> io::Result<Option<usize>> {
    let Some(len) = stun::frame_len(stream).map_err(|e| io::Error::new(ErrorKind::InvalidData, e))? else {
        return Ok(None);
    };
    if stream.len() < len {
        return Ok(None);
    }
    let n = len.min(buf.len());
    buf[..n].copy_from_slice(&stream[..n]);
    stream.drain(..len);
    Ok(Some(n))
}

/// Messages waiting for the writer.
#[derive(Default)]
struct Queue {
    state: Mutex<QueueState>,
    changed: Condvar,
}

#[derive(Default)]
struct QueueState {
    messages: VecDeque<Vec<u8>>,
    /// Bytes of relayed data waiting.
    data: usize,
    closed: bool,
    finished: bool,
}

/// Relayed data, which may be dropped; a request may not (nothing sends it again).
fn is_data(message: &[u8]) -> bool {
    stun::is_channel_data(message) || stun::is_indication(message)
}

impl Queue {
    fn state(&self) -> MutexGuard<'_, QueueState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn push(&self, message: Vec<u8>) -> io::Result<()> {
        let mut state = self.state();
        if state.finished {
            return Err(io::Error::new(ErrorKind::BrokenPipe, "the connection to the TURN server is closed"));
        }
        if is_data(&message) {
            state.data += message.len();
            while state.data > MAX_WAITING
                && let Some(at) = state.messages.iter().position(|m| is_data(m))
            {
                let dropped = state.messages.remove(at).map_or(0, |m| m.len());
                state.data -= dropped;
                tracing::debug!("TURN over TCP: the connection is behind, dropped the oldest datagram");
            }
        }
        state.messages.push_back(message);
        self.changed.notify_all();
        Ok(())
    }

    /// The next message; `None` once closed and empty.
    fn next(&self) -> Option<Vec<u8>> {
        let mut state = self.state();
        loop {
            if let Some(message) = state.messages.pop_front() {
                if is_data(&message) {
                    state.data -= message.len();
                }
                return Some(message);
            }
            if state.closed {
                return None;
            }
            state = self.changed.wait(state).unwrap_or_else(PoisonError::into_inner);
        }
    }

    fn close(&self) {
        self.state().closed = true;
        self.changed.notify_all();
    }

    /// Refuses every later message and drops those that wait.
    fn abandon(&self) {
        let mut state = self.state();
        (state.closed, state.finished, state.data) = (true, true, 0);
        state.messages.clear();
        drop(state);
        self.changed.notify_all();
    }

    fn finished(&self) {
        self.state().finished = true;
        self.changed.notify_all();
    }

    fn wait_finished(&self, limit: Duration) -> bool {
        let wait = self.changed.wait_timeout_while(self.state(), limit, |s| !s.finished);
        wait.unwrap_or_else(PoisonError::into_inner).0.finished
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn messages_come_out_whole_however_the_stream_is_cut() {
        let (first, second) = (stun::channel_data(0x4000, b"one"), stun::channel_data(0x4001, b"second"));
        let all: Vec<u8> = first.iter().chain(&second).copied().collect();
        let (mut stream, mut got, mut buf) = (Vec::new(), Vec::new(), [0u8; 64]);
        for byte in all {
            stream.push(byte);
            if let Some(n) = take_message(&mut stream, &mut buf).unwrap() {
                got.push(buf[..n].to_vec());
            }
        }
        assert_eq!(got, [first, second]);
        assert_eq!(stream, [0u8; 0]);
    }

    #[test]
    fn a_connection_that_cannot_be_read_is_not_written_to_either() {
        const WAIT: Duration = Duration::from_secs(10);
        type Break = fn(&mut TcpStream);
        let half_closed: Break = |s| s.shutdown(Shutdown::Write).unwrap();
        let malformed: Break = |s| s.write_all(&[0xFF; 32]).unwrap();
        for broken in [half_closed, malformed] {
            let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
            let wire = Wire::Tcp(TcpWire::connect(listener.local_addr().unwrap(), WAIT).unwrap());
            let (mut relay, _) = listener.accept().unwrap();
            relay.set_read_timeout(Some(WAIT)).unwrap();
            let to = relay.local_addr().unwrap();
            wire.send(to, stun::channel_data(0x4000, b"before")).unwrap();
            broken(&mut relay);
            assert!(wire.recv(&mut [0; 64], WAIT).is_err());
            let refused = wire.send(to, stun::channel_data(0x4000, b"after")).unwrap_err();
            assert_eq!(refused.kind(), ErrorKind::BrokenPipe);
            let mut got = Vec::new();
            // The connection ends, cleanly or with a reset, and nothing more came over it.
            let _ = relay.read_to_end(&mut got);
            assert!(!got.windows(5).any(|w| w == b"after"));
        }
    }

    #[test]
    fn a_wait_that_ends_in_the_middle_of_a_message_loses_nothing_of_it() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let wire = TcpWire::connect(listener.local_addr().unwrap(), Duration::from_secs(10)).unwrap();
        let (mut relay, _) = listener.accept().unwrap();
        let (message, mut buf) = (stun::channel_data(0x4000, b"in two parts"), [0; 64]);
        assert!(wire.recv(&mut buf, Duration::from_millis(1)).unwrap().is_none());
        relay.write_all(&message[..5]).unwrap();
        assert!(wire.recv(&mut buf, Duration::from_millis(20)).unwrap().is_none());
        relay.write_all(&message[5..]).unwrap();
        let deadline = Instant::now() + Duration::from_secs(10);
        let n = loop {
            assert!(Instant::now() < deadline, "the message did not come");
            if let Some((n, _)) = wire.recv(&mut buf, Duration::from_millis(5)).unwrap() {
                break n;
            }
        };
        assert_eq!(buf[..n], message);
    }

    #[test]
    fn a_message_larger_than_the_connection_holds_is_written_whole() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let mut here = TcpStream::connect(listener.local_addr().unwrap()).unwrap();
        let (mut there, _) = listener.accept().unwrap();
        here.set_nonblocking(true).unwrap();
        let data: Vec<u8> = (0..20_000_000u32).map(|n| (n % 251) as u8).collect();
        let reader = std::thread::spawn(move || {
            let mut got = Vec::new();
            there.read_to_end(&mut got).unwrap();
            got
        });
        write_polled(&mut here, &data).unwrap();
        drop(here);
        assert!(reader.join().unwrap() == data);
    }

    #[test]
    fn a_connection_to_a_silent_server_closes_while_it_is_read() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let wire = TcpWire::connect(listener.local_addr().unwrap(), Duration::from_secs(10)).unwrap();
        let (_relay, _) = listener.accept().unwrap();
        assert!(wire.recv(&mut [0; 64], Duration::from_millis(5)).unwrap().is_none());
        let (done, closed) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            drop(wire);
            done.send(()).unwrap();
        });
        closed.recv_timeout(Duration::from_secs(10)).unwrap();
    }

    #[test]
    fn a_queue_that_falls_behind_drops_the_oldest_data_and_never_a_request() {
        let queue = Queue::default();
        let request = stun::Builder::new(stun::Class::Request, stun::REFRESH, stun::new_txid()).finish();
        queue.push(request.clone()).unwrap();
        let data = |n: u8| stun::channel_data(0x4000, &vec![n; 60_000]);
        for n in 0..6 {
            queue.push(data(n)).unwrap();
        }
        queue.close();
        let left: Vec<_> = std::iter::from_fn(|| queue.next()).collect();
        assert_eq!(left.len(), 5, "the request and the newest four pictures' worth");
        assert_eq!((&left[0], &left[1], &left[4]), (&request, &data(2), &data(5)));
        queue.finished();
        assert_eq!(queue.push(data(9)).unwrap_err().kind(), ErrorKind::BrokenPipe);
    }
}
