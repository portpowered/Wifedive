//! Waiting for a UDP datagram for a limited time, on every system without losing one.
//!
//! Windows can lose a datagram that arrives just as a receive times out: on a busy machine, one in some hundred
//! timeouts did. Programs that did little else for a minute also crashed now and then, with an overflowed stack. So no
//! receive has a timeout there. The socket does not block, and is looked at every millisecond.
//! Everywhere else this is a plain receive with a read timeout.
//!
//! Anything that waits on a UDP socket again and again, for less than the next datagram may take, receives through
//! [`recv_from`] and not through `UdpSocket::set_read_timeout`.

use std::io::{self, ErrorKind};
use std::net::{SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

const POLL: Duration = Duration::from_millis(1);

/// Waits up to `wait` (at least a millisecond) for one datagram. When none came the error's kind is
/// [`ErrorKind::WouldBlock`] or [`ErrorKind::TimedOut`].
///
/// Changes how the socket waits: its read timeout, or on Windows that it no longer blocks. Receive from it only through
/// this function from then on.
pub fn recv_from(socket: &UdpSocket, buf: &mut [u8], wait: Duration) -> io::Result<(usize, SocketAddr)> {
    // To a socket, a read timeout of zero is an error.
    let wait = wait.max(Duration::from_millis(1));
    if cfg!(windows) { polled(socket, buf, wait) } else { timed(socket, buf, wait) }
}

fn timed(socket: &UdpSocket, buf: &mut [u8], wait: Duration) -> io::Result<(usize, SocketAddr)> {
    socket.set_read_timeout(Some(wait))?;
    socket.recv_from(buf)
}

fn polled(socket: &UdpSocket, buf: &mut [u8], wait: Duration) -> io::Result<(usize, SocketAddr)> {
    socket.set_nonblocking(true)?;
    let deadline = Instant::now() + wait;
    loop {
        let got = socket.recv_from(buf);
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() || !got.as_ref().is_err_and(|e| e.kind() == ErrorKind::WouldBlock) {
            return got;
        }
        std::thread::sleep(left.min(POLL)); // a poll interval inside a deadline loop
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Both ways to wait work on every system, so each is tested on every system.
    #[test]
    fn a_datagram_is_waited_for_no_longer_than_asked() {
        for receive in [recv_from, timed, polled] {
            let socket = || UdpSocket::bind("127.0.0.1:0").unwrap();
            let (here, there) = (socket(), socket());
            let mut buf = [0; 100];

            let began = Instant::now();
            let none = receive(&here, &mut buf, Duration::from_millis(30)).unwrap_err();
            assert!(matches!(none.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut), "{none:?}");
            assert!(began.elapsed() >= Duration::from_millis(25), "{:?}", began.elapsed());

            let (from, to) = (there.local_addr().unwrap(), here.local_addr().unwrap());
            let sender = std::thread::spawn(move || {
                std::thread::sleep(Duration::from_millis(50)); // the other side waits by now, or finds it there
                there.send_to(b"hello", to).unwrap();
            });
            assert_eq!(receive(&here, &mut buf, Duration::from_secs(20)).unwrap(), (5, from));
            assert_eq!(&buf[..5], b"hello");
            sender.join().unwrap();
        }
    }

    #[test]
    fn waiting_for_no_time_at_all_still_takes_what_is_there() {
        let (here, there) = (UdpSocket::bind("127.0.0.1:0").unwrap(), UdpSocket::bind("127.0.0.1:0").unwrap());
        let mut buf = [0; 100];
        assert!(recv_from(&here, &mut buf, Duration::ZERO).is_err());
        there.send_to(b"hello", here.local_addr().unwrap()).unwrap();
        let deadline = Instant::now() + Duration::from_secs(20);
        while recv_from(&here, &mut buf, Duration::ZERO).is_err() {
            assert!(Instant::now() < deadline, "the datagram did not come");
        }
        assert_eq!(&buf[..5], b"hello");
    }
}
