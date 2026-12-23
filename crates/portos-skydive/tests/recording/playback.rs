use std::io;
use std::time::Instant;

use portos_skydive_session::recording::{Destination, Packet, Recording};
use portos_skydive_transport::str0m_transport::Str0mTransport;
use portos_skydive_transport::{FakeCredentials, Inbound, Link, Outbound, Profile, SignallingClient, Transport};
use portos_testkit::skydive::{FakeSkydive, Script};

use super::{call, no_secrets, wait_until};

pub(super) fn against_fake(reader: &mut Recording) {
    let fake = FakeSkydive::start(Script::input_text());
    let link = connect(&fake);
    let open = Instant::now() + call::LIMIT;
    loop {
        let left = open.saturating_duration_since(Instant::now());
        assert!(!left.is_zero(), "the fake playback channel did not open");
        if matches!(link.recv_timeout(left), Some(Inbound::ChannelOpen { .. })) {
            break;
        }
    }
    let start = Instant::now();
    let mut history = Vec::new();
    reader
        .play(|event| {
            if event.destination == Destination::Server {
                let target = start + event.at;
                while let Some(left) = target.checked_duration_since(Instant::now()).filter(|left| !left.is_zero()) {
                    let _ = link.recv_timeout(left);
                }
                let rtp_time = event.rtp_time.unwrap_or_default();
                let packet = match event.packet {
                    Packet::Text(msg) if msg["type"] == "session.close" => return Ok(()),
                    Packet::Text(msg) => Outbound::Text(msg.to_string()),
                    Packet::History(bytes) => {
                        history.push(bytes.clone());
                        Outbound::Binary(bytes)
                    }
                    Packet::Video { annex_b, mark } => Outbound::Video { annex_b, rtp_time, mark: Some(mark) },
                    Packet::Audio { opus, .. } => Outbound::Audio { opus, rtp_time, pcm: None },
                    Packet::ChannelOpen => return Ok(()),
                };
                link.send(packet).map_err(|_| io::ErrorKind::BrokenPipe)?;
            }
            Ok(())
        })
        .unwrap();
    assert_ne!(history.len(), 0);
    wait_until(|| {
        let seen = fake.seen();
        seen.binaries.len() >= history.len()
            && seen.video_frames > 0
            && seen.audio_packets > 0
            && seen.texts.iter().any(|t| t.contains("typed test words"))
            && seen.texts.iter().any(|t| t.contains(r#""type":"computer.command.results""#))
    });
    let seen = fake.seen();
    assert!(seen.binaries == history, "the fake must receive the rebuilt history frames");
    seen.texts.iter().for_each(|t| no_secrets(t.as_bytes()));
    link.close();
}

fn connect(fake: &FakeSkydive) -> Link {
    let mut profile = Profile::macos_recorded().unwrap();
    profile.endpoint = fake.endpoint();
    let mut transport = Str0mTransport::new(call::transport(&profile)).unwrap();
    let offer = transport.offer().unwrap();
    let body = profile.request_body(&profile.fresh_init(3), &offer).unwrap();
    let client = SignallingClient::new(profile).unwrap();
    let runtime = tokio::runtime::Builder::new_current_thread().enable_all().build().unwrap();
    let answer = runtime.block_on(client.post_offer(&FakeCredentials::dummy(), body)).unwrap();
    Box::new(transport).start(&answer.sdp).unwrap()
}
