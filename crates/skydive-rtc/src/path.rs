//! Where a peer's datagrams go: a plain UDP socket here, a TURN relay elsewhere.

use std::io::{self, ErrorKind};
use std::net::{IpAddr, SocketAddr, UdpSocket};
use std::time::Duration;

use str0m::Candidate;

/// The datagram path of one peer. The network thread owns it: `send` and `recv` are never called
/// at the same time.
///
/// Addresses are the ones str0m uses: `send`'s `from` is the local candidate's address the
/// datagram leaves from (for a relayed candidate, the relayed address on the TURN server), and
/// `recv` returns `(source, destination, len)` where `destination` is the local candidate's
/// address it arrived at (for a relayed candidate, again the relayed address).
pub trait PacketPath: Send + 'static {
    /// The local ICE candidates of this path, added to the SDP.
    fn candidates(&self) -> Vec<Candidate>;
    /// Sends one datagram.
    fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()>;
    /// Waits up to `timeout` for one datagram. `Ok(None)` when none came; an error ends the
    /// session.
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>>;
}

/// A UDP socket on one interface address, offered as one host candidate.
pub struct UdpPath {
    socket: UdpSocket,
    local: SocketAddr,
    read_timeout: Option<Duration>,
}

impl UdpPath {
    /// Binds a UDP socket on `host` (any free port). `host` must be a concrete address (such as
    /// 127.0.0.1 or the default route's interface address): an unspecified one makes no candidate.
    pub fn bind(host: IpAddr) -> io::Result<UdpPath> {
        let socket = UdpSocket::bind(SocketAddr::new(host, 0))?;
        let local = socket.local_addr()?;
        Ok(UdpPath { socket, local, read_timeout: None })
    }

    /// The socket's address: the host candidate.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }
}

impl PacketPath for UdpPath {
    fn candidates(&self) -> Vec<Candidate> {
        match Candidate::host(self.local, "udp") {
            Ok(candidate) => vec![candidate],
            Err(e) => {
                tracing::warn!(address = %self.local, "skydive-rtc: no host candidate: {e}");
                Vec::new()
            }
        }
    }

    fn send(&mut self, _from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        self.socket.send_to(data, to).map(|_| ())
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        // A zero timeout means "block forever" to the socket.
        let timeout = timeout.max(Duration::from_millis(1));
        if self.read_timeout != Some(timeout) {
            self.socket.set_read_timeout(Some(timeout))?;
            self.read_timeout = Some(timeout);
        }
        match self.socket.recv_from(buf) {
            Ok((n, source)) => Ok(Some((source, self.local, n))),
            // Windows reports an ICMP port unreachable from an earlier send as a reset on the next
            // receive: the peer is gone or not there yet, which ICE finds out by itself.
            Err(e)
                if matches!(
                    e.kind(),
                    ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset | ErrorKind::Interrupted
                ) =>
            {
                Ok(None)
            }
            Err(e) => Err(e),
        }
    }
}
