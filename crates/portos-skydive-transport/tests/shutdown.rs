//! A link whose host candidate is a real interface address (the default route's, as in the
//! product) closes at once with its receive thread joined: the socket is bound to every interface
//! and the receive thread's wake goes over loopback, which does not depend on that address still
//! being there. One test in this binary: the thread count is the process's.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::time::{Duration, Instant};

use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport, receive_threads};
use portos_skydive_transport::{Inbound, Profile, SkydiveError, Transport};
use portos_testkit::skydive::{Peer, PeerScript as Script};

const LIMIT: Duration = Duration::from_secs(15);
/// Well under the receive thread's give-up time (5 wakes 50 ms apart) plus the close's drain.
const PROMPT: Duration = Duration::from_secs(1);

#[test]
fn a_link_on_the_default_route_address_closes_promptly_with_its_threads_joined() {
    let profile = Profile::macos_recorded().unwrap();
    let mut config = Str0mConfig::from_profile(&profile);
    config.connect_timeout = LIMIT;
    assert_eq!(config.host, None, "the product's default: the default route's address");
    let mut transport = match Str0mTransport::new(config) {
        Ok(transport) => transport,
        Err(SkydiveError::Setup(why)) => {
            eprintln!("skipped: no default route ({why})");
            return;
        }
        Err(e) => panic!("{e}"),
    };
    let host = transport.local_addr();
    assert!(!host.ip().is_unspecified() && !host.ip().is_loopback(), "the candidate is an interface address: {host}");
    let offer = transport.offer().unwrap();
    assert!(offer.contains(&format!("{} {} typ host", host.ip(), host.port())), "{offer}");

    let peer = Peer::answer(&offer, Script::default());
    let link = Box::new(transport).start(&peer.answer).unwrap();
    assert_eq!(receive_threads(), 1);
    // The peer is on loopback and the candidate is not: str0m matches each datagram by the
    // candidate it was sent to, so the checks still succeed.
    let deadline = Instant::now() + LIMIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for the link to connect");
        match link.recv_timeout(left) {
            Some(Inbound::Connected { .. }) => break,
            Some(Inbound::Closed(reason)) => panic!("the link closed: {reason:?}"),
            _ => {}
        }
    }

    let closing = Instant::now();
    let _ = link.close();
    assert!(closing.elapsed() < PROMPT, "the close took {:?}", closing.elapsed());
    assert_eq!(receive_threads(), 0, "the receive thread was joined, not left behind");
    drop(peer);
}
