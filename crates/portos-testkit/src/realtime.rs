//! A fake `OpenAI` realtime peer, for the droid's voice page.
//!
//! The droid's page makes a WebRTC offer with the microphone and an
//! `oai-events` data channel; the real realtime server answers it, then
//! talks over that channel. [`FakePeer`] answers the same offer on loopback
//! with `str0m`, accepts the channel, sends a scripted sequence of server
//! events and appends every message the page sends to a file, one JSON
//! message a line. It sends no audio: the page drives the subtitles, the
//! speaking flag and barge-in from the events alone. It names no
//! `max-message-size`, so the page's messages must fit the default 64 KiB.
//!
//! Two scripts, one per protocol: [`barge_in_script`] in the Realtime API's
//! events (Codex realtime `v2`, `voice = "realtime"`) and [`live_script`] in
//! GPT-Live's (`v3`, `voice = "live"`). `portos-fake-codex` answers
//! `thread/realtime/start` with the one for its `version`, so the whole path
//! (page, worker, Codex, realtime peer) runs in tests. A third,
//! [`live_long_script`], is one long GPT-Live reply said at its pace, for
//! the subtitles' timing.
//!
//! The page reads its events on its own thread, which a slow machine can
//! hold up (loading the character, say), so a script times what follows
//! the droid's first words from when the page read them: the tests' probe
//! sends [`READ_TYPE`] back when it reads a reply's start, and the script
//! holds at [`Step::sync`] until it does.

use std::fs::{File, OpenOptions};
use std::io::{ErrorKind, Write};
use std::net::{Ipv4Addr, SocketAddr, UdpSocket};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use serde_json::{Value, json};
use str0m::change::SdpOffer;
use str0m::channel::ChannelId;
use str0m::net::{Protocol, Receive};
use str0m::{Candidate, Event, IceConnectionState, Input, Output, Rtc, RtcConfig};

/// The file in `CODEX_HOME` the fake Codex's peer appends the page's
/// messages to.
pub const RECEIVED_FILE: &str = "realtime-received.jsonl";

/// The file next to [`RECEIVED_FILE`] where the peer notes how its call
/// went (opened, the script sent, why it ended), for a test that times out.
pub const PEER_LOG_FILE: &str = "realtime-peer.log";

/// The largest data-channel message when the SDP names none (RFC 8841):
/// the most the peer takes.
pub const DEFAULT_MESSAGE_MAX: u32 = 64 * 1024;

/// The message the tests' page probe sends on the data channel when it has
/// read the first reply's start; the peer keeps it out of the record.
pub const READ_TYPE: &str = "probe.read";

/// The type of a [`Step::sync`] step, which is never sent.
const SYNC_TYPE: &str = "fake.sync";
/// The longest a script holds at its [`Step::sync`] step for a page that
/// sends no [`READ_TYPE`] (one without the probe).
const SYNC_WAIT: Duration = Duration::from_secs(10);

/// The longest a fake call lasts.
const LIFETIME: Duration = Duration::from_mins(3);
/// The longest the peer waits for the socket before it looks at the script
/// and the stop flag again.
const PUMP: Duration = Duration::from_millis(5);

/// One scripted server event, `at` after the script's time 0: when the data
/// channel opened, moved later if the page read the droid's first words
/// late (see [`Step::sync`]).
#[derive(Debug, Clone)]
pub struct Step {
    pub at: Duration,
    pub event: Value,
}

impl Step {
    /// Sends nothing: the script holds here until the page says it read
    /// the reply's start ([`READ_TYPE`]), then moves its time 0 so that this
    /// step was due then. The steps after it keep their distance from it on
    /// the page's clock, however late the page read the ones before.
    #[must_use]
    pub fn sync(at: Duration) -> Step {
        Step { at, event: json!({"type": SYNC_TYPE}) }
    }

    fn is_sync(&self) -> bool {
        self.event["type"] == SYNC_TYPE
    }
}

/// The words and times of [`barge_in_script`], for the tests that check
/// what the page made of it.
pub mod script {
    /// The droid's first reply, `resp_1`: three lines, cut after the second.
    pub const FIRST: &str = "Hello there, I am the droid.";
    pub const SECOND: &str = "I can see you now.";
    /// Due 3.2 s into the reply's audio; the barge-in comes at 2.6 s.
    pub const CUT: &str = "This third line belongs to the cut reply.";
    /// `resp_1` text that arrives after the cut: it never shows.
    pub const AFTER_CUT: &str = "Words after the cut never show.";
    /// The second reply, `resp_2`, with the older event names.
    pub const NEXT: &str = "Okay, I stopped.";
    /// When `resp_1`'s audio starts, after the channel opens.
    pub const STARTED_MS: u64 = 500;
    /// When the user starts speaking over it.
    pub const BARGE_IN_MS: u64 = STARTED_MS + 2600;
    /// When the server cuts the reply off (`v2`: clears its audio; `v3`:
    /// ends the droid's turn).
    pub const CUT_MS: u64 = BARGE_IN_MS + 50;
    /// When `resp_2`'s audio starts and stops.
    pub const NEXT_MS: u64 = BARGE_IN_MS + 2000;
    /// `v2`: the user seems to start speaking during `resp_2`, but the
    /// server does not cut it (a false trigger): the droid talks on.
    pub const FALSE_TRIGGER_MS: u64 = NEXT_MS + 300;
    pub const END_MS: u64 = NEXT_MS + 1500;
    /// `v3`: when the pieces of the first reply arrive, as it says them.
    pub const LIVE_FIRST_MS: u64 = STARTED_MS + 200;
    pub const LIVE_SECOND_MS: u64 = STARTED_MS + 2000;
    /// When the fake Codex calls the `gesture` tool in a call (with
    /// `fake-gesture-in-call`): while the first reply is being said.
    pub const GESTURE_MS: u64 = STARTED_MS + 1000;
}

/// The droid starts a reply of three lines, the user talks over it after
/// the second (`speech_started`, then the server clears its audio and
/// cancels the response), more of the cut reply's words arrive late, and a
/// second reply follows, which a false trigger does not cut.
#[must_use]
pub fn barge_in_script() -> Vec<Step> {
    use script::{AFTER_CUT, BARGE_IN_MS, CUT, CUT_MS, END_MS, FALSE_TRIGGER_MS, FIRST, NEXT, NEXT_MS, SECOND, STARTED_MS};
    let at = |ms: u64, event: Value| Step { at: Duration::from_millis(ms), event };
    let delta = |id: &str, item: &str, text: &str| {
        json!({"type": "response.output_audio_transcript.delta", "response_id": id, "item_id": item,
            "output_index": 0, "content_index": 0, "delta": text})
    };
    vec![
        at(STARTED_MS, json!({"type": "output_audio_buffer.started", "response_id": "resp_1"})),
        at(STARTED_MS, delta("resp_1", "item_1", &format!("{FIRST} "))),
        at(STARTED_MS, delta("resp_1", "item_1", &format!("{SECOND} "))),
        Step::sync(Duration::from_millis(STARTED_MS)),
        at(STARTED_MS + 50, delta("resp_1", "item_1", &format!("{CUT} "))),
        at(BARGE_IN_MS, json!({"type": "input_audio_buffer.speech_started", "audio_start_ms": BARGE_IN_MS, "item_id": "item_u1"})),
        at(CUT_MS, json!({"type": "output_audio_buffer.cleared", "response_id": "resp_1"})),
        at(CUT_MS + 10, json!({"type": "response.done", "response": {"id": "resp_1", "status": "cancelled"}})),
        at(BARGE_IN_MS + 150, delta("resp_1", "item_1", AFTER_CUT)),
        at(
            BARGE_IN_MS + 200,
            json!({"type": "response.output_audio_transcript.done", "response_id": "resp_1", "item_id": "item_1",
                "transcript": format!("{FIRST} {SECOND} {CUT} {AFTER_CUT}")}),
        ),
        at(
            BARGE_IN_MS + 600,
            json!({"type": "input_audio_buffer.speech_stopped", "audio_end_ms": BARGE_IN_MS + 600, "item_id": "item_u1"}),
        ),
        at(NEXT_MS, json!({"type": "output_audio_buffer.started", "response_id": "resp_2"})),
        at(NEXT_MS, json!({"type": "response.audio_transcript.delta", "response_id": "resp_2", "item_id": "item_2", "delta": NEXT})),
        at(
            NEXT_MS + 50,
            json!({"type": "response.audio_transcript.done", "response_id": "resp_2", "item_id": "item_2", "transcript": NEXT}),
        ),
        at(
            FALSE_TRIGGER_MS,
            json!({"type": "input_audio_buffer.speech_started", "audio_start_ms": FALSE_TRIGGER_MS, "item_id": "item_u2"}),
        ),
        at(
            FALSE_TRIGGER_MS + 300,
            json!({"type": "input_audio_buffer.speech_stopped", "audio_end_ms": FALSE_TRIGGER_MS + 300, "item_id": "item_u2"}),
        ),
        at(END_MS, json!({"type": "output_audio_buffer.stopped", "response_id": "resp_2"})),
        at(END_MS + 10, json!({"type": "response.done", "response": {"id": "resp_2", "status": "completed"}})),
    ]
}

/// [`barge_in_script`] as GPT-Live tells it: the droid's words arrive in
/// pieces as it says them, each its own item, the first before its turn's
/// `turn.created`. The user's turn starts after the second line and the
/// server ends the droid's turn (there is no barge-in event); a second
/// reply follows. Ends with `session.usage.updated`.
#[must_use]
pub fn live_script() -> Vec<Step> {
    use script::{BARGE_IN_MS, CUT_MS, END_MS, FIRST, LIVE_FIRST_MS, LIVE_SECOND_MS, NEXT, NEXT_MS, SECOND, STARTED_MS};
    let at = |ms: u64, event: Value| Step { at: Duration::from_millis(ms), event };
    let piece =
        |id: &str, text: &str| json!({"type": "output_transcript.added", "item": {"id": id, "text": text, "type": "output_transcript"}});
    let turn = |kind: &str, id: &str, role: &str, transcript: &str| json!({"type": kind, "turn": {"id": id, "role": role, "start_ms": 0, "end_ms": 0, "transcript": transcript}});
    let (head, tail) = FIRST.split_at(FIRST.find(' ').unwrap_or(0) + 1);
    vec![
        at(STARTED_MS, piece("ot_1", head)),
        Step::sync(Duration::from_millis(STARTED_MS)),
        at(STARTED_MS + 20, turn("turn.created", "turn_a1", "assistant", "")),
        at(LIVE_FIRST_MS, piece("ot_2", &format!("{tail} "))),
        at(LIVE_SECOND_MS, piece("ot_3", &format!("{SECOND} "))),
        at(BARGE_IN_MS, turn("turn.created", "turn_u1", "user", "")),
        at(BARGE_IN_MS + 20, json!({"type": "input_transcript.added", "item": {"id": "it_1", "text": "Stop", "type": "input_transcript"}})),
        at(CUT_MS, turn("turn.done", "turn_a1", "assistant", &format!("{FIRST} {SECOND}"))),
        at(CUT_MS + 300, turn("turn.done", "turn_u1", "user", "Stop")),
        at(NEXT_MS, piece("ot_4", &format!("{NEXT} "))),
        at(NEXT_MS + 20, turn("turn.created", "turn_a2", "assistant", "")),
        at(END_MS, turn("turn.done", "turn_a2", "assistant", NEXT)),
        at(END_MS + 10, json!({"type": "session.usage.updated", "usage": {}})),
    ]
}

/// The words and pace of [`live_long_script`].
pub mod long {
    /// The reply: two sentences of two clauses each, said a word at a time.
    pub const WORDS: &str = concat!(
        "The sun hangs low over a calm horizon, turning the water a soft wash of orange and pink. ",
        "Small waves roll in slow and even, leaving thin lace on the sand."
    );
    /// How long a character takes to say, as GPT-Live says it.
    pub const MS_PER_CHAR: u64 = 65;
    /// The pause after a sentence and after a clause.
    pub const SENTENCE_PAUSE_MS: u64 = 400;
    pub const CLAUSE_PAUSE_MS: u64 = 250;
}

/// Each word of [`long::WORDS`] as GPT-Live sends it (with its leading
/// space), and when, from the reply's start: at [`long::MS_PER_CHAR`], with
/// a pause after each sentence and clause.
#[must_use]
pub fn long_pieces() -> Vec<(u64, String)> {
    pieces_of(long::WORDS)
}

/// [`long_pieces`] for any `words`. Text with no spaces (Chinese, Japanese)
/// is one piece.
fn pieces_of(words: &str) -> Vec<(u64, String)> {
    let mut at = 0;
    words
        .split(' ')
        .map(|w| {
            let piece = (at, format!(" {w}"));
            at += (w.chars().count() as u64 + 1) * long::MS_PER_CHAR;
            if w.ends_with('.') {
                at += long::SENTENCE_PAUSE_MS;
            } else if w.ends_with(',') {
                at += long::CLAUSE_PAUSE_MS;
            }
            piece
        })
        .collect()
}

/// One long GPT-Live reply ([`long::WORDS`]), its words arriving one by one
/// as it says them ([`long_pieces`]), from [`script::STARTED_MS`]; then its
/// turn ends. Ends with `session.usage.updated`.
#[must_use]
pub fn live_long_script() -> Vec<Step> {
    live_reply_script(long::WORDS)
}

/// [`live_long_script`] with `words` as the reply: the subtitles' readings
/// over Chinese, Japanese and Korean, say.
#[must_use]
pub fn live_reply_script(words: &str) -> Vec<Step> {
    use script::STARTED_MS;
    let at = |ms: u64, event: Value| Step { at: Duration::from_millis(ms), event };
    let pieces = pieces_of(words);
    let end = STARTED_MS + pieces.last().map_or(0, |p| p.0) + 1500;
    let mut steps = Vec::new();
    for (i, (ms, text)) in pieces.into_iter().enumerate() {
        steps.push(at(
            STARTED_MS + ms,
            json!({"type": "output_transcript.added", "item": {"id": format!("ot_{i}"), "text": text, "type": "output_transcript"}}),
        ));
        if i == 0 {
            steps.push(Step::sync(Duration::from_millis(STARTED_MS)));
            steps.push(at(
                STARTED_MS + 20,
                json!({"type": "turn.created", "turn": {"id": "turn_a1", "role": "assistant", "start_ms": 0, "end_ms": 0, "transcript": ""}}),
            ));
        }
    }
    steps.push(at(
        end,
        json!({"type": "turn.done", "turn": {"id": "turn_a1", "role": "assistant", "start_ms": 0, "end_ms": 0, "transcript": words}}),
    ));
    steps.push(at(end + 10, json!({"type": "session.usage.updated", "usage": {}})));
    steps
}

/// A running fake call; dropping it hangs up.
pub struct FakePeer {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
    opened: Arc<OnceLock<Instant>>,
}

impl FakePeer {
    /// Answers `offer` (the page's SDP) on loopback and starts the call on
    /// its own thread. Returns the SDP answer. Each message the page sends
    /// on the data channel is appended to `record`, one a line.
    pub fn answer(offer: &str, script: Vec<Step>, record: &Path) -> Result<(String, FakePeer), String> {
        let socket = UdpSocket::bind((Ipv4Addr::LOCALHOST, 0)).map_err(|e| format!("UDP socket: {e}"))?;
        let local = socket.local_addr().map_err(|e| format!("UDP socket address: {e}"))?;
        // ICE-lite: the page's browser runs the checks; this side answers them.
        let mut rtc = RtcConfig::new()
            .set_crypto_provider(Arc::new(str0m::crypto::from_feature_flags()))
            .set_ice_lite(true)
            .set_sctp_max_message_size(DEFAULT_MESSAGE_MAX)
            .build(Instant::now());
        let candidate = Candidate::host(local, "udp").map_err(|e| format!("host candidate: {e}"))?;
        rtc.add_local_candidate(candidate);
        let offer = SdpOffer::from_sdp_string(offer).map_err(|e| format!("not an SDP offer: {e}"))?;
        let answer = rtc.sdp_api().accept_offer(offer).map_err(|e| format!("cannot answer the offer: {e}"))?.to_sdp_string();
        // Name no limit, so the page falls back on the default, as it must
        // for an answer that names none.
        let answer: String = answer.split_inclusive('\n').filter(|l| !l.starts_with("a=max-message-size:")).collect();
        let out = OpenOptions::new().create(true).append(true).open(record).map_err(|e| format!("{}: {e}", record.display()))?;
        let notes = record.with_file_name(PEER_LOG_FILE);
        let notes = OpenOptions::new().create(true).append(true).open(&notes).map_err(|e| format!("{}: {e}", notes.display()))?;
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let opened = Arc::new(OnceLock::new());
        let channel_opened = Arc::clone(&opened);
        let thread = std::thread::Builder::new()
            .name("fake-realtime".into())
            .spawn(move || {
                let mut call = Call {
                    rtc,
                    socket,
                    local,
                    script,
                    next: 0,
                    channel: None,
                    read: None,
                    out,
                    notes,
                    born: Instant::now(),
                    received: 0,
                    sent: 0,
                    opened: channel_opened,
                };
                call.run(&flag);
            })
            .map_err(|e| format!("start the call thread: {e}"))?;
        Ok((answer, FakePeer { stop, thread: Some(thread), opened }))
    }

    /// The script's time 0, once it is known: when the `oai-events` channel
    /// opened or, for a script with a [`Step::sync`], as that step set it.
    /// A handle that outlives the call.
    #[must_use]
    pub fn opened(&self) -> Arc<OnceLock<Instant>> {
        Arc::clone(&self.opened)
    }
}

impl Drop for FakePeer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

struct Call {
    rtc: Rtc,
    socket: UdpSocket,
    local: SocketAddr,
    script: Vec<Step>,
    next: usize,
    /// The `oai-events` channel, and the script's time 0.
    channel: Option<(ChannelId, Instant)>,
    /// When the page said it read the first reply's start ([`READ_TYPE`]).
    read: Option<Instant>,
    out: File,
    /// [`PEER_LOG_FILE`], and when the call started (the notes' clock).
    notes: File,
    born: Instant,
    /// Datagrams received and sent: a call whose ICE never connects says
    /// which way its packets did not go.
    received: u32,
    sent: u32,
    opened: Arc<OnceLock<Instant>>,
}

impl Call {
    fn note(&mut self, what: &str) {
        let _ = writeln!(self.notes, "{} ms: {what}", self.born.elapsed().as_millis());
    }

    fn run(&mut self, stop: &AtomicBool) {
        let why = self.pump(stop);
        let (received, sent) = (self.received, self.sent);
        self.note(&format!("ended: {why} ({received} datagrams in, {sent} out)"));
        self.rtc.disconnect();
        while let Ok(Output::Transmit(t)) = self.rtc.poll_output() {
            let _ = self.socket.send_to(&t.contents, t.destination);
        }
    }

    /// Runs the call until it ends; why it did.
    fn pump(&mut self, stop: &AtomicBool) -> String {
        let started = Instant::now();
        let mut buf = vec![0u8; 2000];
        loop {
            if stop.load(Ordering::Relaxed) {
                return "hung up".to_owned();
            }
            if started.elapsed() >= LIFETIME {
                return "its lifetime is over".to_owned();
            }
            self.send_due();
            let timeout = loop {
                match self.rtc.poll_output() {
                    Err(e) => return format!("str0m output: {e}"),
                    Ok(Output::Timeout(t)) => break t,
                    Ok(Output::Transmit(t)) => {
                        if let Err(e) = self.socket.send_to(&t.contents, t.destination) {
                            self.note(&format!("send to {}: {e}", t.destination));
                        } else if self.sent == 0 {
                            self.note(&format!("first datagram out, to {}", t.destination));
                        }
                        self.sent += 1;
                    }
                    Ok(Output::Event(event)) => match event {
                        Event::ChannelOpen(id, label) if label == "oai-events" => {
                            self.note("channel open");
                            let now = Instant::now();
                            self.channel = Some((id, now));
                            if !self.script.iter().any(Step::is_sync) {
                                let _ = self.opened.set(now);
                            }
                        }
                        Event::ChannelData(data) if !data.binary => {
                            if serde_json::from_slice::<Value>(&data.data).is_ok_and(|m| m["type"] == READ_TYPE) {
                                self.read.get_or_insert_with(Instant::now);
                                continue;
                            }
                            let mut line = data.data;
                            line.push(b'\n');
                            let _ = self.out.write_all(&line);
                            let _ = self.out.flush();
                        }
                        Event::IceConnectionStateChange(IceConnectionState::Disconnected) => return "ICE disconnected".to_owned(),
                        Event::IceConnectionStateChange(state) => self.note(&format!("ICE {state:?}")),
                        Event::Connected => self.note("connected"),
                        _ => {}
                    },
                }
            };
            let wait = timeout.saturating_duration_since(Instant::now()).clamp(Duration::from_millis(1), PUMP);
            if let Err(e) = self.socket.set_read_timeout(Some(wait)) {
                return format!("socket timeout: {e}");
            }
            let input = match self.socket.recv_from(&mut buf) {
                Ok((n, source)) => match buf[..n].try_into() {
                    Ok(contents) => {
                        if self.received == 0 {
                            self.note(&format!("first datagram in, from {source}"));
                        }
                        self.received += 1;
                        Input::Receive(Instant::now(), Receive { proto: Protocol::Udp, source, destination: self.local, contents })
                    }
                    Err(_) => continue,
                },
                Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut | ErrorKind::ConnectionReset) => {
                    Input::Timeout(Instant::now())
                }
                Err(e) => return format!("socket receive: {e} ({:?})", e.kind()),
            };
            if let Err(e) = self.rtc.handle_input(input) {
                return format!("str0m input: {e}");
            }
        }
    }

    /// Sends the script's events that are due.
    fn send_due(&mut self) {
        while let Some(step) = self.script.get(self.next) {
            let Some((id, zero)) = self.channel else { return };
            if zero.elapsed() < step.at {
                return;
            }
            if step.is_sync() {
                let read = match self.read {
                    Some(read) => read,
                    None if zero.elapsed() >= step.at + SYNC_WAIT => Instant::now(),
                    None => return,
                };
                let zero = read.checked_sub(step.at).map_or(zero, |z| z.max(zero));
                self.channel = Some((id, zero));
                let _ = self.opened.set(zero);
                self.next += 1;
                self.note(if self.read.is_some() { "synced: the page read the reply's start" } else { "synced: no word from the page" });
                continue;
            }
            let Some(mut channel) = self.rtc.channel(id) else { return };
            match channel.write(false, step.event.to_string().as_bytes()) {
                Ok(true) => {
                    let kind = step.event["type"].as_str().unwrap_or_default().to_owned();
                    self.next += 1;
                    self.note(&format!("sent {kind}"));
                }
                // The send buffer is full: try again on the next turn.
                _ => return,
            }
        }
    }
}
