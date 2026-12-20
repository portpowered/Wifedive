//! D2: the sans-IO client against the sans-IO fake server, driven with synthetic instants.
#![allow(clippy::unwrap_used, clippy::panic)]

use std::net::{IpAddr, SocketAddr};
use std::time::{Duration, Instant};

use skydive_turn::fake::{FakeOutput, FakeTurn};
use skydive_turn::{TurnClient, TurnError, TurnEvent};

const USER: &str = "robot-user";
const PASS: &str = "s3cret-pass";

fn server() -> SocketAddr {
    "192.0.2.10:3478".parse().unwrap()
}
fn client_addr() -> SocketAddr {
    "198.51.100.7:50000".parse().unwrap()
}
fn peer() -> SocketAddr {
    "198.51.100.99:40000".parse().unwrap()
}

/// The client, the fake, and what the fake relayed to peers.
struct Net {
    client: TurnClient,
    fake: FakeTurn,
    to_peers: Vec<(SocketAddr, SocketAddr, Vec<u8>)>,
    events: Vec<TurnEvent>,
}

impl Net {
    fn new(password: &str) -> Net {
        Net {
            client: TurnClient::new(server(), USER.into(), password.into()),
            fake: FakeTurn::new(USER, PASS),
            to_peers: Vec::new(),
            events: Vec::new(),
        }
    }

    /// Delivers everything the client sends, and every reply, until both are quiet.
    fn pump(&mut self, now: Instant) {
        while let Some((to, bytes)) = self.client.poll_transmit() {
            assert_eq!(to, server());
            match self.fake.handle_client(client_addr(), &bytes) {
                Some(FakeOutput::ToClient { client, data }) => {
                    assert_eq!(client, client_addr());
                    if let Some(event) = self.client.handle_input(server(), &data, now) {
                        self.events.push(event);
                    }
                }
                Some(FakeOutput::ToPeer { relay, peer, data }) => self.to_peers.push((relay, peer, data)),
                None => {}
            }
        }
    }

    fn allocated(password: &str, now: Instant) -> Net {
        let mut net = Net::new(password);
        net.client.allocate(now);
        net.pump(now);
        net
    }

    fn take_events(&mut self) -> Vec<TurnEvent> {
        std::mem::take(&mut self.events)
    }

    /// A datagram from `from` to the relayed address, delivered through the fake to the client.
    fn deliver_from_peer(&mut self, from: SocketAddr, data: &[u8], now: Instant) -> Option<TurnEvent> {
        let relay = self.client.relayed_addr().unwrap();
        match self.fake.handle_peer(relay, from, data)? {
            FakeOutput::ToClient { data, .. } => self.client.handle_input(server(), &data, now),
            FakeOutput::ToPeer { .. } => unreachable!(),
        }
    }
}

#[test]
fn allocate_answers_401_then_succeeds() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    let relayed = net.fake.relayed_addr(client_addr()).unwrap();
    assert_eq!(net.take_events(), vec![TurnEvent::Allocated(relayed)]);
    assert_eq!(net.client.relayed_addr(), Some(relayed));
    assert_eq!(net.client.mapped_addr(), Some(client_addr()));
    assert_eq!(net.fake.stats.allocates, 2, "one unauthenticated, one authenticated");
}

#[test]
fn stale_nonce_is_retried_with_the_new_nonce() {
    let t0 = Instant::now();
    let mut net = Net::new(PASS);
    net.fake.stale_nonce_next = true;
    net.client.allocate(t0);
    net.pump(t0);
    assert!(matches!(net.take_events().as_slice(), [TurnEvent::Allocated(_)]));
    assert_eq!(net.fake.stats.allocates, 3, "401, 438, success");

    // A stale nonce on a later request (CreatePermission) is retried too.
    net.fake.stale_nonce_next = true;
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    assert_eq!(net.take_events(), vec![TurnEvent::PermissionCreated(peer().ip())]);
    assert_eq!(net.fake.stats.permissions, 2);
}

#[test]
fn a_wrong_password_fails_unauthorized_after_one_retry() {
    let t0 = Instant::now();
    let mut net = Net::allocated("not-the-password", t0);
    assert_eq!(net.take_events(), vec![TurnEvent::Failed(TurnError::Unauthorized)]);
    assert_eq!(net.fake.stats.allocates, 2);
    assert_eq!(net.client.relayed_addr(), None);
    assert_eq!(net.client.poll_transmit(), None, "no third attempt");
    assert_eq!(net.client.poll_timeout(), None, "nothing left to time out");
}

#[test]
fn permission_is_needed_to_send() {
    let t0 = Instant::now();
    let mut idle = Net::new(PASS);
    assert_eq!(idle.client.send_to(peer(), b"x"), Err(TurnError::NoAllocation));

    let mut net = Net::allocated(PASS, t0);
    net.take_events();
    assert_eq!(net.client.send_to(peer(), b"x"), Err(TurnError::NoPermission(peer().ip())));
    net.client.create_permission(peer().ip(), t0);
    assert!(!net.client.has_permission(peer().ip()));
    net.pump(t0);
    assert_eq!(net.take_events(), vec![TurnEvent::PermissionCreated(peer().ip())]);
    assert!(net.client.has_permission(peer().ip()));
    assert!(net.fake.has_permission(client_addr(), peer().ip()));
    assert_eq!(net.client.send_to(peer(), b"x"), Ok(()));
}

#[test]
fn a_permission_asked_for_while_allocating_is_created_after_allocation() {
    let t0 = Instant::now();
    let mut net = Net::new(PASS);
    net.client.allocate(t0);
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    let events = net.take_events();
    assert!(matches!(events.as_slice(), [TurnEvent::Allocated(_), TurnEvent::PermissionCreated(ip)] if *ip == peer().ip()), "{events:?}");
}

#[test]
fn data_flows_both_ways_by_send_and_data_indications() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    net.take_events();
    let relayed = net.client.relayed_addr().unwrap();

    // Peer to client before any channel: a Data indication.
    assert_eq!(net.deliver_from_peer(peer(), b"from peer", t0), Some(TurnEvent::Data { peer: peer(), data: b"from peer".to_vec() }));
    assert_eq!(net.fake.stats.data_indications, 1);

    // Client to peer: the first send goes as a Send indication (the channel is not bound yet).
    net.client.send_to(peer(), b"from client").unwrap();
    net.pump(t0);
    assert_eq!(net.to_peers, vec![(relayed, peer(), b"from client".to_vec())]);
    assert_eq!(net.fake.stats.sends, 1);
}

#[test]
fn data_flows_both_ways_by_channel_data_once_bound() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    net.client.send_to(peer(), b"first").unwrap(); // Send indication, and binds a channel
    net.pump(t0);
    assert_eq!(net.fake.stats.channel_binds, 1);
    net.to_peers.clear();

    net.client.send_to(peer(), b"second!").unwrap();
    let (to, bytes) = net.client.poll_transmit().unwrap();
    assert_eq!(to, server());
    assert_eq!(bytes[0] & 0xC0, 0x40, "ChannelData, not STUN");
    assert_eq!(bytes.len(), 12, "4-byte header, 7 bytes, padded to 4");
    let Some(FakeOutput::ToPeer { peer: to_peer, data, .. }) = net.fake.handle_client(client_addr(), &bytes) else { panic!() };
    assert_eq!((to_peer, data.as_slice()), (peer(), &b"second!"[..]));
    assert_eq!(net.fake.stats.channel_datas, 1);
    assert_eq!(net.fake.stats.sends, 1, "only the first went as a Send indication");

    assert_eq!(net.deliver_from_peer(peer(), b"reply", t0), Some(TurnEvent::Data { peer: peer(), data: b"reply".to_vec() }));
    assert_eq!(net.fake.stats.channel_datas_to_client, 1);

    // A second peer on the same IP gets its own channel.
    let peer2: SocketAddr = "198.51.100.99:40001".parse().unwrap();
    net.client.send_to(peer2, b"a").unwrap();
    net.pump(t0);
    net.client.send_to(peer2, b"b").unwrap();
    net.pump(t0);
    assert_eq!(net.fake.stats.channel_binds, 2);
    assert_eq!(net.fake.stats.channel_datas, 2);
}

#[test]
fn allocation_refreshes_at_half_lifetime() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_secs(300)));
    net.client.handle_timeout(t0 + Duration::from_secs(299));
    assert_eq!(net.client.poll_transmit(), None);

    let t1 = t0 + Duration::from_secs(300);
    net.client.handle_timeout(t1);
    net.pump(t1);
    assert_eq!(net.fake.stats.refreshes, 1);
    assert_eq!(net.client.poll_timeout(), Some(t1 + Duration::from_secs(300)));
    assert!(net.take_events().iter().all(|e| matches!(e, TurnEvent::Allocated(_))), "a refresh raises no event");

    // A shorter lifetime from the server moves the next refresh earlier.
    net.fake.lifetime = 120;
    let t2 = t1 + Duration::from_secs(300);
    net.client.handle_timeout(t2);
    net.pump(t2);
    assert_eq!(net.fake.stats.refreshes, 2);
    assert_eq!(net.client.poll_timeout(), Some(t2 + Duration::from_secs(60)));
}

#[test]
fn a_shorter_granted_lifetime_is_used_from_allocation() {
    let t0 = Instant::now();
    let mut net = Net::new(PASS);
    net.fake.lifetime = 100;
    net.client.allocate(t0);
    net.pump(t0);
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_secs(50)));
}

#[test]
fn permissions_and_channels_refresh_every_240_seconds() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    net.client.send_to(peer(), b"bind").unwrap();
    net.pump(t0);
    assert_eq!((net.fake.stats.permissions, net.fake.stats.channel_binds), (1, 1));
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_secs(240)));

    let t1 = t0 + Duration::from_secs(240);
    net.client.handle_timeout(t1);
    net.pump(t1);
    assert_eq!((net.fake.stats.permissions, net.fake.stats.channel_binds), (2, 2));
    assert!(net.take_events().iter().all(|e| !matches!(e, TurnEvent::Failed(_))));
    // Next: the allocation refresh at 300 s, then the permission and channel again at 480 s.
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_secs(300)));
    let t2 = t0 + Duration::from_secs(300);
    net.client.handle_timeout(t2);
    net.pump(t2);
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_secs(480)));
    // The channel is still used after its refresh.
    net.client.send_to(peer(), b"after").unwrap();
    let (_, bytes) = net.client.poll_transmit().unwrap();
    assert_eq!(bytes[0] & 0xC0, 0x40);
}

#[test]
fn a_lost_request_is_retransmitted_and_recovers() {
    let t0 = Instant::now();
    let mut net = Net::new(PASS);
    net.client.allocate(t0);
    let (_, first) = net.client.poll_transmit().unwrap(); // lost
    assert_eq!(net.client.poll_timeout(), Some(t0 + Duration::from_millis(500)));
    let t1 = t0 + Duration::from_millis(500);
    net.client.handle_timeout(t1);
    let (_, again) = net.client.poll_transmit().unwrap();
    assert_eq!(again, first, "a retransmission is the same bytes");
    let Some(FakeOutput::ToClient { data, .. }) = net.fake.handle_client(client_addr(), &again) else { panic!() };
    assert_eq!(net.client.handle_input(server(), &data, t1), None); // 401, retried with credentials
    net.pump(t1);
    assert!(matches!(net.take_events().as_slice(), [TurnEvent::Allocated(_)]));
}

#[test]
fn every_retransmission_lost_times_out_on_the_rfc_schedule() {
    let t0 = Instant::now();
    let mut client = TurnClient::new(server(), USER.into(), PASS.into());
    client.allocate(t0);
    let mut sent_at = Vec::new();
    let mut now = t0;
    loop {
        while client.poll_transmit().is_some() {
            sent_at.push(now - t0);
        }
        if let Some(event) = client.poll_event() {
            assert_eq!(event, TurnEvent::Failed(TurnError::Timeout));
            break;
        }
        let next = client.poll_timeout().expect("a pending request has a timeout");
        assert!(next > now);
        now = next;
        client.handle_timeout(now);
    }
    let ms: Vec<u128> = sent_at.iter().map(Duration::as_millis).collect();
    assert_eq!(ms, vec![0, 500, 1500, 3500, 7500, 15500, 31500]);
    assert_eq!((now - t0).as_millis(), 39_500);
    assert_eq!(client.relayed_addr(), None);
    assert_eq!(client.poll_timeout(), None);
}

#[test]
fn input_from_elsewhere_or_garbage_is_ignored() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    net.client.create_permission(peer().ip(), t0);
    net.pump(t0);
    let relay = net.client.relayed_addr().unwrap();
    let Some(FakeOutput::ToClient { data, .. }) = net.fake.handle_peer(relay, peer(), b"hi") else { panic!() };
    assert_eq!(net.client.handle_input(peer(), &data, t0), None, "not from the server");
    assert_eq!(net.client.handle_input(server(), b"\x00\x01garbage-garbage-garbage", t0), None);
    assert_eq!(net.client.handle_input(server(), &[], t0), None);
    assert_eq!(net.client.handle_input(server(), &[0x40, 0x00, 0x00, 0x10], t0), None, "unknown or short ChannelData");
    assert!(net.client.handle_input(server(), &data, t0).is_some());
}

#[test]
fn a_success_response_with_a_bad_integrity_is_ignored() {
    // A tampered success response (an off-path forgery) must not complete the request; the genuine
    // one still does.
    let t0 = Instant::now();
    let mut net = Net::new(PASS);
    net.client.allocate(t0);
    let (_, req) = net.client.poll_transmit().unwrap();
    let Some(FakeOutput::ToClient { data, .. }) = net.fake.handle_client(client_addr(), &req) else { panic!() };
    net.client.handle_input(server(), &data, t0); // 401
    let (_, authed) = net.client.poll_transmit().unwrap();
    let Some(FakeOutput::ToClient { data: genuine, .. }) = net.fake.handle_client(client_addr(), &authed) else { panic!() };
    // Drop FINGERPRINT (fixing the length) and flip a bit of XOR-RELAYED-ADDRESS.
    let mut forged = genuine[..genuine.len() - 8].to_vec();
    let len = u16::from_be_bytes([forged[2], forged[3]]) - 8;
    forged[2..4].copy_from_slice(&len.to_be_bytes());
    forged[27] ^= 0x01;
    assert_eq!(net.client.handle_input(server(), &forged, t0), None);
    assert_eq!(net.client.poll_event(), None);
    assert_eq!(net.client.relayed_addr(), None);
    assert!(matches!(net.client.handle_input(server(), &genuine, t0), Some(TurnEvent::Allocated(_))));
}

#[test]
fn debug_output_never_shows_the_password() {
    let t0 = Instant::now();
    let net = Net::allocated(PASS, t0);
    let shown = format!("{:?} {:?}", net.client, net.fake);
    assert!(!shown.contains(PASS), "{shown}");
    assert!(shown.contains(USER));
}

#[test]
fn deallocate_sends_a_zero_lifetime_refresh() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    net.client.deallocate(t0);
    net.pump(t0);
    assert_eq!(net.fake.stats.refreshes, 1);
    assert_eq!(net.fake.relayed_addr(client_addr()), None);
    assert_eq!(net.client.relayed_addr(), None);
    assert_eq!(net.client.poll_timeout(), None);
}

#[test]
fn ipv6_peers_work() {
    let t0 = Instant::now();
    let mut net = Net::allocated(PASS, t0);
    let p6: SocketAddr = "[2001:db8::99]:4000".parse().unwrap();
    net.client.create_permission(p6.ip(), t0);
    net.pump(t0);
    assert!(net.take_events().contains(&TurnEvent::PermissionCreated(IpAddr::V6("2001:db8::99".parse().unwrap()))));
    net.client.send_to(p6, b"v6").unwrap();
    net.pump(t0);
    assert_eq!(net.to_peers.last().map(|(_, p, d)| (*p, d.clone())), Some((p6, b"v6".to_vec())));
    assert_eq!(net.deliver_from_peer(p6, b"back", t0), Some(TurnEvent::Data { peer: p6, data: b"back".to_vec() }));
}
