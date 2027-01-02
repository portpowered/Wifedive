//! A rehearsal of a visit: a real call to GPT-Live through the real runner, at a simulated camera with a
//! simulated visitor, so that nobody has to stand at a door (docker/droid-runner/README.md, "Rehearse a visit").
//!
//! It calls `OpenAI` with the key in `OPENAI_API_KEY` and costs a few cents. `VISIT` is JSON:
//! `{"session": {...}, "visitor": ["...", ...], "greeting": "...", "startedByFlow": false, "maxSeconds": 180}`,
//! where `session` is what Port OS sends to place a call. The visitor says the next line once the agent has been quiet for a while. One JSON
//! object a line goes to standard output: the runner's log and trace, what was said, and how it sounded.

#![allow(clippy::unwrap_used, clippy::panic, clippy::print_stdout, reason = "a tool for people, which stops at the first surprise")]

use std::net::{SocketAddr, ToSocketAddrs as _};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_apps::bench::Street;
use droid_model::{GptLiveModel, ModelError, PlaceCall, PlacedCall, Stop};
use droid_runner::SystemClock;
use droid_runner::log::{Log, LogFormat};
use droid_runner::serve::builder::NoBuilder;
use droid_runner::serve::env::RunEnv;
use droid_runner::serve::folder::Folder;
use droid_runner::serve::instructions::Replaced;
use droid_runner::serve::journal::Journal;
use droid_runner::serve::records::Records;
use droid_runner::serve::talking::ThroughPortOs;
use droid_runner::serve::time::{RunTime, parse};
use droid_runner::serve::{Deps, serve};
use portos_testkit::droid::{ScriptedDevice, ScriptedPortOs};
use serde_json::{Value, json};
use skydive_rtc::{PacketPath, UdpPath};
use time::OffsetDateTime;
use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::util::SubscriberInitExt as _;
use tracing_subscriber::{EnvFilter, Layer as _};

const API: &str = "https://api.openai.com/v1";
/// 20 ms at 48 kHz, as a camera sends it.
const FRAME: usize = 960;
const FRAME_TIME: Duration = Duration::from_millis(20);
/// From here on a sample is a voice.
const LOUD: u16 = 300;
/// The visitor waits for this much quiet before the next line. It is longer than the runner keeps the
/// microphone off after the agent's voice.
const TURN: Duration = Duration::from_millis(2500);
/// How long the visitor waits for the agent's first word or answer before they speak all the same.
const PATIENCE: Duration = Duration::from_secs(12);

/// `OpenAI`, called from threads without a runtime.
#[derive(Clone)]
struct OpenAi {
    key: String,
    http: reqwest::Client,
    runtime: Arc<tokio::runtime::Runtime>,
}

impl OpenAi {
    fn post(&self, path: &str, kind: &str, body: Vec<u8>) -> Result<Vec<u8>, String> {
        let request = self.http.post(format!("{API}{path}")).bearer_auth(&self.key).header("content-type", kind).body(body);
        self.runtime.block_on(async {
            let answer = request.send().await.map_err(|e| e.without_url().to_string())?;
            let status = answer.status();
            let body = answer.bytes().await.map_err(|e| e.without_url().to_string())?;
            if status.is_success() { Ok(body.to_vec()) } else { Err(format!("{status}: {}", String::from_utf8_lossy(&body))) }
        })
    }

    /// `text` said aloud, 48 kHz mono.
    fn say(&self, text: &str) -> Vec<i16> {
        let body = json!({"model": "gpt-4o-mini-tts", "voice": "ash", "input": text, "response_format": "pcm"});
        let pcm = self.post("/audio/speech", "application/json", body.to_string().into_bytes()).unwrap_or_else(|e| panic!("no voice: {e}"));
        let half: Vec<i16> = pcm.as_chunks().0.iter().map(|b| i16::from_le_bytes(*b)).collect();
        // From 24 to 48 kHz.
        let next = half.iter().skip(1).chain(half.last());
        half.iter().zip(next).flat_map(|(a, b)| [*a, i16::midpoint(*a, *b)]).collect()
    }

    /// The words in 48 kHz mono sound.
    fn transcribe(&self, pcm: &[i16]) -> Result<String, String> {
        const EDGE: &str = "rehearsal-3f9c1a";
        let part = |name: &str, more: &str| format!("--{EDGE}\r\nContent-Disposition: form-data; name=\"{name}\"{more}\r\n\r\n");
        let mut body = part("model", "").into_bytes();
        body.extend(b"gpt-4o-mini-transcribe\r\n");
        body.extend(part("file", "; filename=\"voice.wav\"\r\nContent-Type: audio/wav").into_bytes());
        body.extend(wav(pcm));
        body.extend(format!("\r\n--{EDGE}--\r\n").into_bytes());
        let answer = self.post("/audio/transcriptions", &format!("multipart/form-data; boundary={EDGE}"), body)?;
        let answer: Value = serde_json::from_slice(&answer).map_err(|e| e.to_string())?;
        Ok(answer["text"].as_str().unwrap_or_default().to_owned())
    }
}

fn wav(pcm: &[i16]) -> Vec<u8> {
    let size = u32::try_from(pcm.len() * 2).unwrap();
    let mut out = b"RIFF".to_vec();
    out.extend((size + 36).to_le_bytes());
    out.extend(b"WAVEfmt ");
    out.extend(16u32.to_le_bytes());
    out.extend([1, 0, 1, 0]);
    out.extend(48_000u32.to_le_bytes());
    out.extend(96_000u32.to_le_bytes());
    out.extend([2, 0, 16, 0]);
    out.extend(b"data");
    out.extend(size.to_le_bytes());
    out.extend(pcm.iter().flat_map(|s| s.to_le_bytes()));
    out
}

/// Port OS's part: the call is placed with the key, which the runner never has.
struct Placer {
    openai: OpenAi,
    session: Value,
    ends_at: String,
}

impl PlaceCall for Placer {
    fn place(&self, offer_sdp: &str) -> Result<PlacedCall, ModelError> {
        let body = json!({"session": self.session, "transport": {"type": "webrtc", "sdp": offer_sdp}});
        let answer = self.openai.post("/live/sessions", "application/json", body.to_string().into_bytes()).map_err(ModelError::Refused)?;
        let answer: Value = serde_json::from_slice(&answer).map_err(|e| ModelError::OutcomeUnknown(e.to_string()))?;
        let answer_sdp = answer["transport"]["sdp"].as_str().unwrap_or_default().to_owned();
        Ok(PlacedCall { answer_sdp, ends_at: self.ends_at.clone() })
    }
}

fn tell(started: Instant, event: &str, more: &Value) {
    println!("{}", json!({"rehearsal": event, "at": (started.elapsed().as_secs_f64() * 10.0).round() / 10.0, "what": more}));
}

fn loud(pcm: &[i16]) -> bool {
    pcm.iter().any(|x| x.unsigned_abs() >= LOUD)
}

/// Stands at the camera until the run is over: hears the agent, and says the next line when it is their turn.
fn visitor(device: &ScriptedDevice, lines: &[(String, Vec<i16>)], over: &AtomicBool, started: Instant) {
    let mut lines = lines.iter();
    let mut saying: &[i16] = &[];
    let (mut heard, mut talked, mut spoke) = (0, false, None::<Instant>);
    let mut turn = None::<Instant>;
    let mut next = Instant::now();
    while !over.load(Ordering::Acquire) {
        std::thread::sleep(next.saturating_duration_since(Instant::now()));
        next += FRAME_TIME;
        let (now, played) = (Instant::now(), device.streamed());
        if loud(&played[heard..]) {
            (talked, spoke) = (true, Some(now));
        }
        heard = played.len();
        let quiet = spoke.is_none_or(|at| now - at >= TURN);
        if saying.is_empty() && quiet && turn.is_some_and(|since| talked || now - since >= PATIENCE) {
            if let Some((text, pcm)) = lines.next() {
                tell(started, "visitor", &json!(text));
                saying = pcm;
            }
            (talked, turn) = (false, None);
        }
        let (frame, rest) = saying.split_at(saying.len().min(FRAME));
        saying = rest;
        let mut frame = frame.to_vec();
        frame.resize(FRAME, 0);
        let hears = device.hear(&frame);
        if hears && saying.is_empty() && turn.is_none() {
            turn = Some(now);
        }
    }
}

/// The stretches in which the agent spoke, without the quiet between them: each is half a second away from
/// the next.
fn stretches(pcm: &[i16]) -> Vec<&[i16]> {
    let mut found: Vec<(usize, usize)> = Vec::new();
    for (i, _) in pcm.chunks(FRAME).enumerate().filter(|(_, f)| loud(f)) {
        match found.last_mut() {
            Some((_, end)) if i - *end <= 25 => *end = i,
            _ => found.push((i, i)),
        }
    }
    found.iter().map(|(from, to)| &pcm[from * FRAME..((to + 1) * FRAME).min(pcm.len())]).collect()
}

/// How long the voice was silent inside a word or between two, in ms: the runs of samples that are exactly nothing. The
/// model's own pauses are not: its quiet has noise in it.
fn holes(pcm: &[i16]) -> Vec<usize> {
    pcm.split(|x| *x != 0).map(|run| run.len() / 48).filter(|ms| *ms >= 5).collect()
}

/// Places where the voice breaks off or jumps between two samples, which is what is heard as a crackle.
fn jumps(pcm: &[i16]) -> usize {
    pcm.windows(2).filter(|w| i32::from(w[0]).abs_diff(i32::from(w[1])) > 12_000).count()
}

/// What Port OS would start the container with. There are no keys in it: nothing here calls Port OS.
fn run_env(plan: &Value, folder: &Path, now: OffsetDateTime, max_time: Duration) -> RunEnv {
    RunEnv {
        run_id: "rehearsal".into(),
        run_number: 1,
        session: "port1/principals/p/agent-sessions/rehearsal".into(),
        endpoint_id: "port1/principals/p/endpoints/rehearsal".into(),
        run_expires_at: now + max_time + Duration::from_mins(5),
        session_expires_at: now + max_time,
        name: "Rehearsal".into(),
        standing_instructions: String::new(),
        replaced: Replaced::default(),
        effort: None,
        apps: Some(Vec::new()),
        started_by_flow: plan["startedByFlow"].as_bool().unwrap_or(false),
        input: None,
        max_time: Some(max_time),
        greeting: plan["greeting"].as_str().map(Into::into),
        ask_for_name: false,
        api_url: String::new(),
        model_runtime: "GPT_LIVE".into(),
        model_url: String::new(),
        folder: folder.to_owned(),
        portos_token: String::new(),
        report_token: String::new(),
        chatgpt_token: String::new(),
        chatgpt_account: String::new(),
        relay: None,
        grok: None,
        allow_movement: false,
        allow_talkback: false,
        voice_folder: None,
        builder_folder: None,
        microphone: true,
        recording: false,
        loopback: None,
    }
}

fn main() {
    let started = Instant::now();
    let plan: Value = serde_json::from_str(&std::env::var("VISIT").unwrap()).unwrap();
    let openai = OpenAi {
        key: std::env::var("OPENAI_API_KEY").unwrap().trim().to_owned(),
        http: reqwest::Client::builder().timeout(Duration::from_secs(60)).build().unwrap(),
        runtime: Arc::new(tokio::runtime::Builder::new_multi_thread().worker_threads(1).enable_all().build().unwrap()),
    };
    let lines: Vec<(String, Vec<i16>)> =
        plan["visitor"].as_array().unwrap().iter().map(|l| l.as_str().unwrap().to_owned()).map(|l| (l.clone(), openai.say(&l))).collect();
    tell(started, "ready", &json!({"lines": lines.len()}));

    let max_time = Duration::from_secs(plan["maxSeconds"].as_u64().unwrap_or(180));
    let folder = tempfile::tempdir().unwrap();
    let work = tempfile::tempdir().unwrap();
    let time = RunTime::new(Arc::new(SystemClock::default()));
    let now = parse(&time.stamp()).unwrap();
    let env = run_env(&plan, folder.path(), now, max_time);
    let log = Log::stdout(LogFormat::Json);
    log.redact(&openai.key);
    let filter = EnvFilter::new("warn,droid_runner=info,droid_model=info");
    tracing_subscriber::registry().with(log.layer().with_filter(filter)).init();

    let device = ScriptedDevice::new();
    device.drives(false);
    device.stream();
    let port_os = ScriptedPortOs::new();
    port_os.ask("visit", plan["task"].as_str().unwrap_or("Help whoever is at the camera."));
    let ends_at = (now + max_time).replace_nanosecond(0).unwrap().format(&::time::format_description::well_known::Rfc3339).unwrap();
    port_os.place_calls_with(Arc::new(Placer { openai: openai.clone(), session: plan["session"].clone(), ends_at }));
    let journal = Journal::new(&env.session, env.run_number, time.clone());
    device.log_to(journal.commands());
    let agent = Folder::new(&env.folder, &env.model_runtime, &env.session, env.run_number);
    let kept: Arc<Mutex<Vec<u8>>> = Arc::default();
    let keep = Arc::clone(&kept);
    let put = move |what: &str, part: u32, ending: &str, bytes: &[u8]| {
        if what == "traces" {
            keep.lock().unwrap().extend(bytes);
        }
        agent.write_piece(what, part, ending, bytes)
    };
    let records = Records::through(Arc::new(put), &log, false);
    let control = Arc::new(port_os.clone());
    let deps = Deps {
        model: Arc::new(GptLiveModel::new(Box::new(media_path), Arc::new(ThroughPortOs(control.clone())))),
        control,
        driver: Arc::new(device.clone()),
        home: Arc::new(Street::default()),
        maker: Arc::new(NoBuilder),
        voice: None,
        journal,
        time,
        stop: Stop::new(),
        work: work.path().to_owned(),
        records: records.clone(),
    };
    let stop = deps.stop.clone();
    let over = Arc::new(AtomicBool::new(false));
    let guest = {
        let (device, over) = (device.clone(), Arc::clone(&over));
        std::thread::spawn(move || visitor(&device, &lines, &over, started))
    };
    tell(started, "call", &Value::Null);
    let exit = serve(&env, deps);
    over.store(true, Ordering::Release);
    guest.join().unwrap();
    let _ = records.finish(&stop);
    tell(started, "exit", &json!({"reason": exit.reason, "message": exit.message}));

    for line in String::from_utf8_lossy(&kept.lock().unwrap()).lines() {
        println!("{line}");
    }
    let sound = device.streamed();
    for stretch in stretches(&sound) {
        let words = openai.transcribe(stretch).unwrap_or_else(|e| format!("(not transcribed: {e})"));
        tell(started, "agent", &json!({"said": words, "ms": stretch.len() / 48, "jumps": jumps(stretch), "holes_ms": holes(stretch)}));
    }
}

/// As the container's: from its public address, which a STUN server tells.
fn media_path() -> std::io::Result<Box<dyn PacketPath>> {
    let host = skydive_rtc::stun::default_route_addr().ok_or_else(|| std::io::Error::other("no network route"))?;
    let servers: Vec<SocketAddr> = "stun.cloudflare.com:3478".to_socket_addrs()?.filter(SocketAddr::is_ipv4).collect();
    Ok(Box::new(UdpPath::bind_with_stun(host, &servers, Duration::from_secs(2))?))
}
