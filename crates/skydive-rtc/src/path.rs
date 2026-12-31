//! Where a peer's datagrams go: a plain UDP socket here, a TURN relay elsewhere.

use std::io::{self, ErrorKind};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::time::{Duration, Instant};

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

/// Windows can lose a datagram that arrives just as a receive times out: on a busy machine, one in some hundred
/// timeouts did. So no receive has a timeout there. The socket does not block, and is looked at this often.
const POLLED: bool = cfg!(windows);
const POLL: Duration = Duration::from_millis(1);

/// Stands for a link-local socket address in ICE: an address for documentation (RFC 5737), which no
/// network routes, so nothing meant for it can reach anybody.
const STAND_IN: Ipv4Addr = Ipv4Addr::new(192, 0, 2, 1);

/// The address ICE knows a socket on `local` by: its own, but for an IPv4 link-local one. Some
/// container hosts give nothing else and translate it on the way out, and ICE takes no such
/// candidate; without one for the socket it also drops every check that arrives there.
fn ice_addr(local: SocketAddr) -> SocketAddr {
    match local.ip() {
        IpAddr::V4(ip) if ip.is_link_local() => SocketAddr::new(STAND_IN.into(), local.port()),
        _ => local,
    }
}

/// A UDP socket on one interface address, offered as a host candidate, plus a server-reflexive
/// candidate (its public address behind a NAT) when [`UdpPath::bind_with_stun`] learnt one.
pub struct UdpPath {
    socket: UdpSocket,
    local: SocketAddr,
    /// What ICE knows the socket by ([`ice_addr`]).
    ice: SocketAddr,
    reflexive: Option<SocketAddr>,
    read_timeout: Option<Duration>,
}

impl UdpPath {
    /// Binds a UDP socket on `host` (any free port). `host` must be a concrete address (such as
    /// 127.0.0.1 or the default route's interface address): an unspecified one makes no candidate.
    pub fn bind(host: IpAddr) -> io::Result<UdpPath> {
        let path = Self::open(host)?;
        path.socket.set_nonblocking(POLLED)?;
        Ok(path)
    }

    /// [`UdpPath::bind`] with a socket that still blocks.
    fn open(host: IpAddr) -> io::Result<UdpPath> {
        let socket = UdpSocket::bind(SocketAddr::new(host, 0))?;
        let local = socket.local_addr()?;
        Ok(UdpPath { socket, local, ice: ice_addr(local), reflexive: None, read_timeout: None })
    }

    /// This path as if its socket had the address `ip`.
    #[cfg(test)]
    pub(crate) fn pretend_on(mut self, ip: Ipv4Addr) -> UdpPath {
        self.ice = ice_addr(SocketAddr::new(ip.into(), self.local.port()));
        self
    }

    #[cfg(test)]
    pub(crate) fn set_reflexive(&mut self, mapped: SocketAddr) {
        self.reflexive = Some(mapped);
    }

    /// [`UdpPath::bind`], then asks the STUN `servers` in turn (each for up to `timeout`) for the
    /// socket's public address, offered as a server-reflexive candidate. A signalling channel
    /// without trickle ICE needs it in the offer: the far side behind its own NAT cannot reach a
    /// private host address. No answer from any server is not an error: the path then has only
    /// its host candidate. Servers of the other IP family than `host` are skipped.
    pub fn bind_with_stun(host: IpAddr, servers: &[SocketAddr], timeout: Duration) -> io::Result<UdpPath> {
        let mut path = Self::open(host)?;
        for server in servers.iter().filter(|s| s.is_ipv4() == host.is_ipv4()) {
            match crate::stun::query(&path.socket, *server, timeout) {
                Ok(Some(mapped)) => {
                    path.reflexive = (mapped != path.local).then_some(mapped);
                    break;
                }
                Ok(None) => tracing::warn!(server = %server, "skydive-rtc: no STUN answer"),
                Err(e) => tracing::warn!(server = %server, "skydive-rtc: STUN failed: {e}"),
            }
        }
        // `query` changed the read timeout.
        path.socket.set_read_timeout(None)?;
        path.socket.set_nonblocking(POLLED)?;
        Ok(path)
    }

    /// The public address a STUN server saw, when one answered and it differs from the host
    /// address.
    #[must_use]
    pub fn reflexive_addr(&self) -> Option<SocketAddr> {
        self.reflexive
    }

    /// The socket's address: the host candidate, unless it is an IPv4 link-local one, which
    /// 192.0.2.1 stands for there.
    #[must_use]
    pub fn local_addr(&self) -> SocketAddr {
        self.local
    }

    /// Waits up to `timeout` for a datagram; the error says so when none came.
    fn wait(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<(usize, SocketAddr)> {
        if POLLED {
            let deadline = Instant::now() + timeout;
            loop {
                let got = self.socket.recv_from(buf);
                let left = deadline.saturating_duration_since(Instant::now());
                if left.is_zero() || !got.as_ref().is_err_and(|e| e.kind() == ErrorKind::WouldBlock) {
                    return got;
                }
                std::thread::sleep(left.min(POLL)); // a poll interval inside a deadline loop
            }
        }
        // A zero timeout means "block forever" to the socket.
        let timeout = timeout.max(Duration::from_millis(1));
        if self.read_timeout != Some(timeout) {
            self.socket.set_read_timeout(Some(timeout))?;
            self.read_timeout = Some(timeout);
        }
        self.socket.recv_from(buf)
    }
}

impl PacketPath for UdpPath {
    fn candidates(&self) -> Vec<Candidate> {
        let mut out = Vec::new();
        match Candidate::host(self.ice, "udp") {
            Ok(candidate) => out.push(candidate),
            Err(e) => tracing::warn!(address = %self.local, "skydive-rtc: no host candidate: {e}"),
        }
        // str0m sends a server-reflexive candidate's checks from its base, this socket.
        if let Some(mapped) = self.reflexive {
            match Candidate::server_reflexive(mapped, self.ice, "udp") {
                Ok(candidate) => out.push(candidate),
                Err(e) => tracing::warn!(address = %mapped, "skydive-rtc: no server-reflexive candidate: {e}"),
            }
        }
        out
    }

    fn send(&mut self, _from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        self.socket.send_to(data, to).map(|_| ())
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        match self.wait(buf, timeout) {
            Ok((n, source)) => Ok(Some((source, self.ice, n))),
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_datagram_is_waited_for_no_longer_than_asked() {
        let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
        let (mut here, mut there) = (UdpPath::bind(host).unwrap(), UdpPath::bind_with_stun(host, &[], Duration::ZERO).unwrap());
        let mut buf = [0; 100];
        for path in [&mut here, &mut there] {
            let began = Instant::now();
            assert!(path.recv(&mut buf, Duration::from_millis(30)).unwrap().is_none());
            assert!(began.elapsed() >= Duration::from_millis(25), "{:?}", began.elapsed());
        }
        let (from, to) = (there.local_addr(), here.local_addr());
        let sender = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50)); // the other side waits by now, or finds it there
            there.send(from, to, b"hello").unwrap();
        });
        assert_eq!(here.recv(&mut buf, Duration::from_secs(20)).unwrap(), Some((from, to, 5)));
        assert_eq!(&buf[..5], b"hello");
        sender.join().unwrap();
    }

    #[test]
    fn only_a_link_local_ipv4_address_gets_a_stand_in() {
        let ice = |a: &str| ice_addr(a.parse().unwrap()).to_string();
        assert_eq!(ice("169.254.8.1:4000"), "192.0.2.1:4000");
        for own in ["10.0.0.7:4000", "127.0.0.1:4000", "[fd00::7]:4000"] {
            assert_eq!(ice(own), own);
        }
    }
}
