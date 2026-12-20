//! A viewer and a streamer over UDP on 127.0.0.1.
#![allow(clippy::cast_possible_truncation, clippy::cast_precision_loss, clippy::cast_sign_loss)]

use std::net::{IpAddr, Ipv4Addr};
use std::sync::atomic::Ordering;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant};

use crate::codec::contains_idr;
use crate::{MediaKind, MediaPacket, Streamer, StreamerSession, UdpPath, Viewer, ViewerOptions, ViewerSession};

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
