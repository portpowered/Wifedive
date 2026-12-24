//! The sans-IO TURN client state machine.

use std::collections::{HashMap, VecDeque};
use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use crate::TurnError;
use crate::stun::{self, Builder, Class, Message};

/// RFC 5389 initial retransmission timeout.
const RTO: Duration = Duration::from_millis(500);
/// RFC 5389 Rc: transmissions per request.
const MAX_TRANSMITS: u32 = 7;
/// RFC 5389 Rm: the wait after the last transmission, in units of the initial RTO.
const LAST_WAIT: u32 = 16;
/// RFC 5389 Ti: how long a request over a reliable transport waits for its one answer.
const RELIABLE_WAIT: Duration = Duration::from_millis(39_500);
/// The allocation lifetime asked for, in seconds (RFC 8656 default).
const DEFAULT_LIFETIME: u32 = 600;
/// Permissions last 300 s and channels 600 s; both are refreshed after 240 s.
const PERMISSION_REFRESH: Duration = Duration::from_secs(240);
const CHANNEL_REFRESH: Duration = Duration::from_secs(240);
/// How many 438 (or new-nonce 401) answers one request may get before it fails.
const MAX_NONCE_RETRIES: u8 = 3;
const CHANNEL_FIRST: u16 = 0x4000;
const CHANNEL_LAST: u16 = 0x4FFF;
/// Largest application datagram `send_to` takes (a Send indication must fit a UDP datagram).
const MAX_DATA: usize = 65_000;

/// What the client tells its owner.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TurnEvent {
    /// The allocation succeeded; the relayed transport address.
    Allocated(SocketAddr),
    /// A permission for this peer address is installed.
    PermissionCreated(IpAddr),
    /// A datagram from a peer, through the relay.
    Data { peer: SocketAddr, data: Vec<u8> },
    /// A request failed.
    Failed(TurnError),
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Request {
    Allocate,
    Refresh { lifetime: u32 },
    CreatePermission(IpAddr),
    ChannelBind { peer: SocketAddr, channel: u16 },
}

impl Request {
    fn method(self) -> u16 {
        match self {
            Request::Allocate => stun::ALLOCATE,
            Request::Refresh { .. } => stun::REFRESH,
            Request::CreatePermission(_) => stun::CREATE_PERMISSION,
            Request::ChannelBind { .. } => stun::CHANNEL_BIND,
        }
    }
}

struct Transaction {
    txid: [u8; 12],
    request: Request,
    bytes: Vec<u8>,
    transmits: u32,
    rto: Duration,
    deadline: Instant,
    authenticated: bool,
    nonce_retries: u8,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum State {
    Idle,
    Allocating,
    Allocated,
    Failed,
}

#[derive(Debug, Default)]
struct Permission {
    installed: bool,
    in_flight: bool,
    refresh_at: Option<Instant>,
}

#[derive(Debug)]
struct Channel {
    number: u16,
    /// False while binding, and for good if the server refused the bind (Send indications then).
    bound: bool,
    in_flight: bool,
    refresh_at: Option<Instant>,
}

/// A sans-IO TURN client (RFC 8656 subset) for one allocation on one server, over UDP or (with
/// [`new_reliable`](TurnClient::new_reliable)) over a TCP stream its owner frames.
///
/// Feed it datagrams from the server with [`handle_input`](TurnClient::handle_input), send what
/// [`poll_transmit`](TurnClient::poll_transmit) returns to the server, and call
/// [`handle_timeout`](TurnClient::handle_timeout) at [`poll_timeout`](TurnClient::poll_timeout).
/// Failures raised by timers are read with [`poll_event`](TurnClient::poll_event).
pub struct TurnClient {
    server: SocketAddr,
    username: String,
    password: String,
    realm: Option<String>,
    nonce: Option<String>,
    key: Option<[u8; 16]>,
    state: State,
    relayed: Option<SocketAddr>,
    mapped: Option<SocketAddr>,
    refresh_at: Option<Instant>,
    permissions: HashMap<IpAddr, Permission>,
    channels: HashMap<SocketAddr, Channel>,
    by_channel: HashMap<u16, SocketAddr>,
    next_channel: u16,
    transactions: Vec<Transaction>,
    transmits: VecDeque<Vec<u8>>,
    events: VecDeque<TurnEvent>,
    now: Option<Instant>,
    /// The transport loses nothing (TCP): requests are sent once.
    reliable: bool,
}

impl std::fmt::Debug for TurnClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("TurnClient")
            .field("server", &self.server)
            .field("username", &self.username)
            .field("password", &"<redacted>")
            .field("realm", &self.realm)
            .field("state", &self.state)
            .field("relayed", &self.relayed)
            .field("mapped", &self.mapped)
            .field("permissions", &self.permissions.len())
            .field("channels", &self.channels.len())
            .field("in_flight", &self.transactions.len())
            .finish_non_exhaustive()
    }
}

impl TurnClient {
    #[must_use]
    pub fn new(server: SocketAddr, username: String, password: String) -> TurnClient {
        TurnClient {
            server,
            username,
            password,
            realm: None,
            nonce: None,
            key: None,
            state: State::Idle,
            relayed: None,
            mapped: None,
            refresh_at: None,
            permissions: HashMap::new(),
            channels: HashMap::new(),
            by_channel: HashMap::new(),
            next_channel: CHANNEL_FIRST,
            transactions: Vec::new(),
            transmits: VecDeque::new(),
            events: VecDeque::new(),
            now: None,
            reliable: false,
        }
    }

    /// A client over a reliable transport (TCP): every request is sent once and fails after 39.5 s
    /// without an answer (RFC 5389 7.2.2). The relayed traffic is UDP either way.
    #[must_use]
    pub fn new_reliable(server: SocketAddr, username: String, password: String) -> TurnClient {
        TurnClient { reliable: true, ..TurnClient::new(server, username, password) }
    }

    /// The TURN server this client talks to.
    #[must_use]
    pub fn server(&self) -> SocketAddr {
        self.server
    }

    /// Starts the allocation. Does nothing while allocating or allocated.
    pub fn allocate(&mut self, now: Instant) {
        self.now = Some(now);
        if matches!(self.state, State::Allocating | State::Allocated) {
            return;
        }
        self.reset();
        self.state = State::Allocating;
        tracing::debug!(server = %self.server, "TURN: allocating");
        self.start(Request::Allocate, now);
    }

    /// Asks for a permission for `peer` (sent once allocated). Raises
    /// [`TurnEvent::PermissionCreated`] when installed; refreshed every 240 s while the allocation
    /// lives. Without an allocation (or an allocation under way), raises `Failed(NoAllocation)`.
    pub fn create_permission(&mut self, peer: IpAddr, now: Instant) {
        self.now = Some(now);
        match self.state {
            State::Idle | State::Failed => self.events.push_back(TurnEvent::Failed(TurnError::NoAllocation)),
            State::Allocating => {
                self.permissions.entry(peer).or_default();
            }
            State::Allocated => {
                let permission = self.permissions.entry(peer).or_default();
                if !permission.installed && !permission.in_flight {
                    permission.in_flight = true;
                    self.start(Request::CreatePermission(peer), now);
                }
            }
        }
    }

    /// Whether a permission for `peer` is installed.
    #[must_use]
    pub fn has_permission(&self, peer: IpAddr) -> bool {
        self.permissions.get(&peer).is_some_and(|p| p.installed)
    }

    /// Whether a permission for `peer` was asked for and is not installed yet.
    #[must_use]
    pub fn is_permission_pending(&self, peer: IpAddr) -> bool {
        self.permissions.get(&peer).is_some_and(|p| !p.installed)
    }

    /// Sends `data` to `peer` through the relay: as a Send indication, or as `ChannelData` once a
    /// channel is bound. The first send to a peer binds a channel for it.
    pub fn send_to(&mut self, peer: SocketAddr, data: &[u8]) -> Result<(), TurnError> {
        if self.state != State::Allocated {
            return Err(TurnError::NoAllocation);
        }
        if !self.has_permission(peer.ip()) {
            return Err(TurnError::NoPermission(peer.ip()));
        }
        if data.len() > MAX_DATA {
            return Err(TurnError::Malformed(format!("{} bytes is too large for one relayed datagram", data.len())));
        }
        if let Some(channel) = self.channels.get(&peer).filter(|c| c.bound) {
            self.transmits.push_back(stun::channel_data(channel.number, data));
            return Ok(());
        }
        if !self.channels.contains_key(&peer)
            && self.next_channel <= CHANNEL_LAST
            && let Some(now) = self.now
        {
            let number = self.next_channel;
            self.next_channel += 1;
            self.channels.insert(peer, Channel { number, bound: false, in_flight: true, refresh_at: None });
            self.by_channel.insert(number, peer);
            self.start(Request::ChannelBind { peer, channel: number }, now);
        }
        let mut b = Builder::new(Class::Indication, stun::SEND, stun::new_txid());
        b.xor_addr(stun::XOR_PEER_ADDRESS, peer).attr(stun::DATA, data);
        self.transmits.push_back(b.finish());
        Ok(())
    }

    /// Releases the allocation: sends a Refresh with LIFETIME 0 once (no retransmission) and forgets
    /// the allocation.
    pub fn deallocate(&mut self, now: Instant) {
        self.now = Some(now);
        if self.state == State::Allocated {
            let (bytes, _) = self.build(Request::Refresh { lifetime: 0 }, stun::new_txid());
            self.transmits.push_back(bytes);
            tracing::debug!(server = %self.server, "TURN: deallocating");
        }
        self.reset();
    }

    /// The next datagram to send, and where.
    pub fn poll_transmit(&mut self) -> Option<(SocketAddr, Vec<u8>)> {
        self.transmits.pop_front().map(|bytes| (self.server, bytes))
    }

    /// The next event raised outside [`handle_input`](TurnClient::handle_input): failures from
    /// timeouts, refreshes and calls made without an allocation.
    pub fn poll_event(&mut self) -> Option<TurnEvent> {
        self.events.pop_front()
    }

    /// The relayed transport address, once allocated.
    #[must_use]
    pub fn relayed_addr(&self) -> Option<SocketAddr> {
        self.relayed
    }

    /// The server-reflexive address the server saw (XOR-MAPPED-ADDRESS), once allocated.
    #[must_use]
    pub fn mapped_addr(&self) -> Option<SocketAddr> {
        self.mapped
    }

    /// When [`handle_timeout`](TurnClient::handle_timeout) should next be called.
    #[must_use]
    pub fn poll_timeout(&self) -> Option<Instant> {
        let transactions = self.transactions.iter().map(|t| t.deadline);
        let refresh = self.refresh_at.filter(|_| self.state == State::Allocated && !self.refresh_in_flight());
        let permissions = self.permissions.values().filter(|p| p.installed && !p.in_flight).filter_map(|p| p.refresh_at);
        let channels = self.channels.values().filter(|c| c.bound && !c.in_flight).filter_map(|c| c.refresh_at);
        transactions.chain(refresh).chain(permissions).chain(channels).min()
    }

    /// Retransmits requests that are due, fails those out of retransmissions, and starts refreshes.
    pub fn handle_timeout(&mut self, now: Instant) {
        self.now = Some(now);
        let mut timed_out = Vec::new();
        for tx in &mut self.transactions {
            if tx.deadline > now {
                continue;
            }
            if tx.transmits >= MAX_TRANSMITS {
                timed_out.push(tx.txid);
                continue;
            }
            self.transmits.push_back(tx.bytes.clone());
            tx.transmits += 1;
            if tx.transmits == MAX_TRANSMITS {
                tx.deadline = now + RTO * LAST_WAIT;
            } else {
                tx.rto *= 2;
                tx.deadline = now + tx.rto;
            }
        }
        for txid in timed_out {
            if let Some(tx) = self.take_transaction(&txid) {
                tracing::debug!(request = ?tx.request, "TURN: request timed out");
                if let Some(event) = self.fail(tx.request, TurnError::Timeout) {
                    self.events.push_back(event);
                }
            }
        }
        if self.state != State::Allocated {
            return;
        }
        if self.refresh_at.is_some_and(|at| at <= now) && !self.refresh_in_flight() {
            self.refresh_at = None;
            self.start(Request::Refresh { lifetime: DEFAULT_LIFETIME }, now);
        }
        let due: Vec<IpAddr> = self
            .permissions
            .iter()
            .filter(|(_, p)| p.installed && !p.in_flight && p.refresh_at.is_some_and(|at| at <= now))
            .map(|(ip, _)| *ip)
            .collect();
        for ip in due {
            if let Some(p) = self.permissions.get_mut(&ip) {
                p.in_flight = true;
            }
            self.start(Request::CreatePermission(ip), now);
        }
        let due: Vec<(SocketAddr, u16)> = self
            .channels
            .iter()
            .filter(|(_, c)| c.bound && !c.in_flight && c.refresh_at.is_some_and(|at| at <= now))
            .map(|(peer, c)| (*peer, c.number))
            .collect();
        for (peer, channel) in due {
            if let Some(c) = self.channels.get_mut(&peer) {
                c.in_flight = true;
            }
            self.start(Request::ChannelBind { peer, channel }, now);
        }
    }

    /// Handles one datagram. Only datagrams from the server are looked at; anything malformed, or a
    /// response that fails its integrity check, is dropped.
    pub fn handle_input(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> Option<TurnEvent> {
        self.now = Some(now);
        if from != self.server {
            tracing::trace!(%from, "TURN: datagram not from the server, dropped");
            return None;
        }
        if stun::is_channel_data(data) {
            let (channel, payload) = stun::parse_channel_data(data).ok()?;
            let peer = *self.by_channel.get(&channel)?;
            return Some(TurnEvent::Data { peer, data: payload.to_vec() });
        }
        let msg = match Message::decode(data) {
            Ok(msg) => msg,
            Err(e) => {
                tracing::debug!("TURN: dropped a datagram from the server: {e}");
                return None;
            }
        };
        match msg.class {
            Class::Indication if msg.method == stun::DATA_IND => {
                let peer = msg.xor_addr(stun::XOR_PEER_ADDRESS)?.ok()?;
                let payload = msg.get(stun::DATA)?;
                Some(TurnEvent::Data { peer, data: payload.to_vec() })
            }
            Class::Success | Class::Error => self.handle_response(&msg, now),
            _ => None,
        }
    }

    fn handle_response(&mut self, msg: &Message<'_>, now: Instant) -> Option<TurnEvent> {
        let tx = self.transactions.iter().find(|t| t.txid == msg.txid)?;
        if tx.request.method() != msg.method {
            return None;
        }
        // A success to an authenticated request must carry a valid MESSAGE-INTEGRITY; any response
        // that carries one must verify. 401 and 438 carry none.
        let integrity_ok = match self.key {
            Some(key) if msg.has_integrity() => msg.verify_integrity(&key),
            _ => !(msg.class == Class::Success && tx.authenticated),
        };
        if !integrity_ok {
            tracing::debug!("TURN: response failed its integrity check, dropped");
            return None;
        }
        let tx = self.take_transaction(&msg.txid)?;
        match msg.class {
            Class::Error => self.handle_error(tx, msg, now),
            _ => self.handle_success(tx.request, msg, now),
        }
    }

    fn handle_error(&mut self, tx: Transaction, msg: &Message<'_>, now: Instant) -> Option<TurnEvent> {
        let (code, reason) = msg.error_code().unwrap_or((0, String::new()));
        let new_nonce = msg.string(stun::NONCE);
        let new_realm = msg.string(stun::REALM);
        let retry = match code {
            401 if !tx.authenticated => new_nonce.is_some() && new_realm.is_some(),
            // Some servers answer an expired nonce with 401 and a new nonce rather than 438.
            401 => new_nonce.is_some() && new_nonce != self.nonce && tx.nonce_retries < MAX_NONCE_RETRIES,
            438 => new_nonce.is_some() && tx.nonce_retries < MAX_NONCE_RETRIES,
            _ => false,
        };
        if retry {
            if let Some(realm) = new_realm {
                self.realm = Some(realm);
            }
            self.nonce = new_nonce;
            if let Some(realm) = &self.realm {
                self.key = Some(stun::long_term_key(&self.username, realm, &self.password));
            }
            let nonce_retries = if tx.authenticated { tx.nonce_retries + 1 } else { tx.nonce_retries };
            tracing::debug!(code, request = ?tx.request, "TURN: retrying with credentials");
            self.start_with(tx.request, now, nonce_retries);
            return None;
        }
        let error = if code == 401 { TurnError::Unauthorized } else { TurnError::Rejected { code, reason } };
        tracing::debug!(request = ?tx.request, %error, "TURN: request failed");
        self.fail(tx.request, error)
    }

    fn handle_success(&mut self, request: Request, msg: &Message<'_>, now: Instant) -> Option<TurnEvent> {
        match request {
            Request::Allocate => {
                let relayed = match msg.xor_addr(stun::XOR_RELAYED_ADDRESS) {
                    Some(Ok(addr)) => addr,
                    Some(Err(e)) => return self.fail(request, e),
                    None => return self.fail(request, TurnError::Malformed("Allocate success without XOR-RELAYED-ADDRESS".into())),
                };
                self.mapped = msg.xor_addr(stun::XOR_MAPPED_ADDRESS).and_then(Result::ok);
                self.relayed = Some(relayed);
                self.state = State::Allocated;
                self.schedule_refresh(msg.u32_attr(stun::LIFETIME).unwrap_or(DEFAULT_LIFETIME), now);
                tracing::debug!(%relayed, "TURN: allocated");
                let queued: Vec<IpAddr> =
                    self.permissions.iter().filter(|(_, p)| !p.installed && !p.in_flight).map(|(ip, _)| *ip).collect();
                for ip in queued {
                    if let Some(p) = self.permissions.get_mut(&ip) {
                        p.in_flight = true;
                    }
                    self.start(Request::CreatePermission(ip), now);
                }
                Some(TurnEvent::Allocated(relayed))
            }
            Request::Refresh { lifetime } => {
                let granted = msg.u32_attr(stun::LIFETIME).unwrap_or(lifetime);
                if granted == 0 {
                    self.reset();
                } else {
                    self.schedule_refresh(granted, now);
                }
                None
            }
            Request::CreatePermission(ip) => {
                let permission = self.permissions.get_mut(&ip)?;
                let first = !permission.installed;
                permission.installed = true;
                permission.in_flight = false;
                permission.refresh_at = Some(now + PERMISSION_REFRESH);
                first.then_some(TurnEvent::PermissionCreated(ip))
            }
            Request::ChannelBind { peer, .. } => {
                if let Some(channel) = self.channels.get_mut(&peer) {
                    channel.bound = true;
                    channel.in_flight = false;
                    channel.refresh_at = Some(now + CHANNEL_REFRESH);
                }
                // A ChannelBind installs or refreshes the permission for the peer's address too.
                if let Some(permission) = self.permissions.get_mut(&peer.ip())
                    && permission.installed
                    && !permission.in_flight
                {
                    permission.refresh_at = Some(now + PERMISSION_REFRESH);
                }
                None
            }
        }
    }

    /// Applies a failed request to the state; returns the event to raise, if any.
    fn fail(&mut self, request: Request, error: TurnError) -> Option<TurnEvent> {
        match request {
            Request::Allocate | Request::Refresh { .. } => {
                self.reset();
                self.state = State::Failed;
                Some(TurnEvent::Failed(error))
            }
            Request::CreatePermission(ip) => {
                self.permissions.remove(&ip);
                Some(TurnEvent::Failed(error))
            }
            Request::ChannelBind { peer, .. } => {
                // Not fatal: data keeps going by Send indications.
                tracing::debug!(%error, "TURN: channel bind failed, using Send indications");
                if let Some(channel) = self.channels.get_mut(&peer) {
                    channel.bound = false;
                    channel.in_flight = false;
                    channel.refresh_at = None;
                }
                None
            }
        }
    }

    fn schedule_refresh(&mut self, lifetime: u32, now: Instant) {
        self.refresh_at = Some(now + Duration::from_secs(u64::from(lifetime)) / 2);
    }

    fn refresh_in_flight(&self) -> bool {
        self.transactions.iter().any(|t| matches!(t.request, Request::Refresh { .. }))
    }

    fn take_transaction(&mut self, txid: &[u8; 12]) -> Option<Transaction> {
        let at = self.transactions.iter().position(|t| &t.txid == txid)?;
        Some(self.transactions.swap_remove(at))
    }

    /// Forgets the allocation and everything that hangs off it (keeps realm, nonce and key).
    fn reset(&mut self) {
        self.state = State::Idle;
        self.relayed = None;
        self.mapped = None;
        self.refresh_at = None;
        self.permissions.clear();
        self.channels.clear();
        self.by_channel.clear();
        self.next_channel = CHANNEL_FIRST;
        self.transactions.clear();
    }

    fn start(&mut self, request: Request, now: Instant) {
        self.start_with(request, now, 0);
    }

    fn start_with(&mut self, request: Request, now: Instant, nonce_retries: u8) {
        let txid = stun::new_txid();
        let (bytes, authenticated) = self.build(request, txid);
        self.transmits.push_back(bytes.clone());
        self.transactions.push(Transaction {
            txid,
            request,
            bytes,
            transmits: if self.reliable { MAX_TRANSMITS } else { 1 },
            rto: RTO,
            deadline: now + if self.reliable { RELIABLE_WAIT } else { RTO },
            authenticated,
            nonce_retries,
        });
    }

    fn build(&self, request: Request, txid: [u8; 12]) -> (Vec<u8>, bool) {
        let mut b = Builder::new(Class::Request, request.method(), txid);
        match request {
            Request::Allocate => {
                b.attr(stun::REQUESTED_TRANSPORT, &[stun::TRANSPORT_UDP, 0, 0, 0]).u32_attr(stun::LIFETIME, DEFAULT_LIFETIME);
            }
            Request::Refresh { lifetime } => {
                b.u32_attr(stun::LIFETIME, lifetime);
            }
            Request::CreatePermission(ip) => {
                b.xor_addr(stun::XOR_PEER_ADDRESS, SocketAddr::new(ip, 0));
            }
            Request::ChannelBind { peer, channel } => {
                let [hi, lo] = channel.to_be_bytes();
                b.attr(stun::CHANNEL_NUMBER, &[hi, lo, 0, 0]).xor_addr(stun::XOR_PEER_ADDRESS, peer);
            }
        }
        let authenticated = match (&self.realm, &self.nonce, &self.key) {
            (Some(realm), Some(nonce), Some(key)) => {
                b.attr(stun::USERNAME, self.username.as_bytes())
                    .attr(stun::REALM, realm.as_bytes())
                    .attr(stun::NONCE, nonce.as_bytes())
                    .integrity(key);
                true
            }
            _ => false,
        };
        b.fingerprint();
        (b.finish(), authenticated)
    }
}
