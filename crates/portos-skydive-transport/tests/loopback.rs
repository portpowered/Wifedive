//! The transport and the M1 flow against a str0m peer on loopback, and
//! signalling against a local HTTP responder. No network beyond 127.0.0.1.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::Mutex;
use std::time::{Duration, Instant};

use portos_skydive_transport::connect::{M1Options, run_m1};
use portos_skydive_transport::credentials::FakeCredentials;
use portos_skydive_transport::str0m_transport::{Str0mConfig, Str0mTransport};
use portos_skydive_transport::synthetic::{OPUS_SILENCE, StillPicture};
use portos_skydive_transport::transport::{CloseReason, LinkStats};
use portos_skydive_transport::{
    CredentialSource, Credentials, Inbound, Link, Outbound, Profile, Secret, SignallingClient, SkydiveError, Transport,
};
use portos_testkit::skydive::{FakeServer, Peer, PeerScript as Script, Reply};
use serde_json::json;

const LIMIT: Duration = Duration::from_secs(15);

fn loopback_config(profile: &Profile) -> Str0mConfig {
    let mut config = Str0mConfig::from_profile(profile);
    config.host = Some(IpAddr::V4(Ipv4Addr::LOCALHOST));
    // Under a loaded machine the default 8 s connect budget can end before
    // the test's own deadline; the tests wait for LIMIT, so the link does too.
    config.connect_timeout = LIMIT;
    config
}

/// Waits for the first event `pick` accepts, up to [`LIMIT`].
fn wait_for<T>(link: &Link, mut pick: impl FnMut(Inbound) -> Option<T>) -> T {
    let deadline = Instant::now() + LIMIT;
    loop {
        let left = deadline.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "timed out waiting for the link");
        if let Some(event) = link.recv_timeout(left) {
            if let Inbound::Closed(reason) = &event {
                panic!("the link closed: {reason:?}");
            }
            if let Some(found) = pick(event) {
                return found;
            }
        }
    }
}

fn connected_pair(script: Script) -> (Link, Peer, String) {
    let profile = Profile::macos_recorded().unwrap();
    let mut transport = Str0mTransport::new(loopback_config(&profile)).unwrap();
    let offer = transport.offer().unwrap();
    let peer = Peer::answer(&offer, script);
    let link = Box::new(transport).start(&peer.answer).unwrap();
    (link, peer, offer)
}

#[test]
fn the_offer_has_the_apps_shape() {
    let profile = Profile::macos_recorded().unwrap();
    let mut transport = Str0mTransport::new(loopback_config(&profile)).unwrap();
    let offer = transport.offer().unwrap();
    let m_lines: Vec<&str> = offer.lines().filter(|l| l.starts_with("m=")).map(|l| l.split(' ').next().unwrap()).collect();
    assert_eq!(m_lines, ["m=audio", "m=video", "m=application"]);
    let bundle = offer.lines().find_map(|l| l.strip_prefix("a=group:BUNDLE ")).unwrap();
    assert_eq!(bundle.split(' ').count(), 3, "{offer}");
    assert!(offer.contains("a=setup:actpass"));
    assert!(offer.contains("a=rtpmap:111 opus/48000/2"));
    assert!(offer.contains("minptime=10") && offer.contains("useinbandfec=1"));
    assert!(offer.contains("a=rtpmap:98 H264/90000"));
    assert!(offer.contains("profile-level-id=42e01f") && offer.contains("packetization-mode=1"));
    assert!(offer.contains("level-asymmetry-allowed=1"), "{offer}");
    assert!(offer.contains("a=fmtp:99 apt=98"));
    assert!(offer.contains("a=sctp-port:5000"));
    assert!(offer.contains("a=max-message-size:262144"));
    assert!(offer.contains("a=sctp-init:"), "SNAP, as the app");
    assert!(offer.contains("a=msid:skydive audio") && offer.contains("a=msid:skydive screen"));
    assert!(offer.contains("a=sendrecv") && offer.contains("a=sendonly"));
    assert!(offer.contains("typ host"));
}

#[test]
fn the_data_channel_opens_and_text_round_trips() {
    let (link, peer, _) = connected_pair(Script { echo: true, ..Script::default() });
    wait_for(&link, |e| matches!(e, Inbound::Connected { .. }).then_some(()));
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    link.send(Outbound::Text(r#"{"type":"hello"}"#.into())).unwrap();
    let echoed = wait_for(&link, |e| match e {
        Inbound::Text(t) => Some(t),
        _ => None,
    });
    assert_eq!(echoed, r#"echo:{"type":"hello"}"#);
    link.send(Outbound::Binary(vec![1, 2, 3])).unwrap();
    let seen = peer.wait_for(LIMIT, |s| !s.binaries.is_empty());
    assert_eq!(seen.binaries, [vec![1, 2, 3]]);
    assert_eq!(seen.texts, [r#"{"type":"hello"}"#]);
    let before = link.stats();
    assert_eq!((before.messages_sent, before.messages_received), (2, 1));
    // The reliable part is ours: close returns, and the goodbyes (RTCP BYE,
    // SCTP shutdown, DTLS close_notify) were sent after the stop.
    let after = close_within(link, LIMIT);
    assert!(after.datagrams_sent > before.datagrams_sent, "no goodbye datagrams: {before:?} -> {after:?}");
    // Whether one unretransmitted UDP datagram arrives is the network's
    // business: on loopback it does, but this is not asserted.
    let seen = peer.wait_for(Duration::from_secs(2), |s| s.ended.is_some());
    if seen.ended.as_deref() != Some("closed by the client") {
        eprintln!("note: the peer did not see the close ({:?})", seen.ended);
    }
}

/// Closes `link` on another thread; fails if that takes longer than `limit`.
fn close_within(link: Link, limit: Duration) -> LinkStats {
    let (done_tx, done_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = done_tx.send(link.close());
    });
    done_rx.recv_timeout(limit).expect("Link::close did not return")
}

/// A caller that stops reading (more than the 256-event queue unread) can
/// still close the link: the driver must not block handing events over.
#[test]
fn close_returns_with_unread_events() {
    const N: usize = 400;
    let (link, peer, _) = connected_pair(Script { echo: true, ..Script::default() });
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    for n in 0..N {
        link.send(Outbound::Text(format!("m{n}"))).unwrap();
    }
    peer.wait_for(LIMIT, |s| s.texts.len() == N);
    let deadline = Instant::now() + LIMIT;
    while link.stats().messages_received < N as u64 {
        assert!(Instant::now() < deadline, "echoes did not come back: {:?}", link.stats());
        std::thread::yield_now();
    }
    let stats = close_within(link, LIMIT);
    assert_eq!(stats.messages_received, N as u64);
}

#[test]
fn video_and_audio_reach_the_peer() {
    let (link, peer, _) = connected_pair(Script::default());
    wait_for(&link, |e| matches!(e, Inbound::Connected { .. }).then_some(()));
    let mut picture = StillPicture::new(1024, 660);
    let deadline = Instant::now() + LIMIT;
    let mut n = 0u64;
    // Keep sending until the peer has whole frames and packets: the first
    // ones may go before SRTP is up on its side.
    while Instant::now() < deadline {
        let seen = peer.seen();
        if seen.video_frames >= 2 && seen.audio_packets >= 2 && seen.keyframe_nal_types.iter().any(|t| t == &[6, 7, 8, 5]) {
            break;
        }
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
    let seen = peer.seen();
    assert!(seen.video_frames >= 2, "{seen:?}");
    assert!(seen.audio_packets >= 2, "{seen:?}");
    // str0m on the far side unpacks the STAP-A: SEI, SPS, PPS, IDR. Under
    // load the first keyframe's STAP-A may go before the peer's SRTP is up,
    // so any whole keyframe counts.
    assert!(seen.keyframe_nal_types.iter().any(|t| t == &[6, 7, 8, 5]), "{seen:?}");
    assert!(link.stats().video_frames_sent >= 2);
}

/// A credential source whose refresh hands out the next token.
struct Rotating(Mutex<Vec<&'static str>>);

impl Rotating {
    fn creds(token: &str) -> Credentials {
        Credentials { access_token: Secret::new(token), account_id: Secret::new("acct-test") }
    }
}

impl CredentialSource for Rotating {
    fn current(&self) -> Result<Credentials, SkydiveError> {
        Ok(Self::creds(self.0.lock().unwrap()[0]))
    }

    fn refresh(&self, _rejected: &Credentials) -> Result<Credentials, SkydiveError> {
        let mut tokens = self.0.lock().unwrap();
        tokens.remove(0);
        tokens.first().map(|t| Self::creds(t)).ok_or(SkydiveError::Unauthorized)
    }

    fn is_real(&self) -> bool {
        false
    }
}

fn client_for(server: &FakeServer, timeout: Duration) -> SignallingClient {
    let mut profile = Profile::macos_recorded().unwrap();
    profile.endpoint.clone_from(&server.url);
    profile.request_timeout = timeout;
    SignallingClient::new(profile).unwrap()
}

/// M1 end to end on loopback: a 401 refreshes the token once, the 201
/// answer brings the session up, `session.created` comes only after video
/// flowed, startup telemetry and `session.close` go out, `session.closed`
/// comes back.
#[tokio::test(flavor = "multi_thread")]
async fn m1_runs_end_to_end_against_a_fake_server() {
    let profile = Profile::macos_recorded().unwrap();
    let init = profile.fresh_init(7);
    let history = profile.session_body(&init)["history"].clone();
    let created = json!({"type": "session.created", "event_id": "event_abcdefghijklmnopqrstu", "session": {
        "id": "sess_fake", "state_revision": init.state_snapshot["revision"], "window_index": 0, "history": history, "computer": {"platform": "macos"}}});
    let server = FakeServer::start(vec![
        Reply::Status(401, r#"{"error":{"code":"token_expired"}}"#.into()),
        Reply::Answer(Script { session_created: Some(created), ..Script::default() }),
    ])
    .await;
    let client = client_for(&server, Duration::from_secs(10));
    let credentials = Rotating(Mutex::new(vec!["token-one", "token-two"]));
    let options = M1Options { linger: Duration::from_millis(200), ..M1Options::default() };
    let report = run_m1(&client, &credentials, loopback_config(&profile), &init, options).await.unwrap();

    assert!(report.session_established(), "{report:?}");
    assert_eq!(report.server_events.first().map(String::as_str), Some("session.created"));
    assert_eq!(report.server_events.last().map(String::as_str), Some("session.closed"));
    assert!(report.close_to_closed.is_some());
    for timing in [report.offer_to_answer, report.answer_to_connected, report.answer_to_data_channel_open] {
        assert!(timing.is_some(), "{report:?}");
    }

    let t = report.timings;
    let chain = [
        t.offer_built,
        t.post_sent,
        t.response_headers,
        t.answer_body,
        t.ice_connected,
        t.dtls_connected,
        t.channel_open,
        t.session_created,
    ];
    let times: Vec<Duration> = chain.iter().map(|d| d.unwrap_or_else(|| panic!("a timing is missing: {t:?}"))).collect();
    assert!(times.windows(2).all(|w| w[0] <= w[1]), "not monotone: {t:?}");
    assert!(t.sctp_up.unwrap() <= t.channel_open.unwrap(), "{t:?}");
    let line = t.to_string();
    for part in ["post=", "answer=", "ice=", "dtls=", "dc=", "created="] {
        assert!(line.contains(part) && !line.contains("-ms"), "{line}");
    }

    let requests = server.requests();
    assert_eq!(requests.len(), 2, "one retry after the 401, no more");
    assert!(requests[0].head.contains("authorization: Bearer token-one"));
    assert!(requests[1].head.contains("authorization: Bearer token-two"));
    for head in requests.iter().map(|r| r.head.to_ascii_lowercase()) {
        assert!(head.starts_with("post /realtime/sd http/1.1"));
        assert!(head.contains("user-agent: skydive/1.0 (macos) skydiveevents/1"));
        assert!(head.contains("oai-client-version: 26.1213.1002518"));
        assert!(head.contains("chatgpt-account-id: acct-test"));
    }
    let body: serde_json::Value = serde_json::from_slice(&requests[1].body).unwrap();
    assert_eq!(body["session"]["history"], history);
    assert_eq!(body["transport"]["dcid"], 0);

    let peers = server.peers.lock().unwrap();
    let seen = peers[0].wait_for(LIMIT, |s| s.texts.len() >= 2);
    assert!(seen.created_sent && seen.video_frames > 0, "{seen:?}");
    assert!(seen.texts[0].contains("\"telemetry.report\"") && seen.texts[0].contains("\"startup\""), "{seen:?}");
    assert!(seen.texts[1].contains("\"session.close\""), "{seen:?}");
}

#[tokio::test(flavor = "multi_thread")]
async fn without_session_created_the_run_says_so() {
    let profile = Profile::macos_recorded().unwrap();
    let server = FakeServer::start(vec![Reply::Answer(Script::default())]).await;
    let client = client_for(&server, Duration::from_secs(10));
    let credentials = FakeCredentials(Rotating::creds("t"));
    let options = M1Options {
        session_created_timeout: Duration::from_millis(500),
        close_timeout: Duration::from_millis(500),
        ..M1Options::default()
    };
    let report = run_m1(&client, &credentials, loopback_config(&profile), &profile.fresh_init(1), options).await.unwrap();
    assert!(!report.session_established());
    assert_eq!(report.error, Some(SkydiveError::StageTimeout { stage: "session.created", budget_ms: 500 }));
    assert_eq!(report.error.map(|e| e.reason()), Some("STAGE_TIMEOUT"));
    assert_eq!(M1Options::default().session_created_timeout, Duration::from_millis(1553));
    assert_eq!(M1Options::default().data_channel_timeout, Duration::from_secs(8));
    assert!(report.answer_to_data_channel_open.is_some());
}

#[tokio::test(flavor = "multi_thread")]
async fn after_the_request_left_nothing_is_retried() {
    let profile = Profile::macos_recorded().unwrap();
    let body = profile.request_body(&profile.template_init(), "v=0\r\n").unwrap();
    let credentials = FakeCredentials(Rotating::creds("t"));

    // No answer within the timeout: the server may hold a session.
    let server = FakeServer::start(vec![Reply::Hang, Reply::Status(201, "{}".into())]).await;
    let err = client_for(&server, Duration::from_millis(500)).post_offer(&credentials, body.clone()).await.unwrap_err();
    assert!(matches!(err, SkydiveError::OutcomeUnknown(..)), "{err:?}");
    assert!(!err.retry_safe());
    assert_eq!(err.to_rpc_error().data.unwrap()["stage"], "POST");
    assert_eq!(server.requests().len(), 1);

    // A 5xx: the same.
    let server = FakeServer::start(vec![Reply::Status(502, String::new()), Reply::Status(201, "{}".into())]).await;
    let err = client_for(&server, Duration::from_secs(5)).post_offer(&credentials, body.clone()).await.unwrap_err();
    assert!(matches!(err, SkydiveError::ServerError { status: 502 }), "{err:?}");
    assert!(!err.retry_safe());
    assert_eq!(err.to_rpc_error().data.unwrap()["status"], 502, "the status reaches data.status");
    assert_eq!(server.requests().len(), 1);

    // A 400 is a definite no, with the server's code.
    let server = FakeServer::start(vec![Reply::Status(400, r#"{"error":{"code":"invalid_offer"}}"#.into())]).await;
    let err = client_for(&server, Duration::from_secs(5)).post_offer(&credentials, body.clone()).await.unwrap_err();
    assert_eq!(err, SkydiveError::Rejected { status: 400, code: Some("invalid_offer".into()) });

    // A second 401 ends it as unauthorised.
    let server = FakeServer::start(vec![Reply::Status(401, String::new()), Reply::Status(401, String::new())]).await;
    let rotating = Rotating(Mutex::new(vec!["a", "b"]));
    let err = client_for(&server, Duration::from_secs(5)).post_offer(&rotating, body.clone()).await.unwrap_err();
    assert_eq!(err, SkydiveError::Unauthorized);
    assert_eq!(server.requests().len(), 2);
}

#[tokio::test(flavor = "multi_thread")]
async fn an_unreachable_server_is_retry_safe() {
    // A port nothing listens on.
    let port = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap().local_addr().unwrap().port();
    let mut profile = Profile::macos_recorded().unwrap();
    profile.endpoint = format!("http://127.0.0.1:{port}/realtime/sd");
    let client = SignallingClient::new(profile.clone()).unwrap();
    let body = profile.request_body(&profile.template_init(), "v=0\r\n").unwrap();
    let err = client.post_offer(&FakeCredentials(Rotating::creds("t")), body).await.unwrap_err();
    assert!(matches!(err, SkydiveError::Unavailable(_)), "{err:?}");
    assert!(err.retry_safe());
}

/// All the address some containers have. ICE takes no such candidate, so another stands in for it.
#[test]
fn a_link_local_address_connects() {
    let profile = Profile::macos_recorded().unwrap();
    let link_local = IpAddr::from([169, 254, 8, 1]);
    let mut transport = Str0mTransport::new(Str0mConfig { host: Some(link_local), ..loopback_config(&profile) }).unwrap();
    let offer = transport.offer().unwrap();
    assert!(!offer.contains("169.254.") && offer.contains(&format!("192.0.2.1 {} typ host", transport.local_addr().port())), "{offer}");
    let peer = Peer::answer(&offer, Script::default());
    let link = Box::new(transport).start(&peer.answer).unwrap();
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
}

#[test]
fn a_dead_peer_times_the_connect_out() {
    let profile = Profile::macos_recorded().unwrap();
    let mut config = loopback_config(&profile);
    config.connect_timeout = Duration::from_millis(300);
    let mut transport = Str0mTransport::new(config).unwrap();
    let offer = transport.offer().unwrap();
    // Answer, then stop the peer before it can take part.
    let answer = {
        let peer = Peer::answer(&offer, Script::default());
        peer.answer.clone()
    };
    let link = Box::new(transport).start(&answer).unwrap();
    let deadline = Instant::now() + LIMIT;
    let reason = loop {
        match link.recv_timeout(deadline.saturating_duration_since(Instant::now())) {
            Some(Inbound::Closed(reason)) => break reason,
            Some(_) => {}
            None => panic!("no close"),
        }
    };
    assert_eq!(reason, CloseReason::ConnectTimeout);
}

/// An `M1Options` that gives each stage a short wait.
fn quick(connect: Duration) -> M1Options {
    M1Options { data_channel_timeout: connect, session_created_timeout: Duration::from_millis(300), ..M1Options::default() }
}

/// A run whose server answer comes from a peer that has gone: ICE never
/// connects, so the stage is ICE, whichever timeout fires first.
#[tokio::test(flavor = "multi_thread")]
async fn a_dead_peer_times_out_in_the_ice_stage() {
    let profile = Profile::macos_recorded().unwrap();
    let server = FakeServer::start(vec![Reply::DeadAnswer]).await;
    let client = client_for(&server, Duration::from_secs(10));
    let mut config = loopback_config(&profile);
    config.connect_timeout = Duration::from_millis(400);
    let report = run_m1(&client, &FakeCredentials(Rotating::creds("t")), config, &profile.fresh_init(1), quick(Duration::from_millis(400)))
        .await
        .unwrap();
    assert_eq!(report.error, Some(SkydiveError::StageTimeout { stage: "ICE", budget_ms: 400 }));
    assert!(report.timings.ice_connected.is_none() && report.timings.answer_body.is_some(), "{:?}", report.timings);
    assert_eq!(report.error.unwrap().to_rpc_error().data.unwrap()["stage"], "ICE");
}

/// ICE connects but the server goes silent before DTLS: the stage is DTLS.
/// (There is no loopback test for "DC open": str0m opens the negotiated
/// channel on its own side once SCTP is up, so with DTLS up the channel is
/// open; `stuck_stage` is unit-tested for that arm.)
#[tokio::test(flavor = "multi_thread")]
async fn a_server_that_stops_after_ice_times_out_in_the_dtls_stage() {
    let profile = Profile::macos_recorded().unwrap();
    let server = FakeServer::start(vec![Reply::Answer(Script { deaf_after_ice: true, ..Script::default() })]).await;
    let client = client_for(&server, Duration::from_secs(10));
    let mut config = loopback_config(&profile);
    config.connect_timeout = Duration::from_millis(600);
    let options = quick(Duration::from_millis(600));
    let report = run_m1(&client, &FakeCredentials(Rotating::creds("t")), config, &profile.fresh_init(1), options).await.unwrap();
    assert_eq!(report.error, Some(SkydiveError::StageTimeout { stage: "DTLS", budget_ms: 600 }), "{:?}", report.timings);
    assert!(report.timings.ice_connected.is_some() && report.timings.dtls_connected.is_none(), "{:?}", report.timings);
}

/// History's credit (core `DcBuffered`): each turn that takes or writes a frame reports the send
/// buffer's room and the frames taken, and the room comes back as the peer acknowledges them.
#[test]
fn the_send_buffer_room_is_reported_as_frames_drain() {
    use portos_skydive_transport::str0m_transport::{SEND_BUFFER, SEND_LOW_WATER};
    const FRAMES: u32 = 12;
    const FRAME: usize = 32 * 1024;
    let (link, peer, _) = connected_pair(Script::default());
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    for n in 0..FRAMES {
        link.send(Outbound::Binary(vec![u8::try_from(n).unwrap(); FRAME])).unwrap();
    }
    let mut reports = Vec::new();
    let last = wait_for(&link, |e| match e {
        Inbound::Buffered { free, taken } => {
            reports.push((free, taken));
            // Every frame taken, and the buffer back under the low-water mark.
            (taken == FRAMES && free as usize >= SEND_BUFFER - SEND_LOW_WATER).then_some((free, taken))
        }
        _ => None,
    });
    assert!(reports.windows(2).all(|w| w[0].1 <= w[1].1), "taken never goes back: {reports:?}");
    assert!(reports.iter().all(|r| r.0 as usize <= SEND_BUFFER), "{reports:?}");
    let low = reports.iter().map(|r| r.0 as usize).min().unwrap();
    assert!(low <= SEND_BUFFER - FRAME, "a report saw frames in the buffer: {reports:?}");
    assert_eq!(last.1, FRAMES);
    let seen = peer.wait_for(LIMIT, |s| s.binaries.len() == FRAMES as usize);
    assert!(seen.binaries.iter().all(|b| b.len() == FRAME));
    close_within(link, LIMIT);
}

/// A data-channel text over 64 KiB (the core's barrier size, decoded by the job) arrives whole.
#[test]
fn a_text_over_64_kib_arrives_whole() {
    let ups: Vec<String> = (0..1_200).map(|i| format!(r#"{{"op":"begin","command_id":"cmd:{i:0>40}"}}"#)).collect();
    let text = format!(r#"{{"type":"computer.commands","event_id":"e","batch_seq":1,"updates":[{}]}}"#, ups.join(","));
    assert!(text.len() > 65_536);
    let script = Script::default();
    script.pushed.lock().unwrap().push(text.clone());
    let (link, _peer, _) = connected_pair(script);
    let got = wait_for(&link, |e| match e {
        Inbound::Text(t) => Some(t),
        _ => None,
    });
    assert_eq!(got, text);
    close_within(link, LIMIT);
}

/// History waiting for the channel does not hold a text back: a result sent mid-reply goes out
/// ahead of the frames still waiting, and the frames keep their own order.
#[test]
fn a_text_overtakes_waiting_history_frames() {
    const FRAMES: usize = 64;
    const FRAME: usize = 32 * 1024;
    let (link, peer, _) = connected_pair(Script::default());
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    for n in 0..FRAMES {
        link.send(Outbound::Binary(vec![u8::try_from(n).unwrap(); FRAME])).unwrap();
    }
    let result = r#"{"type":"computer.command.results","event_id":"e1"}"#;
    link.send(Outbound::Text(result.into())).unwrap();
    let seen = peer.wait_for(LIMIT, |s| s.binaries.len() == FRAMES && !s.texts.is_empty());
    assert_eq!(seen.texts, [result]);
    // 2 MiB of frames take many round trips; the channel holds at most `HISTORY_IN_CHANNEL` of
    // them (and one more frame) when the text is taken, so the text cannot be last.
    let before = seen.binaries_before_text[0];
    assert!(before < FRAMES / 2, "the text waited behind {before} of {FRAMES} frames");
    let order: Vec<u8> = seen.binaries.iter().map(|b| b[0]).collect();
    assert!(order.iter().enumerate().all(|(n, &b)| usize::from(b) == n), "frames out of order: {order:?}");
    close_within(link, LIMIT);
}

/// `session.close` is not sent ahead of history already waiting (core spec 8, O7: nothing after
/// it), and texts taken after it stay behind it.
#[test]
fn session_close_waits_behind_history() {
    const FRAMES: usize = 32;
    const FRAME: usize = 32 * 1024;
    let (link, peer, _) = connected_pair(Script::default());
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    for n in 0..FRAMES {
        link.send(Outbound::Binary(vec![u8::try_from(n).unwrap(); FRAME])).unwrap();
    }
    let close = portos_skydive_transport::events::session_close();
    link.send(Outbound::Text(close.clone())).unwrap();
    link.send(Outbound::Text(r#"{"type":"late"}"#.into())).unwrap();
    let seen = peer.wait_for(LIMIT, |s| s.texts.len() == 2);
    assert_eq!(seen.texts, [close, r#"{"type":"late"}"#.to_owned()]);
    assert_eq!(seen.binaries_before_text, [FRAMES, FRAMES], "{} frames", seen.binaries.len());
    close_within(link, LIMIT);
}

/// A data channel that never drains does not let texts pile up without bound: past
/// `OUTBOUND_TEXT_BYTES` the link closes with the backlog's size.
#[test]
fn texts_for_a_channel_that_never_drains_overflow() {
    use portos_skydive_transport::str0m_transport::OUTBOUND_TEXT_BYTES;
    use std::sync::Arc;
    use std::sync::atomic::{AtomicBool, Ordering};
    const TEXT: usize = 64 * 1024;
    let profile = Profile::macos_recorded().unwrap();
    let mut config = loopback_config(&profile);
    let hold = Arc::new(AtomicBool::new(false));
    config.hold_channel = Some(Arc::clone(&hold));
    let mut transport = Str0mTransport::new(config).unwrap();
    let offer = transport.offer().unwrap();
    let peer = Peer::answer(&offer, Script::default());
    let link = Box::new(transport).start(&peer.answer).unwrap();
    wait_for(&link, |e| matches!(e, Inbound::ChannelOpen { .. }).then_some(()));
    hold.store(true, Ordering::Release);
    let text = format!(r#"{{"type":"telemetry.report","pad":"{}"}}"#, "x".repeat(TEXT));
    let mut sent = 0;
    let deadline = Instant::now() + LIMIT;
    let reason = loop {
        assert!(Instant::now() < deadline, "no overflow after {sent} bytes");
        // The link stops taking messages once it has closed.
        if sent <= 2 * OUTBOUND_TEXT_BYTES && link.send(Outbound::Text(text.clone())).is_ok() {
            sent += text.len();
        }
        if let Some(Inbound::Closed(reason)) = link.recv_timeout(Duration::from_millis(1)) {
            break reason;
        }
    };
    let CloseReason::OutboundBacklog { capacity, fill } = reason else { panic!("closed for another reason: {reason:?}") };
    assert_eq!(capacity, OUTBOUND_TEXT_BYTES);
    assert!(fill > OUTBOUND_TEXT_BYTES && fill <= OUTBOUND_TEXT_BYTES + text.len(), "{fill}");
    close_within(link, LIMIT);
}
