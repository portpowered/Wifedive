//! Port OS over HTTP on the loopback address: a run's reports, and the messages to one device, a
//! simulated robot vacuum with a WebRTC camera.

use std::io::{Read, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use droid_devices::rtc::SimStreamer;
use droid_devices::{Bounds, LocalSim, MoveCmd, Robot, World};
use portos_cloud::agent_runs::{AgentProfile, AgentSettings, ControlPlane, Report, RunCallError};
use serde_json::{Value, json};

use super::{ScriptedPortOs, lock};

/// How long a client may take over one request.
const READ_LIMIT: Duration = Duration::from_secs(10);
/// How often a hold looks whether it is over.
const HOLD_POLL: Duration = Duration::from_millis(20);

/// The two tokens it takes, each for its own calls only.
#[derive(Debug, Clone)]
pub struct Keys {
    /// For the device's messages.
    pub device: String,
    /// For the run's reports.
    pub report: String,
}

struct Shared {
    script: ScriptedPortOs,
    keys: Keys,
    sim: Arc<LocalSim>,
    camera: Mutex<Option<SimStreamer>>,
    /// The messages the device got, in order, as `interface/message`.
    messages: Mutex<Vec<String>>,
    requests: AtomicU64,
    stop: AtomicBool,
}

/// The server. Dropping it stops it.
pub struct FakePortOs {
    shared: Arc<Shared>,
    addr: SocketAddr,
}

impl FakePortOs {
    /// Serves `script` and a new simulated robot on a loopback port (0 picks one).
    ///
    /// # Errors
    /// The port cannot be used.
    pub fn start(port: u16, script: ScriptedPortOs, keys: Keys) -> std::io::Result<FakePortOs> {
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, port))?;
        let addr = listener.local_addr()?;
        let shared = Arc::new(Shared {
            script,
            keys,
            sim: LocalSim::start(World::demo(), Bounds::default()),
            camera: Mutex::new(None),
            messages: Mutex::default(),
            requests: AtomicU64::new(0),
            stop: AtomicBool::new(false),
        });
        let serving = Arc::clone(&shared);
        std::thread::Builder::new().name("fake-port-os".into()).spawn(move || {
            for stream in listener.incoming().flatten() {
                if serving.stop.load(Ordering::Acquire) {
                    return;
                }
                let shared = Arc::clone(&serving);
                let _ = std::thread::Builder::new().name("fake-port-os-call".into()).spawn(move || shared.serve(stream));
            }
        })?;
        Ok(FakePortOs { shared, addr })
    }

    /// Its address, as `PORTOS_API_URL`.
    #[must_use]
    pub fn url(&self) -> String {
        format!("http://{}", self.addr)
    }

    #[must_use]
    pub fn sim(&self) -> &LocalSim {
        &self.shared.sim
    }

    /// The messages the device got, in order, as `interface/message`.
    #[must_use]
    pub fn messages(&self) -> Vec<String> {
        lock(&self.shared.messages).clone()
    }
}

impl Drop for FakePortOs {
    fn drop(&mut self) {
        self.shared.stop.store(true, Ordering::Release);
        // Wakes the accept.
        let _ = TcpStream::connect(self.addr);
        drop(lock(&self.shared.camera).take());
        self.shared.sim.shutdown();
    }
}

struct Request {
    method: String,
    path: String,
    token: String,
    if_match: String,
    body: Value,
}

impl Shared {
    fn serve(&self, mut stream: TcpStream) {
        let _ = stream.set_read_timeout(Some(READ_LIMIT));
        let Some(request) = read(&mut stream) else { return };
        let (status, body) = self.answer(&request, &stream);
        let body = body.to_string();
        let head =
            format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
        let _ = stream.write_all(head.as_bytes()).and_then(|()| stream.write_all(body.as_bytes()));
    }

    fn answer(&self, request: &Request, stream: &TcpStream) -> (u16, Value) {
        let path = request.path.split('?').next().unwrap_or_default();
        let parts: Vec<&str> = path.trim_matches('/').split('/').collect();
        let runs = parts.first() == Some(&"internal");
        let key = if runs { &self.keys.report } else { &self.keys.device };
        if request.token != *key {
            return failed(401, "UNAUTHORIZED");
        }
        match (request.method.as_str(), parts.as_slice()) {
            ("POST", ["internal", "agent-runs", _, "reports"]) => match serde_json::from_value::<Report>(request.body.clone()) {
                Err(_) => failed(400, "INVALID_REQUEST"),
                Ok(report) => match self.script.report(&report) {
                    Ok(directions) => (200, serde_json::to_value(directions).unwrap_or_default()),
                    Err(e) => refusal(&e),
                },
            },
            ("POST", ["internal", "agent-runs", _, "viewer-answers"]) => {
                let text = |key: &str| request.body[key].as_str().unwrap_or_default();
                match self.script.answer_viewer(text("viewerId"), text("answerSdp")) {
                    Ok(()) => (204, Value::Null),
                    Err(e) => refusal(&e),
                }
            }
            ("POST", ["internal", "agent-runs", _, "model-call"]) => {
                match self.script.place_model_call(request.body["offerSdp"].as_str().unwrap_or_default()) {
                    Ok(placed) => (201, serde_json::to_value(placed).unwrap_or_default()),
                    Err(RunCallError::Unavailable(_)) => failed(504, "MODEL_DID_NOT_ANSWER"),
                    Err(e) => refusal(&e),
                }
            }
            ("GET", ["internal", "agent-runs", _, "agent"]) => saved(self.script.profile()),
            ("POST", ["internal", "agent-runs", _, "agent"]) => match serde_json::from_value::<AgentSettings>(request.body.clone()) {
                Err(_) => failed(400, "BAD_REQUEST"),
                Ok(settings) => saved(self.script.save_profile(&request.if_match, &settings)),
            },
            ("GET", ["endpoints"]) => (200, json!({"results": [{"interfaces": [{"name": "remote-control", "configuration": {}}]}]})),
            ("POST", ["message-requests"]) => self.message(&request.body["message"]),
            ("GET", ["message-requests", _, "hold"]) => self.hold(stream),
            _ => failed(404, "NOT_FOUND"),
        }
    }

    /// Carries out a message to the device.
    fn message(&self, message: &Value) -> (u16, Value) {
        let header = |key: &str| message["header"][key].as_str().unwrap_or_default();
        let name = format!("{}/{}", header("namespace").rsplit('/').next().unwrap_or_default(), header("name"));
        lock(&self.messages).push(name.clone());
        let body = &message["body"];
        let done = match name.as_str() {
            "rtc-session/initiate-session-with-offer" => {
                SimStreamer::answer(Arc::clone(&self.sim), body["offer"]["value"].as_str().unwrap_or_default()).and_then(
                    |(mut streamer, sdp)| {
                        streamer.hear_a_tone()?;
                        *lock(&self.camera) = Some(streamer);
                        Ok(json!({"header": {"namespace": "rtc-session", "name": "answer-generated"},
                        "body": {"answer": {"format": "SDP", "value": {"sdp": sdp, "streamToken": "fake"}}}}))
                    },
                )
            }
            "rtc-session/disconnect-session" => {
                drop(lock(&self.camera).take());
                Ok(Value::Null)
            }
            "remote-control/start-session" => self.sim.start_session().map(|()| Value::Null),
            "remote-control/stop-session" => Robot::stop(self.sim.as_ref()).map(|()| Value::Null),
            "remote-control/end-session" => self.sim.end_session().map(|()| Value::Null),
            "remote-control/move" => {
                let number = |key: &str| body[key].as_f64().unwrap_or_default();
                let duration_ms = body["duration"].as_u64().and_then(|d| u32::try_from(d).ok()).unwrap_or_default();
                let command = MoveCmd { velocity: number("velocity"), omega: number("omega"), duration_ms };
                self.sim.send_move(body["seqNum"].as_u64().unwrap_or_default(), command).map(|()| Value::Null)
            }
            "robotic-vacuum-cleaner/return-to-dock" => self.sim.go_home().map(|()| Value::Null),
            _ => Ok(Value::Null),
        };
        let id = format!("request-{}", self.requests.fetch_add(1, Ordering::Relaxed));
        match done {
            Ok(reply) => (200, json!({"id": id, "status": "SUCCEEDED", "results": [{"message": reply}]})),
            Err(e) => (
                200,
                json!({"id": id, "status": "FAILED", "errors": [{"code": "FAILED", "error": {"code": "DEVICE_ERROR", "message": e.to_string()}}]}),
            ),
        }
    }

    /// Stays open for as long as the camera session does, or until the caller hangs up.
    fn hold(&self, stream: &TcpStream) -> (u16, Value) {
        let started = Instant::now();
        let _ = stream.set_nonblocking(true);
        while lock(&self.camera).is_some() && !self.stop.load(Ordering::Acquire) && started.elapsed() < Duration::from_hours(1) {
            if matches!(stream.peek(&mut [0]), Ok(0)) {
                break;
            }
            std::thread::sleep(HOLD_POLL); // a poll interval, not a wait for a known time
        }
        let _ = stream.set_nonblocking(false);
        (200, json!({"reason": "SESSION_CLOSED"}))
    }
}

fn failed(status: u16, code: &str) -> (u16, Value) {
    (status, json!({"family": "TEST", "code": code, "message": "scripted"}))
}

fn saved(answer: Result<AgentProfile, RunCallError>) -> (u16, Value) {
    match answer {
        Ok(profile) => (200, serde_json::to_value(profile).unwrap_or_default()),
        Err(e) => refusal(&e),
    }
}

fn refusal(e: &RunCallError) -> (u16, Value) {
    match e {
        RunCallError::Replaced => failed(401, "UNAUTHORIZED"),
        RunCallError::SessionEnded => failed(409, "AGENT_SESSION_ENDED"),
        RunCallError::ViewerGone => failed(404, "NOT_FOUND"),
        RunCallError::Rejected(status) => failed(*status, "INVALID_REQUEST"),
        RunCallError::Unavailable(_) => failed(503, "UNAVAILABLE"),
    }
}

fn read(stream: &mut TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut chunk = [0; 8192];
    let end = loop {
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            break end;
        }
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => data.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    };
    let head = String::from_utf8_lossy(&data[..end]).into_owned();
    let header = |name: &str| {
        head.lines().skip(1).find_map(|l| {
            let (key, value) = l.split_once(':')?;
            key.eq_ignore_ascii_case(name).then(|| value.trim().to_owned())
        })
    };
    let length: usize = header("content-length").and_then(|v| v.parse().ok()).unwrap_or_default();
    let mut body = data.split_off(end + 4);
    while body.len() < length {
        match stream.read(&mut chunk) {
            Ok(n) if n > 0 => body.extend_from_slice(&chunk[..n]),
            _ => return None,
        }
    }
    let mut first = head.lines().next()?.split(' ');
    Some(Request {
        method: first.next()?.to_owned(),
        path: first.next()?.to_owned(),
        token: header("authorization").and_then(|v| v.strip_prefix("Bearer ").map(str::to_owned)).unwrap_or_default(),
        if_match: header("if-match").unwrap_or_default(),
        body: serde_json::from_slice(&body).unwrap_or_default(),
    })
}
