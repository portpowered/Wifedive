//! A viewer and a streamer over UDP on 127.0.0.1.
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]

use std::io;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, UdpSocket};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use skydive_turn::TurnSocket;
use skydive_turn::fake::FakeTurnServer;
use str0m::Candidate;

use crate::codec::contains_idr;
use crate::{
    Answerer, AnswererSession, Caller, CallerSession, MediaKind, MediaPacket, PacketPath, RtcError, Streamer, StreamerSession, UdpPath,
    Viewer, ViewerOptions, ViewerSession,
};

const DEADLINE: Duration = Duration::from_secs(20);
const W: u32 = 320;
const H: u32 = 240;

fn wait_until(what: &str, mut done: impl FnMut() -> bool) {
    let deadline = Instant::now() + DEADLINE;
    while !done() {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        thread::sleep(Duration::from_millis(10));
    }
}

fn pair() -> (ViewerSession, StreamerSession) {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (viewer, offer) = Viewer::offer(Box::new(UdpPath::bind(host).unwrap()), ViewerOptions::default()).unwrap();
    let (streamer, answer) = Streamer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    let session = viewer.accept(&answer).unwrap();
    wait_until("both sides to connect", || session.connected() && streamer.connected());
    (session, streamer)
}

fn tone(start: usize) -> Vec<i16> {
    (start..start + 960).map(|i| ((i as f64 * 440.0 * std::f64::consts::TAU / 48_000.0).sin() * 8000.0) as i16).collect()
}

fn picture(n: u32) -> Vec<u8> {
    let mut rgba = Vec::with_capacity((W * H * 4) as usize);
    for y in 0..H {
        for x in 0..W {
            let v = ((x + n * 4) / 16 + y / 16) % 2;
            rgba.extend_from_slice(&[if v == 0 { 220 } else { 30 }, (y * 255 / H) as u8, (x * 255 / W) as u8, 255]);
        }
    }
    rgba
}

#[test]
fn video_and_audio_flow_over_loopback_and_close_leaves_no_threads() {
    let (session, streamer) = pair();
    let packets: Arc<Mutex<Vec<MediaPacket>>> = Arc::default();
    let seen = Arc::clone(&packets);
    session.on_packet(move |p| seen.lock().unwrap().push(p));
    let frames = session.frames();
    let viewer_audio = session.audio();
    let streamer_audio = streamer.audio();
    assert!(session.frames().recv().is_err(), "a second frames() is closed");

    let (mut decoded, mut heard_by_viewer, mut heard_by_streamer) = (0usize, 0usize, 0usize);
    let drain = |decoded: &mut usize, by_viewer: &mut usize, by_streamer: &mut usize| {
        while let Ok(frame) = frames.try_recv() {
            assert_eq!((frame.width, frame.height), (W, H));
            assert_eq!(frame.rgba.len(), (W * H * 4) as usize);
            *decoded += 1;
        }
        *by_viewer += viewer_audio.try_iter().filter(|c| !c.pcm.is_empty()).count();
        *by_streamer += streamer_audio.try_iter().filter(|c| !c.pcm.is_empty()).count();
    };
    // 30 pictures at about 30 fps, with 20 ms of audio each way per picture.
    for n in 0..30u32 {
        streamer.push_frame(&picture(n), W, H);
        streamer.push_audio(&tone(n as usize * 960));
        session.send_audio(&tone(n as usize * 960));
        // A pacing rate, not a wait for state.
        thread::sleep(Duration::from_millis(33));
        drain(&mut decoded, &mut heard_by_viewer, &mut heard_by_streamer);
    }
    wait_until("decoded pictures and audio both ways", || {
        drain(&mut decoded, &mut heard_by_viewer, &mut heard_by_streamer);
        decoded >= 10 && heard_by_viewer > 0 && heard_by_streamer > 0
    });

    let packets = packets.lock().unwrap().clone();
    let video: Vec<_> = packets.iter().filter(|p| p.kind == MediaKind::Video).collect();
    assert!(!video.is_empty());
    assert!(video.iter().any(|p| contains_idr(&p.data)), "an IDR access unit");
    assert!(video.iter().all(|p| p.data.starts_with(&[0, 0, 0, 1]) || p.data.starts_with(&[0, 0, 1])), "Annex B");
    assert!(packets.iter().any(|p| p.kind == MediaKind::Audio));

    let (viewer_live, streamer_live) = (session.live_threads(), streamer.live_threads());
    assert_eq!(viewer_live.load(Ordering::SeqCst), 2);
    assert_eq!(streamer_live.load(Ordering::SeqCst), 2);
    session.close();
    streamer.close();
    assert_eq!(viewer_live.load(Ordering::SeqCst), 0, "viewer threads left after close");
    assert_eq!(streamer_live.load(Ordering::SeqCst), 0, "streamer threads left after close");
}

#[test]
fn stats_count_and_report_a_round_trip() {
    let (session, streamer) = pair();
    let frames = session.frames();
    let before = session.stats();
    let mut n = 0u32;
    wait_until("counters to rise and a round trip", || {
        streamer.push_frame(&picture(n), W, H);
        streamer.push_audio(&tone(0));
        session.send_audio(&tone(0));
        n += 1;
        while frames.try_recv().is_ok() {}
        let s = session.stats();
        s.video_frames > before.video_frames
            && s.audio_packets > before.audio_packets
            && s.bytes_in > before.bytes_in
            && s.bytes_out > before.bytes_out
            && s.rtt_ms.is_some()
    });
    let rtt = session.stats().rtt_ms.unwrap();
    assert!((0.0..1000.0).contains(&rtt), "loopback round trip {rtt} ms");
    session.request_keyframe();
    session.close();
    streamer.close();
}

#[test]
fn a_bad_offer_or_answer_is_an_sdp_error() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let err = Streamer::answer(Box::new(UdpPath::bind(host).unwrap()), "not sdp").err().unwrap();
    assert!(matches!(err, crate::RtcError::Sdp(_)), "{err}");
    let (viewer, _offer) = Viewer::offer(Box::new(UdpPath::bind(host).unwrap()), ViewerOptions::default()).unwrap();
    let err = viewer.accept("v=0 nonsense").err().unwrap();
    assert!(matches!(err, crate::RtcError::Sdp(_)), "{err}");
    let none = ViewerOptions { video: false, audio: false };
    assert!(Viewer::offer(Box::new(UdpPath::bind(host).unwrap()), none).is_err());
}

#[test]
fn ice_server_debug_hides_the_credential() {
    let server = crate::IceServer {
        urls: vec!["turn:turn.example:3478".into()],
        username: Some("user".into()),
        credential: Some("s3cret-value".into()),
    };
    let text = format!("{server:?}");
    assert!(!text.contains("s3cret-value"), "{text}");
    assert!(text.contains("turn.example"));
}

/// A STUN server on loopback that answers one Binding request with `mapped`.
fn fake_stun(mapped: std::net::SocketAddr) -> (std::net::SocketAddr, thread::JoinHandle<()>) {
    let socket = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let addr = socket.local_addr().unwrap();
    socket.set_read_timeout(Some(DEADLINE)).unwrap();
    let handle = thread::spawn(move || {
        let mut buf = [0u8; 1500];
        if let Ok((n, from)) = socket.recv_from(&mut buf)
            && let Some(id) = crate::stun::request_id(&buf[..n])
        {
            socket.send_to(&crate::stun::binding_success(&id, mapped), from).unwrap();
        }
    });
    (addr, handle)
}

#[test]
fn stun_adds_a_server_reflexive_candidate_to_the_offer_and_the_session_still_connects() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let mapped: std::net::SocketAddr = "203.0.113.9:4242".parse().unwrap();
    let (server, stun) = fake_stun(mapped);
    let path = UdpPath::bind_with_stun(host, &[server], Duration::from_secs(5)).unwrap();
    stun.join().unwrap();
    assert_eq!(path.reflexive_addr(), Some(mapped));
    let candidates = crate::PacketPath::candidates(&path);
    assert_eq!(candidates.len(), 2, "host and server-reflexive");

    let (viewer, offer) = Viewer::offer(Box::new(path), ViewerOptions::default()).unwrap();
    assert!(offer.contains("typ srflx") && offer.contains("203.0.113.9"), "the offer carries the public address");
    let (streamer, answer) = Streamer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    let session = viewer.accept(&answer).unwrap();
    wait_until("both sides to connect over the host candidate", || session.connected() && streamer.connected());
    assert!(session.sends_audio(), "the streamer takes our audio");
    session.close();
    streamer.close();
}

#[test]
fn no_stun_answer_leaves_only_the_host_candidate() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    // A socket that never answers.
    let silent = std::net::UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let path = UdpPath::bind_with_stun(host, &[silent.local_addr().unwrap()], Duration::from_millis(300)).unwrap();
    assert_eq!(path.reflexive_addr(), None);
    assert_eq!(crate::PacketPath::candidates(&path).len(), 1);
}

#[test]
fn a_video_only_session_sends_no_audio() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let opts = ViewerOptions { video: true, audio: false };
    let (viewer, offer) = Viewer::offer(Box::new(UdpPath::bind(host).unwrap()), opts).unwrap();
    let (streamer, answer) = Streamer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    let session = viewer.accept(&answer).unwrap();
    assert!(!session.sends_audio());
    session.close();
    streamer.close();
}

/// The address a container has where its host translates it on the way out.
const LINK_LOCAL: Ipv4Addr = Ipv4Addr::new(169, 254, 8, 1);

/// A peer that can only be reached through a TURN relay, and answers nobody else.
struct Relayed(TurnSocket);

impl Relayed {
    fn allocate(relay: &FakeTurnServer) -> Relayed {
        let local = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        Relayed(TurnSocket::allocate(local, relay.addr(), "user".into(), "pass".into(), Duration::from_secs(5)).unwrap())
    }
}

impl PacketPath for Relayed {
    fn candidates(&self) -> Vec<Candidate> {
        vec![Candidate::relayed(self.0.relayed_addr(), self.0.local_addr(), "udp").unwrap()]
    }

    /// Lets in whoever it sends to: the relay goes by the IP address and not by the port.
    fn send(&mut self, _from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        self.0.add_peer(to.ip()).map_err(io::Error::other)?;
        self.0.send_to(data, to)
    }

    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        Ok(self.0.recv_from(buf, timeout)?.map(|(n, peer)| (peer, self.0.relayed_addr(), n)))
    }
}

/// A picture and sound get across: the peers have answered each other's checks.
fn media_flows(session: &ViewerSession, streamer: &StreamerSession) {
    let frames = session.frames();
    let heard = streamer.audio();
    let mut n = 0u32;
    let (mut seen, mut spoken) = (false, false);
    wait_until("a picture one way and sound the other", || {
        streamer.push_frame(&picture(n), W, H);
        session.send_audio(&tone(n as usize * 960));
        n += 1;
        seen |= frames.try_recv().is_ok();
        spoken |= heard.try_iter().any(|c| !c.pcm.is_empty());
        seen && spoken
    });
}

/// A NAT that gives each destination another public port: what STUN learnt has the right address
/// and a port nobody listens on. The far side's checks go astray, and it has to answer ours.
#[test]
fn a_link_local_socket_behind_a_nat_with_a_port_per_destination_reaches_a_relayed_peer() {
    let relay = FakeTurnServer::spawn("user", "pass");
    let astray = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
    let mapped = astray.local_addr().unwrap();
    let (server, stun) = fake_stun(mapped);
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let path = UdpPath::bind_with_stun(host, &[server], Duration::from_secs(5)).unwrap().pretend_on(LINK_LOCAL);
    stun.join().unwrap();

    let (viewer, offer) = Viewer::offer(Box::new(path), ViewerOptions::default()).unwrap();
    assert!(offer.contains("192.0.2.1") && offer.contains(&format!(" {} typ srflx", mapped.port())), "{offer}");
    assert!(!offer.contains("169.254."), "{offer}");
    let (streamer, answer) = Streamer::answer(Box::new(Relayed::allocate(&relay)), &offer).unwrap();
    let session = viewer.accept(&answer).unwrap();
    wait_until("both sides to connect", || session.connected() && streamer.connected());
    media_flows(&session, &streamer);
    session.close();
    streamer.close();
}

/// Checks that arrive at a link-local socket are answered: the far side sends its own to it.
#[test]
fn a_link_local_socket_answers_the_checks_of_its_peer() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let path = UdpPath::bind(host).unwrap();
    let own = path.local_addr();
    let mut path = path.pretend_on(LINK_LOCAL);
    // As if STUN had learnt the port that is open to everybody.
    path.set_reflexive(own);
    let (viewer, offer) = Viewer::offer(Box::new(path), ViewerOptions::default()).unwrap();
    let (streamer, answer) = Streamer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    let session = viewer.accept(&answer).unwrap();
    wait_until("both sides to connect", || session.connected() && streamer.connected());
    media_flows(&session, &streamer);
    session.close();
    streamer.close();
}

fn call() -> (CallerSession, AnswererSession) {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (caller, offer) = Caller::offer(Box::new(UdpPath::bind(host).unwrap())).unwrap();
    let kinds: Vec<_> = offer.lines().filter_map(|l| l.strip_prefix("m=")).filter_map(|l| l.split(' ').next()).collect();
    assert_eq!(kinds, ["audio", "video", "application"]);
    assert!(offer.contains("a=sendonly") && offer.contains("typ host") && offer.contains("H264/90000"), "{offer}");
    let (answerer, answer) = Answerer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    (caller.accept(&answer).unwrap(), answerer)
}

#[test]
fn a_call_carries_pictures_sound_and_text_and_leaves_no_threads() {
    let (caller, answerer) = call();
    // Pushed before the session is up, and never again.
    caller.push_frame(picture(0), W, H);
    wait_until("the channel to open", || caller.channel_open() && answerer.channel_open());
    let (frames, heard, said) = (answerer.frames(), answerer.audio(), caller.audio());
    let (to_caller, to_answerer) = (caller.texts(), answerer.texts());
    caller.send_text("one".into()).unwrap();
    caller.send_text("two".into()).unwrap();
    answerer.send_text("three".into());
    assert_eq!(to_answerer.recv_timeout(DEADLINE).unwrap(), "one");
    assert_eq!(to_answerer.recv_timeout(DEADLINE).unwrap(), "two");
    assert_eq!(to_caller.recv_timeout(DEADLINE).unwrap(), "three");
    let first = frames.recv_timeout(DEADLINE).unwrap();
    assert_eq!((first.width, first.height), (W, H));

    // The picture stands still: a keyframe asked for shows it again.
    answerer.request_keyframe();
    assert!(frames.recv_timeout(DEADLINE).is_ok());

    let (mut n, mut by_caller, mut by_answerer) = (0, false, false);
    wait_until("sound both ways", || {
        caller.push_audio(&tone(n * 960));
        answerer.push_audio(&tone(n * 960));
        n += 1;
        by_caller |= said.try_iter().any(|c| c.pcm.iter().any(|s| s.abs() > 1000));
        by_answerer |= heard.try_iter().any(|c| c.pcm.iter().any(|s| s.abs() > 1000));
        by_caller && by_answerer
    });
    let live = caller.live_threads();
    assert_eq!(live.load(Ordering::SeqCst), 2);
    caller.close();
    assert_eq!(live.load(Ordering::SeqCst), 0, "threads left after close");
    wait_until("the other side to notice", || answerer.gone());
}

#[test]
fn a_caller_sends_few_pictures_however_many_it_is_given() {
    let (caller, answerer) = call();
    wait_until("both sides to connect", || caller.connected() && answerer.connected());
    let frames = answerer.frames();
    let started = Instant::now();
    let (mut n, mut seen) = (0, 0u32);
    while started.elapsed() < Duration::from_secs(1) {
        caller.push_frame(picture(n), W, H);
        n += 1;
        seen += frames.try_iter().count() as u32;
        thread::sleep(Duration::from_millis(5)); // the camera's pace
    }
    let most = started.elapsed().as_millis() as u32 / 125 + 2;
    assert!((1..=most).contains(&seen), "{seen} of {n} pictures");
}

#[test]
fn a_caller_learns_that_the_other_side_has_gone_and_keeps_what_it_said() {
    let (caller, answerer) = call();
    wait_until("the channel to open", || caller.channel_open() && answerer.channel_open());
    assert!(!caller.gone());
    answerer.send_text("goodbye".into());
    let received = caller.texts();
    assert_eq!(received.recv_timeout(DEADLINE).unwrap(), "goodbye");
    drop(answerer);
    wait_until("the caller to notice", || caller.gone());
    assert!(!caller.connected() && !caller.channel_open());
    assert!(matches!(caller.send_text("late".into()), Err(RtcError::Closed)));
}

#[test]
fn what_was_said_just_before_the_end_still_arrives() {
    for by_caller in [true, false] {
        let (caller, answerer) = call();
        wait_until("the channel to open", || caller.channel_open() && answerer.channel_open());
        let heard = if by_caller { answerer.texts() } else { caller.texts() };
        let words = ["one", "two", "goodbye"];
        // The one that spoke goes at once; the other stays to hear it.
        let _stays: Box<dyn std::any::Any> = if by_caller {
            for word in words {
                caller.send_text(word.into()).unwrap();
            }
            drop(caller);
            Box::new(answerer)
        } else {
            for word in words {
                answerer.send_text(word.into());
            }
            drop(answerer);
            Box::new(caller)
        };
        for word in words {
            assert_eq!(heard.recv_timeout(DEADLINE).unwrap(), word);
        }
    }
}

/// A path on which nothing gets out until then.
struct Broken(UdpPath, Arc<Mutex<Instant>>);

impl PacketPath for Broken {
    fn candidates(&self) -> Vec<Candidate> {
        self.0.candidates()
    }
    fn send(&mut self, from: SocketAddr, to: SocketAddr, data: &[u8]) -> io::Result<()> {
        if Instant::now() < *self.1.lock().unwrap() { Ok(()) } else { self.0.send(from, to, data) }
    }
    fn recv(&mut self, buf: &mut [u8], timeout: Duration) -> io::Result<Option<(SocketAddr, SocketAddr, usize)>> {
        self.0.recv(buf, timeout)
    }
}

fn breakable_call() -> (CallerSession, AnswererSession, Arc<Mutex<Instant>>) {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let broken = Arc::new(Mutex::new(Instant::now()));
    let path = Broken(UdpPath::bind(host).unwrap(), Arc::clone(&broken));
    let (caller, offer) = Caller::offer(Box::new(path)).unwrap();
    let (answerer, answer) = Answerer::answer(Box::new(UdpPath::bind(host).unwrap()), &offer).unwrap();
    let caller = caller.accept(&answer).unwrap();
    wait_until("the channel to open", || caller.channel_open() && answerer.channel_open());
    (caller, answerer, broken)
}

#[test]
fn what_was_said_last_is_sent_again_when_it_gets_lost() {
    let (caller, answerer, broken) = breakable_call();
    let heard = answerer.texts();
    caller.send_text("hello".into()).unwrap();
    assert_eq!(heard.recv_timeout(DEADLINE).unwrap(), "hello");

    *broken.lock().unwrap() = Instant::now() + Duration::from_millis(100);
    caller.send_text("goodbye".into()).unwrap();
    drop(caller);
    assert_eq!(heard.recv_timeout(DEADLINE).unwrap(), "goodbye");
}

#[test]
fn a_session_closes_in_time_when_the_other_side_no_longer_answers() {
    let (caller, _answerer, broken) = breakable_call();
    *broken.lock().unwrap() = Instant::now() + DEADLINE;
    caller.send_text("goodbye".into()).unwrap();
    let asked = Instant::now();
    drop(caller);
    assert!(asked.elapsed() < Duration::from_secs(4), "{:?}", asked.elapsed());
}

#[test]
fn a_bad_answer_is_an_sdp_error_that_quotes_nothing() {
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let (caller, _offer) = Caller::offer(Box::new(UdpPath::bind(host).unwrap())).unwrap();
    let error = caller.accept("v=0 s3cret").err().unwrap();
    assert!(matches!(error, RtcError::Sdp(_)) && !error.to_string().contains("s3cret"), "{error}");
}

#[test]
fn tmp_lost_datagrams() {
    use std::sync::atomic::{AtomicBool, AtomicU32, Ordering::SeqCst};
    let host = IpAddr::V4(Ipv4Addr::LOCALHOST);
    let done = Arc::new(AtomicBool::new(false));
    for _ in 0..6 {
        let done = Arc::clone(&done);
        std::thread::spawn(move || while !done.load(SeqCst) { std::hint::spin_loop() });
    }
    let (sent, got) = (Arc::new(AtomicU32::new(0)), Arc::new(AtomicU32::new(0)));
    let mut all = Vec::new();
    for k in 0..6u64 {
        let (mut to, mut from) = (UdpPath::bind(host).unwrap(), UdpPath::bind(host).unwrap());
        let (a, b) = (from.local_addr(), to.local_addr());
        let over = Arc::new(AtomicBool::new(false));
        let (o, s, g) = (Arc::clone(&over), Arc::clone(&sent), Arc::clone(&got));
        all.push(std::thread::spawn(move || {
            let (end, mut r) = (Instant::now() + Duration::from_secs(60), 7 + k);
            while Instant::now() < end {
                r ^= r << 13; r ^= r >> 7; r ^= r << 17;
                from.send(a, b, &[1; 100]).unwrap();
                s.fetch_add(1, SeqCst);
                std::thread::sleep(Duration::from_micros(r % 7000));
            }
            std::thread::sleep(Duration::from_secs(2));
            o.store(true, SeqCst);
        }));
        all.push(std::thread::spawn(move || {
            let mut buf = [0; 2000];
            loop {
                let last = over.load(SeqCst);
                if to.recv(&mut buf, Duration::from_millis(5)).unwrap().is_some() { g.fetch_add(1, SeqCst); } else if last { break; }
            }
        }));
    }
    for t in all { t.join().unwrap(); }
    done.store(true, SeqCst);
    let (sent, got) = (sent.load(SeqCst), got.load(SeqCst));
    eprintln!("RESULT sent {sent} lost {}", sent - got);
}
