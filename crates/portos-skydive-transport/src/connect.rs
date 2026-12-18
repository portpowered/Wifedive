//! Milestone M1 end to end: offer, `POST /realtime/sd`, answer, ICE and
//! DTLS, data channel open, `session.created`, startup telemetry,
//! `session.close`. The go/no-go for str0m (plan §10.2, risk R1).
//!
//! Media starts as soon as DTLS is up and is not gated on
//! `session.created`: the server sends that only once video RTP flows.
//! Video is [`StillPicture`] at 30 fps, audio Opus silence every 20 ms.
//!
//! The report holds timings, counters and event types only: never an id,
//! a header or an event body.

use std::fmt;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread;
use std::time::{Duration, Instant};

use serde_json::Value;

use crate::credentials::{CredentialSource, Secret};
use crate::error::SkydiveError;
use crate::events::{self, check_session_created, event_type, ntp_now_ms};
use crate::profile::SessionInit;
use crate::signalling::{PostStamps, SignallingClient};
use crate::str0m_transport::{Str0mConfig, Str0mTransport};
use crate::synthetic::{FRAME_RATE, OPUS_SILENCE, StillPicture};
use crate::transport::{CloseReason, Inbound, Link, LinkStats, Outbound, PhaseStamps, Transport};

/// The app's data channel budget (spec F14).
const DATA_CHANNEL_TIMEOUT: Duration = Duration::from_secs(8);
/// The app's `session.created` budget (spec F14).
const SESSION_CREATED_TIMEOUT: Duration = Duration::from_millis(1553);
/// How long the M1 probe keeps a session up after `session.created`.
const LINGER: Duration = Duration::from_millis(1500);
/// How long the M1 probe waits for `session.closed`.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(3);
/// An `a=candidate:` line's fields: foundation component transport priority address port typ kind.
const CANDIDATE_ADDRESS: usize = 4;
const CANDIDATE_KIND: usize = 7;
/// One synthetic audio packet: 20 ms of Opus at 48 kHz.
const AUDIO_PACKET: Duration = Duration::from_millis(20);
const AUDIO_PACKET_SAMPLES: u64 = 960;
/// The RTP video clock (RFC 6184).
const VIDEO_CLOCK_HZ: u64 = 90_000;
/// The longest pacing sleep, so `stop` is seen promptly.
const PACING_MAX: Duration = Duration::from_millis(5);

/// How an M1 run waits.
#[derive(Debug, Clone)]
pub struct M1Options {
    /// From the answer to the data channel opening (the app: 8 s).
    pub data_channel_timeout: Duration,
    /// From the data channel opening to `session.created` (the app:
    /// 1.553 s, "Timed out waiting for Skydive session.created.").
    pub session_created_timeout: Duration,
    /// How long to keep the session up after `session.created`, noting the
    /// server's event types, before `session.close`.
    pub linger: Duration,
    /// How long to wait for `session.closed` after `session.close`.
    pub close_timeout: Duration,
}

impl Default for M1Options {
    fn default() -> M1Options {
        M1Options {
            data_channel_timeout: DATA_CHANNEL_TIMEOUT,
            session_created_timeout: SESSION_CREATED_TIMEOUT,
            linger: LINGER,
            close_timeout: CLOSE_TIMEOUT,
        }
    }
}

/// Where the connect time went, each as the time since the offer started
/// (cumulative, not per stage). `None`: that point was never reached.
/// Only times: never an id, a header or SDP.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ConnectTimings {
    /// The local offer was made.
    pub offer_built: Option<Duration>,
    /// The POST went to the HTTP stack.
    pub post_sent: Option<Duration>,
    /// The response headers (the 201) arrived.
    pub response_headers: Option<Duration>,
    /// The answer body was read.
    pub answer_body: Option<Duration>,
    /// ICE connected.
    pub ice_connected: Option<Duration>,
    /// DTLS up.
    pub dtls_connected: Option<Duration>,
    /// SCTP up (can precede DTLS: SNAP).
    pub sctp_up: Option<Duration>,
    /// The data channel is usable (DTLS and SCTP both up).
    pub channel_open: Option<Duration>,
    /// `session.created` checked out.
    pub session_created: Option<Duration>,
}

impl fmt::Display for ConnectTimings {
    /// `post=…ms answer=…ms ice=…ms dtls=…ms dc=…ms created=…ms`
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let ms = |d: Option<Duration>| d.map_or_else(|| "-".to_owned(), |d| format!("{}", d.as_millis()));
        write!(
            f,
            "post={}ms answer={}ms ice={}ms dtls={}ms dc={}ms created={}ms",
            ms(self.response_headers),
            ms(self.answer_body),
            ms(self.ice_connected),
            ms(self.dtls_connected),
            ms(self.channel_open),
            ms(self.session_created)
        )
    }
}

/// What an M1 run measured.
#[derive(Debug, Clone, Default)]
pub struct M1Report {
    /// Offer made to 201 answer received (the POST).
    pub offer_to_answer: Option<Duration>,
    /// Answer to ICE and DTLS up.
    pub answer_to_connected: Option<Duration>,
    /// Answer to data channel open.
    pub answer_to_data_channel_open: Option<Duration>,
    /// Data channel open to `session.created`.
    pub data_channel_open_to_session_created: Option<Duration>,
    /// Offer made to data channel open (the app's startup telemetry field).
    pub offer_to_data_channel_open: Option<Duration>,
    /// `session.close` sent to `session.closed` received.
    pub close_to_closed: Option<Duration>,
    /// The server's event types, in order (bodies are not kept).
    pub server_events: Vec<String>,
    /// Binary messages from the server.
    pub server_binary_messages: u64,
    /// How the transport ended.
    pub closed: Option<CloseReason>,
    pub stats: LinkStats,
    /// Where the connect time went.
    pub timings: ConnectTimings,
    /// The first failure, if any (no secrets: see [`SkydiveError`]).
    pub error: Option<SkydiveError>,
    /// The answer's shape: its m-lines, setup, ICE-lite flag and candidate
    /// kinds (no ICE credentials, fingerprints or addresses).
    pub answer_shape: Vec<String>,
    /// The answer's session id (`Debug` prints `<redacted>`): for a test's leak scan, never for a log.
    pub session_id: Option<Secret>,
}

impl M1Report {
    /// The go/no-go: `session.created` came and checked out.
    #[must_use]
    pub fn session_established(&self) -> bool {
        self.data_channel_open_to_session_created.is_some() && self.error.is_none()
    }
}

/// Runs M1 once. Errors before the answer (no credentials, a rejected or
/// unknown POST) are returned; after it, failures are in the report.
pub async fn run_m1(
    client: &SignallingClient,
    credentials: &dyn CredentialSource,
    config: Str0mConfig,
    init: &SessionInit,
    options: M1Options,
) -> Result<M1Report, SkydiveError> {
    let profile = client.profile();
    let screen = profile.screen;
    let connect_budget = config.connect_timeout;
    let origin = Instant::now();
    let mut transport = Str0mTransport::new(config)?;
    let offer = transport.offer()?;
    let offered = Instant::now();
    let body = profile.request_body(init, &offer)?;
    let request_history = profile.session_body(init)["history"].clone();
    let revision = init.state_snapshot["revision"].as_i64().unwrap_or_default();
    let mut post = PostStamps::default();
    let answer = match client.post_offer_stamped(credentials, body, &mut post).await {
        Ok(answer) => answer,
        Err(e) => {
            // A failed POST still has a breakdown: where its time went.
            tracing::info!("skydive connect: {}", connect_timings(&M1Report::default(), origin, offered, &post));
            return Err(e);
        }
    };
    let answered = Instant::now();
    let mut report = M1Report {
        offer_to_answer: Some(answered - offered),
        answer_shape: answer_shape(&answer.sdp),
        session_id: Some(Secret::new(answer.session_id.clone())),
        ..M1Report::default()
    };
    let link = Box::new(transport).start(&answer.sdp)?;

    let expected = Expected {
        connect_budget,
        screen: (screen.width, screen.height),
        session_id: answer.session_id,
        revision,
        history: request_history,
    };
    tokio::task::spawn_blocking(move || {
        drive(&link, &mut report, &options, (offered, answered), &expected);
        report.stats = link.stats();
        report.timings = connect_timings(&report, origin, offered, &post);
        tracing::info!("skydive connect: {}", report.timings);
        link.close();
        report
    })
    .await
    .map_err(|e| SkydiveError::Transport(format!("the session task failed: {e}")))
}

/// The timings of a finished run, from the stamps each part kept.
fn connect_timings(report: &M1Report, origin: Instant, offered: Instant, post: &PostStamps) -> ConnectTimings {
    let since = |at: Option<Instant>| at.map(|at| at.saturating_duration_since(origin));
    let phases = report.stats.phases;
    // The report's own times are measured from `offered`, which is
    // `offer_built` after `origin`.
    let offer_built = offered.saturating_duration_since(origin);
    let channel_open = report.offer_to_data_channel_open.map(|d| offer_built + d);
    ConnectTimings {
        offer_built: Some(offer_built),
        post_sent: since(post.post_sent),
        response_headers: since(post.response_headers),
        answer_body: since(post.answer_body),
        ice_connected: since(phases.ice_connected),
        dtls_connected: since(phases.dtls_connected),
        sctp_up: since(phases.sctp_up),
        channel_open,
        session_created: channel_open.zip(report.data_channel_open_to_session_created).map(|(open, created)| open + created),
    }
}

/// Which stage a connect that went nowhere was stuck in: ICE until it
/// connects, then DTLS, then the data channel.
#[must_use]
pub fn stuck_stage(phases: PhaseStamps) -> &'static str {
    match (phases.ice_connected, phases.dtls_connected) {
        (None, _) => "ICE",
        (Some(_), None) => "DTLS",
        (Some(_), Some(_)) => "DC open",
    }
}

fn stage_timeout(stage: &'static str, budget: Duration) -> SkydiveError {
    SkydiveError::StageTimeout { stage, budget_ms: millis(budget) }
}

/// What the server's `session.created` must match, and the display the video is for.
struct Expected {
    /// The transport's own ICE+DTLS budget, for a `ConnectTimeout` it reports.
    connect_budget: Duration,
    screen: (u32, u32),
    session_id: String,
    revision: i64,
    history: Value,
}

fn drive(link: &Link, report: &mut M1Report, options: &M1Options, (offered, answered): (Instant, Instant), expected: &Expected) {
    let connected = Arc::new(AtomicBool::new(false));
    let keyframe = Arc::new(AtomicBool::new(false));
    let stop = Arc::new(AtomicBool::new(false));
    let media = start_media(link, expected.screen, &connected, &keyframe, &stop);
    let mut driver = Driver {
        link,
        report,
        options,
        offered,
        answered,
        expected,
        connected: &connected,
        keyframe: &keyframe,
        channel_open: None,
        created: None,
        close_sent: None,
    };
    loop {
        let now = Instant::now();
        let deadline = driver.deadline();
        if now >= deadline {
            if driver.on_deadline(now) {
                break;
            }
            continue;
        }
        let Some(event) = link.recv_timeout(deadline - now) else { continue };
        if driver.on_event(event) {
            break;
        }
    }
    stop.store(true, Ordering::Relaxed);
    if let Some(media) = media {
        let _ = media.join();
    }
}

/// The session's progress: when the data channel opened, when `session.created` came, when
/// `session.close` went out.
struct Driver<'a> {
    link: &'a Link,
    report: &'a mut M1Report,
    options: &'a M1Options,
    offered: Instant,
    answered: Instant,
    expected: &'a Expected,
    connected: &'a AtomicBool,
    keyframe: &'a AtomicBool,
    channel_open: Option<Instant>,
    created: Option<Instant>,
    close_sent: Option<Instant>,
}

impl Driver<'_> {
    /// Records the first error only.
    fn fail(&mut self, e: SkydiveError) {
        if self.report.error.is_none() {
            self.report.error = Some(e);
        }
    }

    fn send_close(&mut self, at: Instant) {
        let _ = self.link.send(Outbound::Text(events::session_close()));
        self.close_sent = Some(at);
    }

    /// What is due next.
    fn deadline(&self) -> Instant {
        match (self.channel_open, self.created, self.close_sent) {
            (None, _, _) => self.answered + self.options.data_channel_timeout,
            (Some(open), None, _) => open + self.options.session_created_timeout,
            (Some(_), Some(at), None) => at + self.options.linger,
            (_, _, Some(sent)) => sent + self.options.close_timeout,
        }
    }

    /// The deadline passed: fail or close, as the stage says. `true` ends the session.
    fn on_deadline(&mut self, now: Instant) -> bool {
        match (self.channel_open, self.created, self.close_sent) {
            (None, _, _) => {
                self.fail(stage_timeout(stuck_stage(self.link.stats().phases), self.options.data_channel_timeout));
                true
            }
            (Some(_), None, None) => {
                self.fail(stage_timeout("session.created", self.options.session_created_timeout));
                self.send_close(now);
                false
            }
            (Some(_), Some(_), None) => {
                self.send_close(now);
                false
            }
            (_, _, Some(_)) => true,
        }
    }

    /// `true` ends the session.
    fn on_event(&mut self, event: Inbound) -> bool {
        match event {
            Inbound::Connected { at } => {
                self.report.answer_to_connected = Some(at.saturating_duration_since(self.answered));
                self.connected.store(true, Ordering::Relaxed);
            }
            Inbound::ChannelOpen { at } => {
                self.channel_open = Some(at);
                self.report.answer_to_data_channel_open = Some(at.saturating_duration_since(self.answered));
                self.report.offer_to_data_channel_open = Some(at.saturating_duration_since(self.offered));
            }
            Inbound::Text(text) | Inbound::ReceivedText { text, .. } => return self.on_text(&text),
            Inbound::Binary(_) => self.report.server_binary_messages += 1,
            Inbound::KeyframeRequest => self.keyframe.store(true, Ordering::Relaxed),
            Inbound::InspectWritten { .. } | Inbound::Audio { .. } | Inbound::Buffered { .. } => {}
            Inbound::Closed(reason) => {
                if reason == CloseReason::ConnectTimeout {
                    self.fail(stage_timeout(stuck_stage(self.link.stats().phases), self.expected.connect_budget));
                }
                self.report.closed = Some(reason);
                return true;
            }
        }
        false
    }

    /// `true` ends the session.
    fn on_text(&mut self, text: &str) -> bool {
        let kind = event_type(text).unwrap_or_else(|| "(untyped)".into());
        self.report.server_events.push(kind.clone());
        if self.created.is_none() && self.close_sent.is_none() {
            self.on_first_text(text);
        } else if kind == "session.closed" {
            if let Some(sent) = self.close_sent {
                self.report.close_to_closed = Some(sent.elapsed());
            } else {
                self.fail(SkydiveError::Session { reason: "SERVER_CLOSED", detail: "the server closed the session".into() });
            }
            return true;
        }
        false
    }

    /// The first message after the channel opened must be `session.created`: check it and send the
    /// startup telemetry, or close.
    fn on_first_text(&mut self, text: &str) {
        let at = Instant::now();
        let open = self.channel_open.unwrap_or(at);
        let expected = self.expected;
        match check_session_created(text, &expected.session_id, expected.revision, &expected.history) {
            Ok(_) => {
                self.created = Some(at);
                let dc_to_created = at.saturating_duration_since(open);
                self.report.data_channel_open_to_session_created = Some(dc_to_created);
                let offer_to_dc = open.saturating_duration_since(self.offered);
                let telemetry = events::startup_telemetry(millis(offer_to_dc), millis(dc_to_created), ntp_now_ms());
                let _ = self.link.send(Outbound::Text(telemetry));
            }
            Err(e) => {
                self.fail(e);
                self.send_close(at);
            }
        }
    }
}

/// The lines of `sdp` that say how the session is shaped, without the
/// ICE credentials, fingerprints or addresses.
#[must_use]
pub fn answer_shape(sdp: &str) -> Vec<String> {
    let mut addresses: Vec<String> = Vec::new();
    sdp.lines()
        .filter_map(|line| {
            let line = line.trim_end();
            if line.starts_with("m=")
                || line.starts_with("a=setup:")
                || line == "a=ice-lite"
                || line.starts_with("a=group:")
                || line == "a=sendrecv"
                || line == "a=recvonly"
                || line == "a=sendonly"
                || line.starts_with("a=rtpmap:")
                || line.starts_with("a=max-message-size")
            {
                Some(line.to_owned())
            } else if line.starts_with("a=sctp-init:") {
                Some("a=sctp-init:<present>".to_owned())
            } else if let Some(c) = line.strip_prefix("a=candidate:") {
                // foundation component transport priority address port typ kind ...
                let f: Vec<&str> = c.split(' ').collect();
                let address = f.get(CANDIDATE_ADDRESS).copied().unwrap_or("?");
                let family = if address.contains(':') { "ipv6" } else { "ipv4" };
                // Which distinct address, by order of appearance; not the address.
                let index = addresses.iter().position(|a| a == address).unwrap_or_else(|| {
                    addresses.push(address.to_owned());
                    addresses.len() - 1
                });
                Some(format!(
                    "a=candidate: {} {family} address#{index} {}",
                    f.get(2).unwrap_or(&"?"),
                    f.get(CANDIDATE_KIND).unwrap_or(&"?")
                ))
            } else {
                None
            }
        })
        .collect()
}

fn millis(d: Duration) -> u64 {
    u64::try_from(d.as_millis()).unwrap_or(u64::MAX)
}

/// Feeds 30 fps video and 50 pps silence from DTLS up until `stop`, the
/// first picture a keyframe.
fn start_media(
    link: &Link,
    screen: (u32, u32),
    connected: &Arc<AtomicBool>,
    keyframe: &Arc<AtomicBool>,
    stop: &Arc<AtomicBool>,
) -> Option<thread::JoinHandle<()>> {
    let out = link.sender();
    let (connected, keyframe, stop) = (Arc::clone(connected), Arc::clone(keyframe), Arc::clone(stop));
    thread::Builder::new()
        .name("skydive-media".into())
        .spawn(move || {
            let frame = Duration::from_secs(1) / FRAME_RATE;
            let audio = AUDIO_PACKET;
            while !connected.load(Ordering::Relaxed) {
                if stop.load(Ordering::Relaxed) {
                    return;
                }
                thread::sleep(Duration::from_millis(1));
            }
            let start = Instant::now();
            let mut picture = StillPicture::new(screen.0, screen.1);
            let (mut next_frame, mut next_audio) = (start, start);
            let (mut frames, mut packets) = (0u64, 0u64);
            while !stop.load(Ordering::Relaxed) {
                let now = Instant::now();
                if now >= next_frame {
                    if keyframe.swap(false, Ordering::Relaxed) {
                        picture.request_keyframe();
                    }
                    let elapsed_us = u64::try_from(now.duration_since(start).as_micros()).unwrap_or(u64::MAX);
                    let (annex_b, _) = picture.next_access_unit(ntp_now_ms(), elapsed_us);
                    if out
                        .try_send(Outbound::Video { annex_b, rtp_time: frames * VIDEO_CLOCK_HZ / u64::from(FRAME_RATE), mark: None })
                        .is_err()
                    {
                        picture.request_keyframe();
                    }
                    frames += 1;
                    next_frame += frame;
                }
                if now >= next_audio {
                    let _ = out.try_send(Outbound::Audio {
                        opus: OPUS_SILENCE.to_vec(),
                        rtp_time: packets * AUDIO_PACKET_SAMPLES,
                        pcm: Vec::new(),
                    });
                    packets += 1;
                    next_audio += audio;
                }
                // A pacing wait for the next frame or packet, not a wait
                // for state.
                let wake = next_frame.min(next_audio);
                thread::sleep(wake.saturating_duration_since(Instant::now()).min(PACING_MAX));
            }
        })
        .ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_stuck_connect_is_attributed_to_its_stage() {
        let now = Instant::now();
        let mut phases = PhaseStamps::default();
        assert_eq!(stuck_stage(phases), "ICE");
        phases.sctp_up = Some(now); // SNAP: SCTP can precede ICE and DTLS
        assert_eq!(stuck_stage(phases), "ICE");
        phases.ice_connected = Some(now);
        assert_eq!(stuck_stage(phases), "DTLS");
        phases.dtls_connected = Some(now);
        assert_eq!(stuck_stage(phases), "DC open");
        assert_eq!(stage_timeout("DTLS", Duration::from_millis(8000)), SkydiveError::StageTimeout { stage: "DTLS", budget_ms: 8000 });
    }

    #[test]
    fn the_answer_shape_hides_addresses_and_secrets() {
        let sdp = "v=0\r\na=ice-lite\r\na=group:BUNDLE 0 1\r\nm=audio 9 UDP/TLS/RTP/SAVPF 111\r\na=setup:active\r\n\
            a=ice-ufrag:SECRETUFRAG\r\na=ice-pwd:SECRETPWD\r\na=fingerprint:sha-256 AB:CD\r\n\
            a=candidate:1 1 udp 2130706431 203.0.113.7 3478 typ host\r\n\
            a=candidate:2 1 tcp 2130706431 203.0.113.7 443 typ host tcptype passive\r\n\
            a=candidate:3 1 udp 2130706431 2001:db8::1 3478 typ host\r\na=sctp-init:secretish\r\n";
        let shape = answer_shape(sdp).join("\n");
        for secret in ["SECRETUFRAG", "SECRETPWD", "AB:CD", "203.0.113.7", "2001:db8", "3478", "secretish"] {
            assert!(!shape.contains(secret), "{secret} leaked: {shape}");
        }
        assert!(shape.contains("a=candidate: udp ipv4 address#0 host"));
        assert!(shape.contains("a=candidate: tcp ipv4 address#0 host"));
        assert!(shape.contains("a=candidate: udp ipv6 address#1 host"));
        assert!(shape.contains("a=setup:active"));
    }
}
