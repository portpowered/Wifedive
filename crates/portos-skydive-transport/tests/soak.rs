//! W7b: the link loses no incoming datagram while it waits. The fake server sends audio and
//! data-channel messages at the audio rate (one of each every 20 ms) to a link that sends nothing
//! of its own, with some cores kept busy. Every datagram the fake handed its socket must be
//! counted at the link, and every RTP packet must arrive. Prints the receive latency (arrival at
//! the receive thread to str0m) as p50 and p99.
//!
//! The default run sends 500 packets (about 5 s) with half the logical cores busy. The ignored
//! one (`cargo test -p portos-skydive-transport --test soak -- --ignored`) sends 3000 (about
//! 30 s) with two busy threads on each core. `PORTOS_SKYDIVE_SOAK_PACKETS` sets N, the packets
//! sent in all (half audio, half messages), and `PORTOS_SKYDIVE_SOAK_LOAD` the busy threads as a
//! percentage of the logical cores, for either.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport};
use portos_skydive_transport::synthetic::OPUS_SILENCE;
use portos_skydive_transport::transport::{LATENCY_BUCKET, LATENCY_BUCKETS, LinkStats};
use portos_skydive_transport::{Inbound, Link, Profile, Transport};
use portos_testkit::skydive::{Peer, PeerScript, Seen};

/// The fake's pace: one audio packet (and one message) every 20 ms.
const PACE: Duration = Duration::from_millis(20);
/// Time on top of the paced sending for setup, scheduling under load and the last arrivals.
const SLACK: Duration = Duration::from_secs(30);
/// How long the counts at both ends may take to agree once sending is over.
const SETTLE: Duration = Duration::from_secs(5);

#[test]
fn no_incoming_datagram_is_lost_while_the_link_waits() {
    soak(500, 50);
}

#[test]
#[ignore = "about 30 s with every core busy twice over: run with --ignored"]
fn no_incoming_datagram_is_lost_in_a_long_run_under_full_load() {
    soak(3000, 200);
}

/// Sends `packets` in all with `load_percent` of the cores busy (each overridden by its
/// variable) and checks that none is lost.
fn soak(packets: usize, load_percent: usize) {
    let total = env_or("PORTOS_SKYDIVE_SOAK_PACKETS", packets);
    let (audio, texts) = (total / 2, total - total / 2);
    let load = Load::start(env_or("PORTOS_SKYDIVE_SOAK_LOAD", load_percent));
    let script = PeerScript::default();
    script.audio_out.lock().unwrap().extend((0..audio).map(|_| OPUS_SILENCE.to_vec()));
    script.text_out.lock().unwrap().extend((0..texts).map(|n| format!(r#"{{"type":"soak","n":{n}}}"#)));
    let (link, peer) = connected_pair(script);
    let started = Instant::now();
    let limit = PACE * u32::try_from(audio.max(texts)).unwrap() + SLACK;
    let (got_audio, got_texts) = drain(&link, audio, texts, limit);
    assert_eq!((got_audio, got_texts), (audio, texts), "inbound events after {:?}: {:?}", started.elapsed(), link.stats());
    let seen = peer.seen();
    assert_eq!((seen.audio_sent, seen.texts_sent), (audio as u64, texts as u64));
    let (stats, seen) = settle(&link, &peer);
    let latency = &stats.receive_latency;
    let (p50, p99) = (latency.percentile(50).unwrap(), latency.percentile(99).unwrap());
    println!(
        "soak: {total} packets ({audio} RTP, {texts} messages), {} busy threads, in {:?}; datagrams: fake sent {}, \
         link counted {}, lost 0; RTP counted {}; receive latency p50 {}, p99 {} over {} datagrams",
        load.threads.len(),
        started.elapsed(),
        seen.datagrams_sent - seen.datagrams_send_failed,
        stats.datagrams_received,
        stats.rtp_packets_received,
        at_most(p50),
        at_most(p99),
        latency.count(),
    );
    assert_eq!(stats.rtp_packets_received, audio as u64, "RTP packets lost on the way in");
    assert!(p50 <= Duration::from_millis(1), "receive latency p50 {p50:?}");
    let _ = link.close();
    drop(load);
}

fn env_or(name: &str, default: usize) -> usize {
    std::env::var(name).ok().and_then(|v| v.parse().ok()).unwrap_or(default)
}

/// A percentile bucket's bound: the last bucket is open.
fn at_most(bound: Duration) -> String {
    if bound == Duration::MAX {
        format!("> {:?}", LATENCY_BUCKET * (u32::try_from(LATENCY_BUCKETS).unwrap() - 1))
    } else {
        format!("<= {bound:?}")
    }
}

fn connected_pair(script: PeerScript) -> (Link, Peer) {
    let profile = Profile::macos_recorded().unwrap();
    let mut config = Str0mConfig::from_profile(&profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    config.connect_timeout = SLACK;
    let mut transport = Str0mTransport::new(config).unwrap();
    let offer = transport.offer().unwrap();
    let peer = Peer::answer(&offer, script);
    let link = Box::new(transport).start(&peer.answer).unwrap();
    (link, peer)
}

/// Takes the link's events until `audio` packets and `texts` messages have come, or `limit`.
fn drain(link: &Link, audio: usize, texts: usize, limit: Duration) -> (usize, usize) {
    let deadline = Instant::now() + limit;
    let (mut got_audio, mut got_texts) = (0, 0);
    while (got_audio, got_texts) != (audio, texts) {
        let left = deadline.saturating_duration_since(Instant::now());
        if left.is_zero() {
            break;
        }
        match link.recv_timeout(left) {
            Some(Inbound::Audio { .. }) => got_audio += 1,
            Some(Inbound::Text(_)) => got_texts += 1,
            Some(Inbound::Closed(reason)) => panic!("the link closed: {reason:?}"),
            _ => {}
        }
    }
    (got_audio, got_texts)
}

/// Waits until the link has counted every datagram the fake handed its socket (nothing in
/// flight) and every RTP packet. The link is read first: then a lost datagram keeps its count
/// below the fake's for good, whatever the fake sends after.
fn settle(link: &Link, peer: &Peer) -> (LinkStats, Seen) {
    let deadline = Instant::now() + SETTLE;
    loop {
        let stats = link.stats();
        let seen = peer.seen();
        let sent = seen.datagrams_sent - seen.datagrams_send_failed;
        if stats.datagrams_received == sent && stats.rtp_packets_received == seen.audio_sent {
            return (stats, seen);
        }
        assert!(
            Instant::now() < deadline,
            "{} of {sent} datagrams never counted at the link ({} of {} RTP): {stats:?}",
            sent.saturating_sub(stats.datagrams_received),
            stats.rtp_packets_received,
            seen.audio_sent,
        );
        std::thread::sleep(Duration::from_millis(1));
    }
}

/// Busy threads, stopped and joined on drop.
struct Load {
    stop: Arc<AtomicBool>,
    threads: Vec<JoinHandle<()>>,
}

impl Load {
    /// `percent` of the logical cores' worth (at least one).
    fn start(percent: usize) -> Load {
        let cores = std::thread::available_parallelism().map_or(2, std::num::NonZero::get);
        let stop = Arc::new(AtomicBool::new(false));
        let threads = (0..(cores * percent / 100).max(1))
            .map(|_| {
                let stop = Arc::clone(&stop);
                std::thread::spawn(move || {
                    let mut x = 1u64;
                    while !stop.load(Ordering::Relaxed) {
                        x = std::hint::black_box(x.wrapping_mul(6_364_136_223_846_793_005).wrapping_add(1));
                    }
                })
            })
            .collect();
        Load { stop, threads }
    }
}

impl Drop for Load {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}
