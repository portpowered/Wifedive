//! The testkit's scripted fake Skydive server, driven by the real transport
//! and signalling client over loopback.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{IpAddr, Ipv4Addr};
use std::time::{Duration, Instant};

use portos_skydive_transport::str0m_transport::Str0mConfig;
use portos_skydive_transport::synthetic::{OPUS_SILENCE, StillPicture};
use portos_skydive_transport::{FakeCredentials, Inbound, Link, Outbound, Profile, SessionInit, SignallingClient, SkydiveError};
use portos_testkit::skydive::{FAKE_SECRETS, FakeSkydive, STAMP_KEY, Script, Seen};
use serde_json::{Value, json};

const LIMIT: Duration = Duration::from_secs(15);

#[cfg(feature = "test-util")]
#[test]
fn media_rejected_by_the_transport_never_reaches_the_observer() {
    use portos_skydive_transport::Transport;
    use portos_skydive_transport::str0m_transport::{Str0mTransport, WireEvent};
    use portos_skydive_transport::transport::VideoMark;
    use portos_testkit::skydive::{Peer, PeerScript};
    use std::sync::Arc;
    use std::sync::atomic::{AtomicUsize, Ordering};

    let profile = Profile::macos_recorded().unwrap();
    let mut config = Str0mConfig::from_profile(&profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    config.connect_timeout = LIMIT;
    let rejected = Arc::new(AtomicUsize::new(0));
    config.reject_media_writes = Some(rejected.clone());
    let mut transport = Str0mTransport::new(config).unwrap();
    let observed = Arc::new(AtomicUsize::new(0));
    let media = observed.clone();
    transport.observe(move |event| {
        if matches!(event, WireEvent::Video { .. } | WireEvent::Audio { incoming: false, .. }) {
            media.fetch_add(1, Ordering::Relaxed);
        }
    });
    let offer = transport.offer().unwrap();
    let peer = Peer::answer(&offer, PeerScript::default());
    let link = Box::new(transport).start(&peer.answer).unwrap();
    let deadline = Instant::now() + LIMIT;
    while !matches!(link.recv_timeout(deadline.saturating_duration_since(Instant::now())), Some(Inbound::ChannelOpen { .. })) {
        assert!(Instant::now() < deadline, "the negotiated channel did not open");
    }
    let mark = VideoMark { seq: 1, epoch: 1, ntp_ms: 0, mono_ns: 0, inspect: false, display: None };
    link.send(Outbound::Audio { opus: OPUS_SILENCE.to_vec(), rtp_time: 0, pcm: Some(vec![0.5].into()) }).unwrap();
    link.send(Outbound::Video { annex_b: vec![0, 0, 1, 5], rtp_time: 0, mark: Some(mark) }).unwrap();
    let deadline = Instant::now() + LIMIT;
    while link.stats().video_frames_dropped == 0 {
        assert!(Instant::now() < deadline, "the queued video was not handled");
        std::thread::yield_now();
    }
    assert_eq!(link.close().audio_packets_sent, 0);
    assert_eq!(rejected.load(Ordering::Relaxed), 2);
    assert_eq!(observed.load(Ordering::Relaxed), 0);
}

/// Posts an offer to `fake` and starts the link on its answer.
fn connect(fake: &FakeSkydive) -> (Link, SessionInit, String) {
    use portos_skydive_transport::Transport;
    use portos_skydive_transport::str0m_transport::Str0mTransport;
    let mut profile = Profile::macos_recorded().unwrap();
    profile.endpoint = fake.endpoint();
    let init = profile.fresh_init(3);
    let mut config = Str0mConfig::from_profile(&profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    // A loaded machine must not end the connect before the tests' own deadline.
    config.connect_timeout = LIMIT;
    let mut transport = Str0mTransport::new(config).unwrap();
    let offer = transport.offer().unwrap();
    let body = profile.request_body(&init, &offer).unwrap();
    let client = SignallingClient::new(profile.clone()).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(client.post_offer(&FakeCredentials::dummy(), body)).unwrap();
    (Box::new(transport).start(&answer.sdp).unwrap(), init, answer.sdp)
}

fn next_text(link: &Link) -> String {
    let deadline = Instant::now() + LIMIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "no text from the server");
        match link.recv_timeout(left) {
            Some(Inbound::Text(t)) => return t,
            Some(Inbound::Closed(r)) => panic!("closed: {r:?}"),
            _ => {}
        }
    }
}

/// Sends frames until the server has `want` of them (and the script has not
/// failed); each frame's capture time is `3_975_000_000_000 + n * 33` ms.
fn feed_video(link: &Link, fake: &FakeSkydive, want: usize) {
    feed_video_until(link, fake, 0, |seen| seen.video_frames >= want as u64);
}

/// As [`feed_video`], numbering frames from `first`, until `done` holds of what the server saw.
fn feed_video_until(link: &Link, fake: &FakeSkydive, first: u64, done: impl Fn(&Seen) -> bool) {
    let mut picture = StillPicture::new(1024, 660);
    let deadline = Instant::now() + LIMIT;
    let mut n = first;
    while !done(&fake.seen()) {
        assert!(Instant::now() < deadline, "video did not arrive: {:?}", fake.seen());
        if n.is_multiple_of(10) {
            picture.request_keyframe();
        }
        let (annex_b, _) = picture.next_access_unit(3_975_000_000_000 + n * 33, n * 33_333);
        link.send(Outbound::Video { annex_b, rtp_time: n * 3000, mark: None }).unwrap();
        link.send(Outbound::Audio { opus: OPUS_SILENCE.to_vec(), rtp_time: n * 960, pcm: None }).unwrap();
        n += 1;
        // Real-time pacing of the media, not a wait for state.
        std::thread::sleep(Duration::from_millis(20));
    }
}

#[test]
fn every_frame_carries_its_stime() {
    let fake = FakeSkydive::start(Script::default());
    let (link, _, _) = connect(&fake);
    feed_video(&link, &fake, 4);
    let frames = fake.video_frames();
    // Frame n was captured at `3_975_000_000_000 + 33 * n` and sent with RTP
    // time `3000 * n`: the STIME read back from the SEI is that, exactly.
    for frame in &frames {
        assert_eq!(frame.stime, Some(3_975_000_000_000 + 33 * (frame.rtp_time / 3000)), "{frames:?}");
    }
    link.close();
    fake.shutdown();
}

#[test]
fn input_text_is_accepted_after_session_created() {
    let fake = FakeSkydive::start(Script::input_text());
    let (link, init, _) = connect(&fake);
    feed_video(&link, &fake, 2);
    let created: Value = serde_json::from_str(&next_text(&link)).unwrap();
    assert_eq!(created["type"], "session.created");
    assert_eq!(created["session"]["id"], "sess_fake");
    assert_eq!(created["session"]["history"], init_history(&init));
    link.send(Outbound::Text(json!({"type": "input.text.append", "event_id": "ev1", "text": "hi"}).to_string())).unwrap();
    let accepted: Value = serde_json::from_str(&next_text(&link)).unwrap();
    assert_eq!((accepted["type"].as_str(), accepted["client_event_id"].as_str()), (Some("input.accepted"), Some("ev1")));
    let received = fake.received();
    assert_eq!(received[0]["text"], "hi");
    assert!(received[0][STAMP_KEY].is_u64());
    link.close();
}

#[test]
fn press_a_sends_memory_and_commands_and_awaits_the_results() {
    let fake = FakeSkydive::start(Script::press_a());
    let (link, _, _) = connect(&fake);
    feed_video(&link, &fake, 2);
    assert_eq!(serde_json::from_str::<Value>(&next_text(&link)).unwrap()["type"], "session.created");
    link.send(Outbound::Text(json!({"type": "input.text.append", "event_id": "ev1", "text": "press a"}).to_string())).unwrap();
    // The batch is stamped with a frame that arrived after the text, as the real server's would be.
    feed_video_until(&link, &fake, 100, |seen| !seen.stamped.is_empty());
    let types: Vec<String> =
        (0..3).map(|_| serde_json::from_str::<Value>(&next_text(&link)).unwrap()["type"].as_str().unwrap().to_owned()).collect();
    assert_eq!(types, ["memory.update", "computer.commands", "memory.update"]);
    link.send(Outbound::Text(json!({"type": "computer.command.results", "event_id": "ev2", "results": []}).to_string())).unwrap();
    let deadline = Instant::now() + LIMIT;
    while fake.received().len() < 2 {
        assert!(Instant::now() < deadline);
        std::thread::yield_now();
    }
    let deadline = Instant::now() + LIMIT;
    while !fake.script_finished() {
        assert!(Instant::now() < deadline, "the script did not finish: {:?}", fake.script_error());
        std::thread::yield_now();
    }
    assert_eq!(fake.script_error(), None);
    link.close();
}

#[test]
fn an_await_that_never_comes_is_reported() {
    let script = Script {
        steps: vec![portos_testkit::skydive::Step::AwaitClient { type_: "never".into(), timeout: Duration::from_millis(100) }],
        accept_text: false,
    };
    let fake = FakeSkydive::start(script);
    let (link, _, _) = connect(&fake);
    let deadline = Instant::now() + LIMIT;
    while fake.script_error().is_none() {
        assert!(Instant::now() < deadline, "no script error");
        std::thread::yield_now();
    }
    assert!(fake.script_error().unwrap().contains("never"));
    link.close();
}

#[test]
fn the_fake_secrets_are_listed() {
    assert!(FAKE_SECRETS.contains(&"sess_fake") && FAKE_SECRETS.contains(&"fake-account"));
}

fn init_history(init: &SessionInit) -> Value {
    Profile::macos_recorded().unwrap().session_body(init)["history"].clone()
}

#[test]
fn the_answer_keeps_the_h264_profile() {
    let fake = FakeSkydive::start(Script::default());
    let (link, _, answer) = connect(&fake);
    assert!(answer.contains("profile-level-id=42e01f"), "{answer}");
    assert!(answer.contains("packetization-mode=1"), "{answer}");
    // `level-asymmetry-allowed=1` comes with wiring Task 4 (the offer's
    // fmtp); str0m only echoes what the offer has. Assert it there.
    link.close();
}

/// A client that connects and says nothing must not keep the fake from
/// stopping.
#[test]
fn a_silent_connection_does_not_block_shutdown() {
    let fake = FakeSkydive::start(Script::default());
    let addr = fake.endpoint().trim_start_matches("http://").split('/').next().unwrap().to_owned();
    let silent = std::net::TcpStream::connect(addr).unwrap();
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        drop(fake);
        let _ = done_tx.send(());
    });
    done_rx.recv_timeout(LIMIT).expect("dropping the fake hung on a silent connection");
    drop(silent);
}

#[test]
fn a_second_session_is_refused_with_409() {
    let fake = FakeSkydive::start(Script::default());
    let (link, init, _) = connect(&fake);
    let mut profile = Profile::macos_recorded().unwrap();
    profile.endpoint = fake.endpoint();
    let body = profile.request_body(&init, "v=0\r\n").unwrap();
    let client = SignallingClient::new(profile).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let err = runtime.block_on(client.post_offer(&FakeCredentials::dummy(), body)).unwrap_err();
    assert_eq!(err, SkydiveError::Rejected { status: 409, code: Some("session_exists".into()) });
    link.close();
}
