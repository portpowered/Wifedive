//! D3: `TurnSocket` over loopback, UDP and TCP, through the fake TURN server on a real socket.
#![allow(clippy::unwrap_used)]

use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, UdpSocket};
use std::time::{Duration, Instant};

use skydive_turn::fake::FakeTurnServer;
use skydive_turn::{TurnError, TurnSocket};

const USER: &str = "robot-user";
const PASS: &str = "s3cret-pass";
const WAIT: Duration = Duration::from_secs(5);

fn loopback() -> UdpSocket {
    UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap()
}

fn allocate(fake: &FakeTurnServer) -> TurnSocket {
    TurnSocket::allocate(loopback(), fake.addr(), USER.into(), PASS.into(), WAIT).unwrap()
}

fn allocate_tcp(fake: &FakeTurnServer) -> TurnSocket {
    TurnSocket::allocate_tcp(fake.addr(), USER.into(), PASS.into(), WAIT).unwrap()
}

/// Waits until `done` holds, polling; fails the test at the deadline.
fn eventually(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + WAIT;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        std::thread::sleep(Duration::from_millis(5));
    }
}

#[test]
fn turn_socket_is_send_and_sync() {
    fn assert_send_sync<T: Send + Sync>() {}
    assert_send_sync::<TurnSocket>();
}

#[test]
fn data_is_relayed_both_ways_through_the_fake_server() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    relays_both_ways(&fake, &allocate(&fake));
}

#[test]
fn data_is_relayed_both_ways_over_tcp() {
    let fake = FakeTurnServer::spawn_tcp(USER, PASS);
    relays_both_ways(&fake, &allocate_tcp(&fake));
}

fn relays_both_ways(fake: &FakeTurnServer, sock: &TurnSocket) {
    let relayed = sock.relayed_addr();
    assert_eq!(relayed.ip(), Ipv4Addr::LOCALHOST);
    assert_ne!(relayed, fake.addr());
    assert_ne!(sock.local_addr(), fake.addr());

    let peer = loopback();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    let peer_addr = peer.local_addr().unwrap();
    sock.add_peer(peer_addr.ip()).unwrap();
    sock.add_peer(peer_addr.ip()).unwrap(); // already there: returns at once

    let mut buf = [0u8; 2048];
    for round in 0..10u8 {
        // Peer to client.
        peer.send_to(&[b'p', round], relayed).unwrap();
        let Some(got) = sock.recv_from(&mut buf, WAIT).unwrap() else {
            unreachable!("no peer data within the deadline");
        };
        assert_eq!((&buf[..got.0], got.1), (&[b'p', round][..], peer_addr));

        // Client to peer.
        sock.send_to(&[b'c', round, 0xFF], peer_addr).unwrap();
        let (n, from) = peer.recv_from(&mut buf).unwrap();
        assert_eq!((&buf[..n], from), (&[b'c', round, 0xFF][..], relayed));
    }
    let stats = fake.core().stats;
    assert_eq!(stats.channel_binds, 1, "{stats:?}");
    assert!(stats.sends >= 1 && stats.channel_datas >= 1, "both Send indications and ChannelData were used: {stats:?}");
}

#[test]
fn recv_from_times_out_with_none() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let mut buf = [0u8; 16];
    let start = Instant::now();
    assert!(sock.recv_from(&mut buf, Duration::from_millis(50)).unwrap().is_none());
    assert!(start.elapsed() >= Duration::from_millis(50));
}

#[test]
fn a_datagram_longer_than_the_buffer_is_truncated() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let peer = loopback();
    sock.add_peer(peer.local_addr().unwrap().ip()).unwrap();
    peer.send_to(b"0123456789", sock.relayed_addr()).unwrap();
    let mut small = [0u8; 4];
    let (n, _) = sock.recv_from(&mut small, WAIT).unwrap().unwrap();
    assert_eq!(&small[..n], b"0123");
}

#[test]
fn sending_without_a_permission_is_refused() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let peer = loopback();
    let err = sock.send_to(b"x", peer.local_addr().unwrap()).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::PermissionDenied);
}

#[test]
fn a_wrong_password_is_unauthorized() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let err = TurnSocket::allocate(loopback(), fake.addr(), USER.into(), "wrong".into(), WAIT).unwrap_err();
    assert_eq!(err, TurnError::Unauthorized);
    let shown = format!("{err} {err:?}");
    assert!(!shown.contains("wrong"));
}

#[test]
fn a_silent_server_times_out() {
    let silent = loopback(); // bound, never read
    let start = Instant::now();
    let err =
        TurnSocket::allocate(loopback(), silent.local_addr().unwrap(), USER.into(), PASS.into(), Duration::from_millis(300)).unwrap_err();
    assert_eq!(err, TurnError::Timeout);
    assert!(start.elapsed() >= Duration::from_millis(300));
    assert!(start.elapsed() < WAIT);
}

#[test]
fn the_allocation_is_refreshed_in_the_background() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    fake.core().lifetime = 2; // refresh after 1 s
    let sock = allocate(&fake);
    eventually("a background refresh", || fake.core().stats.refreshes >= 1);
    // Still usable after the refresh.
    let peer = loopback();
    sock.add_peer(peer.local_addr().unwrap().ip()).unwrap();
}

#[test]
fn drop_stops_the_thread_releases_the_socket_and_deallocates() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let local = sock.local_addr();
    drop(sock);
    // The background thread held the socket; after the join it is closed and the port is free.
    UdpSocket::bind(local).unwrap();
    eventually("the zero-lifetime refresh", || fake.core().stats.refreshes >= 1);
}

#[test]
fn used_from_two_threads_at_once() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let peer = loopback();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    let peer_addr = peer.local_addr().unwrap();
    sock.add_peer(peer_addr.ip()).unwrap();
    let relayed = sock.relayed_addr();
    std::thread::scope(|s| {
        let receiver = s.spawn(|| {
            let mut buf = [0u8; 64];
            sock.recv_from(&mut buf, WAIT).unwrap().map(|(n, from)| (buf[..n].to_vec(), from))
        });
        sock.send_to(b"ping", peer_addr).unwrap();
        let mut buf = [0u8; 64];
        let (n, _) = peer.recv_from(&mut buf).unwrap();
        peer.send_to(&buf[..n], relayed).unwrap();
        assert_eq!(receiver.join().unwrap(), Some((b"ping".to_vec(), peer_addr)));
    });
}

#[test]
fn a_permission_covers_every_port_of_the_peer_ip_and_no_other_ip() {
    let fake = FakeTurnServer::spawn(USER, PASS);
    let sock = allocate(&fake);
    let stranger = loopback();
    let friend = loopback();
    sock.add_peer(friend.local_addr().unwrap().ip()).unwrap(); // 127.0.0.1: the same IP as the stranger
    let other: SocketAddr = (Ipv4Addr::new(127, 0, 0, 2), 9).into();
    assert_eq!(sock.send_to(b"x", other).unwrap_err().kind(), io::ErrorKind::PermissionDenied);
    stranger.send_to(b"same ip", sock.relayed_addr()).unwrap();
    let mut buf = [0u8; 16];
    assert!(sock.recv_from(&mut buf, WAIT).unwrap().is_some(), "a permission is per IP address");
}

#[test]
fn over_tcp_a_burst_of_every_size_arrives_whole_and_in_order() {
    let fake = FakeTurnServer::spawn_tcp(USER, PASS);
    let sock = allocate_tcp(&fake);
    let peer = loopback();
    peer.set_read_timeout(Some(WAIT)).unwrap();
    let peer_addr = peer.local_addr().unwrap();
    sock.add_peer(peer_addr.ip()).unwrap();
    // Sizes that need every padding, and more than one read.
    let datagram = |n: usize| vec![u8::try_from(n % 251).unwrap(); 1 + n * 37 % 1400];
    let mut buf = [0u8; 2048];
    for n in 0..60 {
        sock.send_to(&datagram(n), peer_addr).unwrap();
        let (len, _) = peer.recv_from(&mut buf).unwrap();
        assert_eq!(buf[..len], datagram(n), "datagram {n} to the peer");
    }
    for n in 0..60 {
        peer.send_to(&datagram(n), sock.relayed_addr()).unwrap();
    }
    for n in 0..60 {
        let (len, _) = sock.recv_from(&mut buf, WAIT).unwrap().unwrap();
        assert_eq!(buf[..len], datagram(n), "datagram {n} from the peer");
    }
}

#[test]
fn over_tcp_the_password_is_checked_and_dropping_releases_the_allocation() {
    let fake = FakeTurnServer::spawn_tcp(USER, PASS);
    let err = TurnSocket::allocate_tcp(fake.addr(), USER.into(), "wrong".into(), WAIT).unwrap_err();
    assert_eq!(err, TurnError::Unauthorized);
    drop(allocate_tcp(&fake));
    eventually("the zero-lifetime refresh", || fake.core().stats.refreshes >= 1);
}

#[test]
fn over_tcp_a_silent_server_times_out_and_a_closed_port_is_refused() {
    let silent = TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = silent.local_addr().unwrap();
    let start = Instant::now();
    let err = TurnSocket::allocate_tcp(addr, USER.into(), PASS.into(), Duration::from_millis(300)).unwrap_err();
    assert_eq!(err, TurnError::Timeout);
    assert!(start.elapsed() < WAIT);
    drop(silent);
    let err = TurnSocket::allocate_tcp(addr, USER.into(), PASS.into(), WAIT).unwrap_err();
    assert!(matches!(err, TurnError::Io(_) | TurnError::Timeout), "{err:?}");
}

#[test]
fn over_tcp_a_lost_connection_ends_the_socket() {
    let fake = FakeTurnServer::spawn_tcp(USER, PASS);
    let sock = allocate_tcp(&fake);
    let peer: SocketAddr = (Ipv4Addr::LOCALHOST, 9).into();
    sock.add_peer(peer.ip()).unwrap();
    fake.hang_up();
    let mut buf = [0u8; 16];
    let err = sock.recv_from(&mut buf, WAIT).unwrap_err();
    assert!(err.to_string().contains("closed the connection"), "{err}");
    let err = sock.send_to(b"x", peer).unwrap_err();
    assert_eq!(err.kind(), io::ErrorKind::BrokenPipe, "sending fails too: {err}");
    // A new one works: nothing of the old one is in the way.
    allocate_tcp(&fake);
}
