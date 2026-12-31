//! An in-process fake TURN server for tests (feature `test-util`).
//!
//! [`FakeTurn`] is the sans-IO core: feed it client datagrams and peer datagrams, it answers with at
//! most one datagram each. It implements the subset the client speaks: long-term credentials (401 with
//! REALM and NONCE, 438 Stale Nonce on demand), Allocate, Refresh, `CreatePermission`, `ChannelBind`, Send
//! and Data indications and `ChannelData`. It does not expire anything on its own (it has no clock).
//!
//! [`FakeTurnServer`] runs a `FakeTurn` on a real UDP socket (or a TCP listener) on 127.0.0.1 in a
//! thread, with one UDP relay socket per allocation.

use std::collections::{HashMap, HashSet, VecDeque};
use std::io::{self, Read as _};
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpListener, TcpStream, UdpSocket};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::thread::JoinHandle;
use std::time::Duration;

use crate::stun::{self, Builder, Class, Message};
use crate::wire::{quiet, take_message, write_polled};

/// How many requests of each kind the fake has seen (after authentication passed or not).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct FakeStats {
    pub allocates: u32,
    pub refreshes: u32,
    pub permissions: u32,
    pub channel_binds: u32,
    /// Send indications relayed to a peer.
    pub sends: u32,
    /// `ChannelData` messages relayed to a peer.
    pub channel_datas: u32,
    /// Data indications sent to the client.
    pub data_indications: u32,
    /// `ChannelData` messages sent to the client.
    pub channel_datas_to_client: u32,
}

/// One datagram the fake wants sent.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum FakeOutput {
    /// From the server address to a client.
    ToClient { client: SocketAddr, data: Vec<u8> },
    /// From a relayed address to a peer.
    ToPeer { relay: SocketAddr, peer: SocketAddr, data: Vec<u8> },
}

#[derive(Debug)]
struct Allocation {
    relayed: SocketAddr,
    allocate_txid: [u8; 12],
    permissions: HashSet<IpAddr>,
    channels: HashMap<u16, SocketAddr>,
}

/// The sans-IO fake TURN server.
pub struct FakeTurn {
    username: String,
    password: String,
    realm: String,
    nonce: String,
    nonce_counter: u32,
    /// Answer the next authenticated request with 438 Stale Nonce and a fresh nonce.
    pub stale_nonce_next: bool,
    /// The LIFETIME granted to allocations, in seconds (default 600).
    pub lifetime: u32,
    /// Request counters.
    pub stats: FakeStats,
    spare_relays: VecDeque<SocketAddr>,
    next_auto_port: u16,
    allocations: HashMap<SocketAddr, Allocation>,
}

impl std::fmt::Debug for FakeTurn {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeTurn")
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("realm", &self.realm)
            .field("lifetime", &self.lifetime)
            .field("stats", &self.stats)
            .field("allocations", &self.allocations.len())
            .finish_non_exhaustive()
    }
}

impl FakeTurn {
    pub fn new(username: impl Into<String>, password: impl Into<String>) -> FakeTurn {
        FakeTurn {
            username: username.into(),
            password: password.into(),
            realm: "fake.skydive".into(),
            nonce: "nonce-0".into(),
            nonce_counter: 0,
            stale_nonce_next: false,
            lifetime: 600,
            stats: FakeStats::default(),
            spare_relays: VecDeque::new(),
            next_auto_port: 49152,
            allocations: HashMap::new(),
        }
    }

    /// The realm the fake challenges with.
    #[must_use]
    pub fn realm(&self) -> &str {
        &self.realm
    }

    /// Offers an address for the next allocation's relay. Without one, allocations get addresses
    /// from 203.0.113.1 (TEST-NET-3) with increasing ports.
    pub fn add_relay_addr(&mut self, addr: SocketAddr) {
        self.spare_relays.push_back(addr);
    }

    /// Relay addresses offered and not yet used.
    #[must_use]
    pub fn spare_relays(&self) -> usize {
        self.spare_relays.len()
    }

    /// The relayed address of `client`'s allocation.
    #[must_use]
    pub fn relayed_addr(&self, client: SocketAddr) -> Option<SocketAddr> {
        self.allocations.get(&client).map(|a| a.relayed)
    }

    /// Whether `client`'s allocation has a permission for `peer`.
    #[must_use]
    pub fn has_permission(&self, client: SocketAddr, peer: IpAddr) -> bool {
        self.allocations.get(&client).is_some_and(|a| a.permissions.contains(&peer))
    }

    fn rotate_nonce(&mut self) {
        self.nonce_counter = self.nonce_counter.wrapping_add(1);
        self.nonce = format!("nonce-{}", self.nonce_counter);
    }

    fn key(&self) -> [u8; 16] {
        stun::long_term_key(&self.username, &self.realm, &self.password)
    }

    fn error(&self, method: u16, txid: [u8; 12], code: u16, reason: &str, challenge: bool) -> Vec<u8> {
        let mut b = Builder::new(Class::Error, method, txid);
        b.error_code(code, reason);
        if challenge {
            b.attr(stun::REALM, self.realm.as_bytes()).attr(stun::NONCE, self.nonce.as_bytes());
        }
        b.fingerprint().finish()
    }

    fn success(&self, mut b: Builder) -> Vec<u8> {
        b.integrity(&self.key()).fingerprint().finish()
    }

    /// Handles one datagram from `client` to the server address.
    pub fn handle_client(&mut self, client: SocketAddr, data: &[u8]) -> Option<FakeOutput> {
        if stun::is_channel_data(data) {
            let (channel, payload) = stun::parse_channel_data(data).ok()?;
            let alloc = self.allocations.get(&client)?;
            let peer = *alloc.channels.get(&channel)?;
            if !alloc.permissions.contains(&peer.ip()) {
                return None;
            }
            self.stats.channel_datas += 1;
            return Some(FakeOutput::ToPeer { relay: alloc.relayed, peer, data: payload.to_vec() });
        }
        let msg = Message::decode(data).ok()?;
        match msg.class {
            Class::Indication if msg.method == stun::SEND => {
                let peer = msg.xor_addr(stun::XOR_PEER_ADDRESS)?.ok()?;
                let payload = msg.get(stun::DATA)?;
                let alloc = self.allocations.get(&client)?;
                if !alloc.permissions.contains(&peer.ip()) {
                    return None;
                }
                self.stats.sends += 1;
                Some(FakeOutput::ToPeer { relay: alloc.relayed, peer, data: payload.to_vec() })
            }
            Class::Request => {
                let reply = self.handle_request(client, &msg);
                Some(FakeOutput::ToClient { client, data: reply })
            }
            _ => None,
        }
    }

    fn handle_request(&mut self, client: SocketAddr, msg: &Message<'_>) -> Vec<u8> {
        let (method, txid) = (msg.method, msg.txid);
        match method {
            stun::ALLOCATE => self.stats.allocates += 1,
            stun::REFRESH => self.stats.refreshes += 1,
            stun::CREATE_PERMISSION => self.stats.permissions += 1,
            stun::CHANNEL_BIND => self.stats.channel_binds += 1,
            _ => return self.error(method, txid, 400, "Bad Request", false),
        }
        if !msg.has_integrity() {
            return self.error(method, txid, 401, "Unauthorized", true);
        }
        if msg.string(stun::USERNAME).as_deref() != Some(&self.username) || msg.string(stun::REALM).as_deref() != Some(&self.realm) {
            return self.error(method, txid, 401, "Unauthorized", true);
        }
        if msg.string(stun::NONCE).as_deref() != Some(&self.nonce) {
            return self.error(method, txid, 438, "Stale Nonce", true);
        }
        if !msg.verify_integrity(&self.key()) {
            return self.error(method, txid, 401, "Unauthorized", true);
        }
        if self.stale_nonce_next {
            self.stale_nonce_next = false;
            self.rotate_nonce();
            return self.error(method, txid, 438, "Stale Nonce", true);
        }
        match method {
            stun::ALLOCATE => self.allocate(client, msg),
            stun::REFRESH => self.refresh(client, msg),
            stun::CREATE_PERMISSION => self.create_permission(client, msg),
            _ => self.channel_bind(client, msg),
        }
    }

    fn allocate(&mut self, client: SocketAddr, msg: &Message<'_>) -> Vec<u8> {
        let txid = msg.txid;
        if let Some(alloc) = self.allocations.get(&client) {
            if alloc.allocate_txid != txid {
                return self.error(stun::ALLOCATE, txid, 437, "Allocation Mismatch", false);
            }
            // A retransmission of the request that made it: answer it again.
            let relayed = alloc.relayed;
            return self.allocate_success(client, txid, relayed);
        }
        if msg.get(stun::REQUESTED_TRANSPORT).and_then(|v| v.first().copied()) != Some(stun::TRANSPORT_UDP) {
            return self.error(stun::ALLOCATE, txid, 442, "Unsupported Transport Protocol", false);
        }
        let relayed = self.spare_relays.pop_front().unwrap_or_else(|| {
            let port = self.next_auto_port;
            self.next_auto_port = self.next_auto_port.wrapping_add(1);
            SocketAddr::new(IpAddr::V4(Ipv4Addr::new(203, 0, 113, 1)), port)
        });
        self.allocations.insert(client, Allocation { relayed, allocate_txid: txid, permissions: HashSet::new(), channels: HashMap::new() });
        self.allocate_success(client, txid, relayed)
    }

    fn allocate_success(&self, client: SocketAddr, txid: [u8; 12], relayed: SocketAddr) -> Vec<u8> {
        let mut b = Builder::new(Class::Success, stun::ALLOCATE, txid);
        b.xor_addr(stun::XOR_RELAYED_ADDRESS, relayed).xor_addr(stun::XOR_MAPPED_ADDRESS, client).u32_attr(stun::LIFETIME, self.lifetime);
        self.success(b)
    }

    fn refresh(&mut self, client: SocketAddr, msg: &Message<'_>) -> Vec<u8> {
        let txid = msg.txid;
        if !self.allocations.contains_key(&client) {
            return self.error(stun::REFRESH, txid, 437, "Allocation Mismatch", false);
        }
        let requested = msg.u32_attr(stun::LIFETIME).unwrap_or(self.lifetime);
        let granted = requested.min(self.lifetime);
        if granted == 0 {
            self.allocations.remove(&client);
        }
        let mut b = Builder::new(Class::Success, stun::REFRESH, txid);
        b.u32_attr(stun::LIFETIME, granted);
        self.success(b)
    }

    fn create_permission(&mut self, client: SocketAddr, msg: &Message<'_>) -> Vec<u8> {
        let txid = msg.txid;
        let Some(Ok(peer)) = msg.xor_addr(stun::XOR_PEER_ADDRESS) else {
            return self.error(stun::CREATE_PERMISSION, txid, 400, "Bad Request", false);
        };
        let Some(alloc) = self.allocations.get_mut(&client) else {
            return self.error(stun::CREATE_PERMISSION, txid, 437, "Allocation Mismatch", false);
        };
        alloc.permissions.insert(peer.ip());
        self.success(Builder::new(Class::Success, stun::CREATE_PERMISSION, txid))
    }

    fn channel_bind(&mut self, client: SocketAddr, msg: &Message<'_>) -> Vec<u8> {
        let txid = msg.txid;
        let number = msg.get(stun::CHANNEL_NUMBER).filter(|v| v.len() == 4).map(|v| u16::from_be_bytes([v[0], v[1]]));
        let (Some(number), Some(Ok(peer))) = (number, msg.xor_addr(stun::XOR_PEER_ADDRESS)) else {
            return self.error(stun::CHANNEL_BIND, txid, 400, "Bad Request", false);
        };
        let Some(alloc) = self.allocations.get_mut(&client) else {
            return self.error(stun::CHANNEL_BIND, txid, 437, "Allocation Mismatch", false);
        };
        let conflict =
            alloc.channels.get(&number).is_some_and(|p| *p != peer) || alloc.channels.iter().any(|(n, p)| *p == peer && *n != number);
        if !(0x4000..=0x4FFF).contains(&number) || conflict {
            return self.error(stun::CHANNEL_BIND, txid, 400, "Bad Request", false);
        }
        alloc.channels.insert(number, peer);
        alloc.permissions.insert(peer.ip());
        self.success(Builder::new(Class::Success, stun::CHANNEL_BIND, txid))
    }

    /// Handles one datagram from `peer` to the relayed address `relay`.
    pub fn handle_peer(&mut self, relay: SocketAddr, peer: SocketAddr, data: &[u8]) -> Option<FakeOutput> {
        let (client, alloc) = self.allocations.iter().find(|(_, a)| a.relayed == relay)?;
        if !alloc.permissions.contains(&peer.ip()) {
            return None;
        }
        let client = *client;
        if let Some((number, _)) = alloc.channels.iter().find(|(_, p)| **p == peer) {
            let framed = stun::channel_data(*number, data);
            self.stats.channel_datas_to_client += 1;
            return Some(FakeOutput::ToClient { client, data: framed });
        }
        let mut b = Builder::new(Class::Indication, stun::DATA_IND, stun::new_txid());
        b.xor_addr(stun::XOR_PEER_ADDRESS, peer).attr(stun::DATA, data);
        self.stats.data_indications += 1;
        Some(FakeOutput::ToClient { client, data: b.finish() })
    }
}

/// A [`FakeTurn`] on a real socket on 127.0.0.1, served by a thread that stops and is joined on
/// drop.
pub struct FakeTurnServer {
    addr: SocketAddr,
    core: Arc<Mutex<FakeTurn>>,
    stop: Arc<AtomicBool>,
    hang_up: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl std::fmt::Debug for FakeTurnServer {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("FakeTurnServer").field("addr", &self.addr).finish_non_exhaustive()
    }
}

impl FakeTurnServer {
    /// Binds 127.0.0.1:0 and starts serving. Panics if the loopback socket cannot be bound (a test
    /// helper: there is nothing useful a test could do instead).
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn spawn(username: impl Into<String>, password: impl Into<String>) -> FakeTurnServer {
        FakeTurnServer::try_spawn(username, password).expect("bind the fake TURN server on 127.0.0.1")
    }

    /// Like [`FakeTurnServer::spawn`], returning the bind error.
    pub fn try_spawn(username: impl Into<String>, password: impl Into<String>) -> io::Result<FakeTurnServer> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0))?;
        let addr = socket.local_addr()?;
        FakeTurnServer::run(addr, Front::Udp(socket), FakeTurn::new(username, password))
    }

    /// [`FakeTurnServer::spawn`] for clients that connect over TCP, and only over TCP.
    #[must_use]
    #[allow(clippy::expect_used)]
    pub fn spawn_tcp(username: impl Into<String>, password: impl Into<String>) -> FakeTurnServer {
        FakeTurnServer::try_spawn_tcp(username, password).expect("listen for the fake TURN server on 127.0.0.1")
    }

    /// Like [`FakeTurnServer::spawn_tcp`], returning the bind error.
    pub fn try_spawn_tcp(username: impl Into<String>, password: impl Into<String>) -> io::Result<FakeTurnServer> {
        FakeTurnServer::try_spawn_tcp_on(Ipv4Addr::LOCALHOST.into(), username, password)
    }

    /// Like [`FakeTurnServer::try_spawn_tcp`], listening on `address`. The addresses it gives out
    /// stay on 127.0.0.1.
    pub fn try_spawn_tcp_on(address: IpAddr, username: impl Into<String>, password: impl Into<String>) -> io::Result<FakeTurnServer> {
        let listener = TcpListener::bind((address, 0))?;
        listener.set_nonblocking(true)?;
        let addr = listener.local_addr()?;
        FakeTurnServer::run(addr, Front::Tcp { listener, clients: HashMap::new() }, FakeTurn::new(username, password))
    }

    fn run(addr: SocketAddr, front: Front, core: FakeTurn) -> io::Result<FakeTurnServer> {
        let core = Arc::new(Mutex::new(core));
        let stop = Arc::new(AtomicBool::new(false));
        let hang_up = Arc::new(AtomicBool::new(false));
        let thread = std::thread::Builder::new().name("fake-turn".into()).spawn({
            let (core, stop, hang_up) = (Arc::clone(&core), Arc::clone(&stop), Arc::clone(&hang_up));
            move || serve(front, &core, &stop, &hang_up)
        })?;
        Ok(FakeTurnServer { addr, core, stop, hang_up, thread: Some(thread) })
    }

    /// The server address clients send to.
    #[must_use]
    pub fn addr(&self) -> SocketAddr {
        self.addr
    }

    /// Closes every TCP connection, as a relay that restarts does (nothing over UDP).
    pub fn hang_up(&self) {
        self.hang_up.store(true, Ordering::Relaxed);
    }

    /// The core, to read stats or set knobs (`stale_nonce_next`, `lifetime`).
    pub fn core(&self) -> MutexGuard<'_, FakeTurn> {
        self.core.lock().unwrap_or_else(PoisonError::into_inner)
    }
}

impl Drop for FakeTurnServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn transient(e: &io::Error) -> bool {
    // A Windows UDP socket reports an ICMP port unreachable from an earlier send as ConnectionReset.
    matches!(e.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut | io::ErrorKind::ConnectionReset | io::ErrorKind::Interrupted)
}

/// Where clients reach the fake.
enum Front {
    Udp(UdpSocket),
    /// The connections by client address, each with its bytes not yet a whole message.
    Tcp {
        listener: TcpListener,
        clients: HashMap<SocketAddr, (TcpStream, Vec<u8>)>,
    },
}

impl Front {
    /// What clients sent since the last call; waits a millisecond or two for something.
    fn recv(&mut self, buf: &mut [u8]) -> io::Result<Vec<(SocketAddr, Vec<u8>)>> {
        match self {
            Front::Udp(socket) => match skydive_udp::recv_from(socket, buf, Duration::from_millis(2)) {
                Ok((n, from)) => Ok(vec![(from, buf[..n].to_vec())]),
                Err(e) if transient(&e) => Ok(Vec::new()),
                Err(e) => Err(e),
            },
            Front::Tcp { listener, clients } => {
                while let Ok((stream, from)) = listener.accept() {
                    // No read timeout: on Windows one can fail the connection (see `wire::POLLED`).
                    stream.set_nonblocking(true)?;
                    stream.set_nodelay(true)?;
                    clients.insert(from, (stream, Vec::new()));
                }
                let mut got = Vec::new();
                clients.retain(|from, (stream, partial)| {
                    match stream.read(buf) {
                        Ok(0) => return false,
                        Ok(n) => partial.extend_from_slice(&buf[..n]),
                        Err(e) if quiet(&e) => {}
                        Err(_) => return false,
                    }
                    loop {
                        match take_message(partial, buf) {
                            Ok(Some(n)) => got.push((*from, buf[..n].to_vec())),
                            Ok(None) => return true,
                            Err(_) => return false,
                        }
                    }
                });
                if got.is_empty() {
                    std::thread::sleep(Duration::from_millis(1)); // the interval at which the sockets are looked at
                }
                Ok(got)
            }
        }
    }

    fn send(&mut self, client: SocketAddr, data: &[u8]) -> io::Result<usize> {
        match self {
            Front::Udp(socket) => socket.send_to(data, client),
            Front::Tcp { clients, .. } => match clients.get_mut(&client) {
                Some((stream, _)) => write_polled(stream, data).map(|()| data.len()),
                None => Ok(0),
            },
        }
    }
}

fn serve(mut front: Front, core: &Mutex<FakeTurn>, stop: &AtomicBool, hang_up: &AtomicBool) {
    let lock = || core.lock().unwrap_or_else(PoisonError::into_inner);
    let mut relays: HashMap<SocketAddr, UdpSocket> = HashMap::new();
    let mut buf = vec![0u8; 65536];
    while !stop.load(Ordering::Relaxed) {
        if lock().spare_relays() == 0 {
            match UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).and_then(|s| s.set_nonblocking(true).map(|()| s)) {
                Ok(relay) => {
                    if let Ok(addr) = relay.local_addr() {
                        lock().add_relay_addr(addr);
                        relays.insert(addr, relay);
                    }
                }
                Err(e) => tracing::warn!("fake TURN: cannot bind a relay socket: {e}"),
            }
        }
        if hang_up.swap(false, Ordering::Relaxed)
            && let Front::Tcp { clients, .. } = &mut front
        {
            clients.clear();
        }
        let mut outputs = Vec::new();
        match front.recv(&mut buf) {
            Ok(got) => outputs.extend(got.iter().filter_map(|(from, data)| lock().handle_client(*from, data))),
            Err(e) => {
                tracing::warn!("fake TURN: server socket failed: {e}");
                return;
            }
        }
        for (relay_addr, relay) in &relays {
            loop {
                match relay.recv_from(&mut buf) {
                    Ok((n, from)) => outputs.extend(lock().handle_peer(*relay_addr, from, &buf[..n])),
                    Err(e) if e.kind() == io::ErrorKind::ConnectionReset => {}
                    Err(_) => break,
                }
            }
        }
        for output in outputs {
            let sent = match output {
                FakeOutput::ToClient { client, data } => front.send(client, &data),
                FakeOutput::ToPeer { relay, peer, data } => match relays.get(&relay) {
                    Some(r) => r.send_to(&data, peer),
                    None => Ok(0),
                },
            };
            if let Err(e) = sent {
                tracing::debug!("fake TURN: send failed: {e}");
            }
        }
    }
}
