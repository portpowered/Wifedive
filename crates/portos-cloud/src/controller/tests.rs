#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::io::{BufRead as _, BufReader, ErrorKind, Read as _, Write as _};
use std::net::{SocketAddr, TcpListener, TcpStream};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::thread::JoinHandle;

use super::*;
use crate::{DpopKey, Grant, TokenReply, unix_now};

/// Every token in these tests has this in it, so a leak is easy to find.
const SECRET: &str = "SECRET";
const ENDPOINT: &str = "port1/principals/p1/endpoints/robot";
const ROUTE: &str = "port1/principals/p1/routes/robot-roborock";
const RC: &str = "port1/systems/zero/capability-interfaces/remote-control";

/// One request the scripted API received.
#[derive(Clone, Debug)]
struct Request {
    method: String,
    target: String,
    headers: Vec<(String, String)>,
    body: Vec<u8>,
}

impl Request {
    fn header(&self, name: &str) -> Option<&str> {
        self.headers.iter().find(|(k, _)| k.eq_ignore_ascii_case(name)).map(|(_, v)| v.as_str())
    }

    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap()
    }

    fn form(&self, key: &str) -> Option<String> {
        reqwest::Url::parse(&format!("http://x/?{}", String::from_utf8_lossy(&self.body)))
            .unwrap()
            .query_pairs()
            .find(|(k, _)| k == key)
            .map(|(_, v)| v.into_owned())
    }
}

/// How the scripted API answers a request.
enum Answer {
    Reply(u16, Value),
    /// Read the request, then never answer.
    Stall,
    /// Read the request, then close the connection.
    Drop,
}

/// A loopback Port OS (token service and REST API on one port) that answers
/// each request with a script, one connection at a time, and records them.
struct Api {
    url: String,
    addr: SocketAddr,
    requests: Arc<Mutex<Vec<Request>>>,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Api {
    fn start(mut script: impl FnMut(&Request) -> Answer + Send + 'static) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let requests = Arc::new(Mutex::new(Vec::new()));
        let stop = Arc::new(AtomicBool::new(false));
        let (seen, stopped) = (requests.clone(), stop.clone());
        let thread = std::thread::spawn(move || {
            for tcp in listener.incoming() {
                if stopped.load(Ordering::SeqCst) {
                    break;
                }
                let Ok(tcp) = tcp else { continue };
                let Some(request) = read_request(&tcp) else { continue };
                seen.lock().unwrap().push(request.clone());
                match script(&request) {
                    Answer::Reply(status, body) => {
                        let body = body.to_string();
                        let head = format!(
                            "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                            body.len()
                        );
                        let mut tcp = tcp;
                        let _ = tcp.write_all(head.as_bytes()).and_then(|()| tcp.write_all(body.as_bytes()));
                    }
                    Answer::Stall => hold_until_closed(tcp, &stopped),
                    Answer::Drop => drop(tcp),
                }
            }
        });
        Self { url: format!("http://{addr}"), addr, requests, stop, thread: Some(thread) }
    }

    fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }

    fn to(&self, target: &str) -> Vec<Request> {
        self.requests().into_iter().filter(|r| r.target.starts_with(target)).collect()
    }

    fn device_client(&self) -> DeviceClientSection {
        DeviceClientSection { auth_url: self.url.clone(), api_url: self.url.clone(), ..DeviceClientSection::default() }
    }
}

impl Drop for Api {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        let _ = TcpStream::connect(self.addr);
        if let Some(thread) = self.thread.take() {
            let _ = thread.join();
        }
    }
}

fn read_request(tcp: &TcpStream) -> Option<Request> {
    tcp.set_read_timeout(Some(Duration::from_secs(10))).ok()?;
    let mut reader = BufReader::new(tcp);
    let mut line = String::new();
    reader.read_line(&mut line).ok()?;
    let mut parts = line.split_whitespace();
    let (method, target) = (parts.next()?.to_owned(), parts.next()?.to_owned());
    let mut headers = Vec::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let line = line.trim_end();
        if line.is_empty() {
            break;
        }
        let (k, v) = line.split_once(':')?;
        headers.push((k.trim().to_owned(), v.trim().to_owned()));
    }
    let len = headers.iter().find(|(k, _)| k.eq_ignore_ascii_case("content-length")).map_or(0, |(_, v)| v.parse().unwrap_or(0));
    let mut body = vec![0; len];
    reader.read_exact(&mut body).ok()?;
    Some(Request { method, target, headers, body })
}

/// Keeps a connection open, answering nothing, until the client gives up.
fn hold_until_closed(mut tcp: TcpStream, stop: &AtomicBool) {
    let _ = tcp.set_read_timeout(Some(Duration::from_millis(50)));
    let mut buf = [0u8; 256];
    while !stop.load(Ordering::SeqCst) {
        match tcp.read(&mut buf) {
            Ok(0) => break,
            Ok(_) => {}
            Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {}
            Err(_) => break,
        }
    }
}

/// A temp home with a stored link whose tokens are `at-SECRET-1` and
/// `rt-SECRET-1`.
struct Linked {
    _dir: tempfile::TempDir,
    home: Home,
}

fn linked_home() -> Linked {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path());
    let reply = TokenReply {
        access_token: format!("at-{SECRET}-1"),
        refresh_token: Some(format!("rt-{SECRET}-1")),
        token_type: Some("Bearer".into()),
        expires_in: 3600,
        scope: Some(crate::SCOPES.join(" ")),
    };
    FileGrantStore::new(&home).save(&Grant::new(&reply, &DpopKey::generate().unwrap(), unix_now())).unwrap();
    Linked { _dir: dir, home }
}

fn bearer(r: &Request) -> &str {
    r.header("authorization").unwrap_or("")
}

fn succeeded(message: Value) -> Value {
    json!({"id": "req-1", "status": "SUCCEEDED", "results": [{"targetId": ENDPOINT, "routeId": ROUTE, "message": message}],
           "errors": [], "deadline": "2026-12-19T12:00:30Z", "syncDeadlineSeconds": 30})
}

fn failed(code: &str, error: Option<Value>) -> Value {
    let mut e = json!({"targetId": ENDPOINT, "routeId": ROUTE, "code": code});
    if let Some(error) = error {
        e["error"] = error;
    }
    json!({"id": "req-1", "status": "FAILED", "results": [], "errors": [e], "deadline": "2026-12-19T12:00:30Z", "syncDeadlineSeconds": 30})
}

fn token_reply(n: u32) -> Answer {
    Answer::Reply(
        200,
        json!({"access_token": format!("at-{SECRET}-{n}"), "refresh_token": format!("rt-{SECRET}-{n}"), "token_type": "Bearer",
               "expires_in": 3600, "scope": crate::SCOPES.join(" ")}),
    )
}

fn assert_no_secret(e: &ControllerError) {
    for text in [e.to_string(), format!("{e:?}")] {
        assert!(!text.contains(SECRET), "a token in {text:?}");
    }
}

const SEC: Duration = Duration::from_secs(10);

/// A plain thread drives the robot: send echoes the device's reply, with
/// the request in the REST API's shape.
#[test]
fn a_message_is_sent_synchronously_and_its_reply_returned() {
    let api = Api::start(|r| {
        if r.method == "POST" && r.target == "/message-requests" {
            let request = r.json();
            let name = format!("{}-response", request["message"]["header"]["name"].as_str().unwrap());
            Answer::Reply(
                200,
                succeeded(json!({"header": {"namespace": RC, "name": name, "version": "1.0"}, "body": request["message"]["body"]})),
            )
        } else {
            Answer::Reply(404, json!({"family": "NOT_FOUND", "code": "NOT_FOUND", "message": "no"}))
        }
    });
    let h = linked_home();
    let controller = BlockingController::from_link(&h.home, &api.device_client()).unwrap();

    let body = json!({"velocity": 0.2, "omega": 0.0, "duration": 1500, "seqNum": 1});
    let reply = controller.send(ENDPOINT, "remote-control", "move", body.clone(), SEC).unwrap();
    assert_eq!(reply, json!({"header": {"namespace": RC, "name": "move-response", "version": "1.0"}, "body": body}));

    // A null body goes as {}; a full namespace and a route are taken as given.
    controller.send_via(ENDPOINT, Some(ROUTE), RC, "start-session", Value::Null, SEC).unwrap();

    let sent = api.to("/message-requests");
    assert_eq!(sent.len(), 2);
    assert_eq!(
        sent[0].json(),
        json!({"target": {"type": "ENDPOINT", "id": ENDPOINT},
               "message": {"header": {"namespace": RC, "name": "move", "version": "1.0"}, "body": body},
               "responseType": "SYNC"})
    );
    assert_eq!(
        sent[1].json(),
        json!({"target": {"type": "ENDPOINT", "id": ENDPOINT, "routeId": ROUTE},
               "message": {"header": {"namespace": RC, "name": "start-session", "version": "1.0"}, "body": {}},
               "responseType": "SYNC"})
    );
    assert_eq!(bearer(&sent[0]), format!("Bearer at-{SECRET}-1"), "the link's token, plain Bearer");
    assert!(sent[0].header("dpop").is_none(), "no DPoP on the REST API");
    let keys: Vec<&str> = sent.iter().map(|r| r.header("idempotency-key").unwrap()).collect();
    assert!(keys.iter().all(|k| k.len() == 32 && k.bytes().all(|b| b.is_ascii_hexdigit())), "{keys:?}");
    assert_ne!(keys[0], keys[1], "each message has its own key");
    assert!(api.to("/auth").is_empty(), "a fresh token is not refreshed");
}

#[tokio::test]
async fn an_acknowledgement_without_a_message_is_null_and_endpoints_are_read() {
    let api = Api::start(|r| match (r.method.as_str(), r.target.as_str()) {
        ("POST", "/message-requests") => Answer::Reply(
            200,
            json!({"id": "req-1", "status": "SUCCEEDED", "results": [{"targetId": ENDPOINT, "routeId": ROUTE}], "errors": [],
                   "deadline": "2026-12-19T12:00:30Z", "syncDeadlineSeconds": 30}),
        ),
        ("GET", t) if t.starts_with("/endpoints?") => Answer::Reply(
            200,
            json!({"results": [{"id": ENDPOINT, "interfaces": [{"name": RC, "configuration": {"minDuration": 500, "maxDuration": 5000}}]}]}),
        ),
        _ => Answer::Reply(404, json!({"family": "NOT_FOUND", "code": "NOT_FOUND", "message": "no"})),
    });
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    assert_eq!(controller.send(ENDPOINT, "remote-control", "end-session", json!({}), SEC).await.unwrap(), Value::Null);

    let endpoint = controller.endpoint(ENDPOINT).await.unwrap();
    assert_eq!(endpoint["interfaces"][0]["configuration"]["maxDuration"], 5000);
    let read = &api.to("/endpoints")[0];
    assert_eq!(read.target, "/endpoints?id=port1%2Fprincipals%2Fp1%2Fendpoints%2Frobot", "the ID is query-encoded");
    assert_eq!(bearer(read), format!("Bearer at-{SECRET}-1"));
}

#[tokio::test]
async fn all_pages_of_an_owners_endpoints_are_read() {
    let api = Api::start(|r| {
        let last = r.target.contains("nextToken=a%2Bb");
        let context = if last { json!({}) } else { json!({"nextToken": "a+b"}) };
        Answer::Reply(200, json!({"results": [{"id": if last { "two" } else { "one" }}], "paginationContext": context, "errors": []}))
    });
    let h = linked_home();
    let found = Controller::from_link(&h.home, &api.device_client()).unwrap().endpoints("port1/principals/p1").await.unwrap();
    assert_eq!(found, [json!({"id": "one"}), json!({"id": "two"})]);
    assert_eq!(api.requests()[0].target, "/endpoints?owner=port1%2Fprincipals%2Fp1&maxResults=100");
}

#[tokio::test]
async fn the_state_of_a_device_that_cannot_be_asked_is_the_last_one_known() {
    let known = json!({"id": ENDPOINT, "attributes": [{"name": "power", "value": {"value": "ON"}}]});
    for (status, reply) in
        [(500, json!({})), (200, json!({"results": [{"id": ENDPOINT, "attributes": []}]})), (200, json!({"results": [known]}))]
    {
        let (known, first) = (known.clone(), reply.clone());
        let api = Api::start(move |r| {
            if r.target.contains("forceDeviceAttributeQuery=true") {
                Answer::Reply(status, first.clone())
            } else {
                Answer::Reply(200, json!({"results": [known]}))
            }
        });
        let h = linked_home();
        let state = Controller::from_link(&h.home, &api.device_client()).unwrap().endpoint_state(ENDPOINT).await.unwrap();
        assert_eq!(state["attributes"][0]["value"]["value"], "ON");
        assert_eq!(api.requests().len(), if reply["results"][0]["attributes"][0].is_object() { 1 } else { 2 });
    }
}

/// Review focus 2: a move during another is refused with the plugin's code;
/// other refusals keep the Port OS code, and a lost delivery is unknown.
#[tokio::test]
async fn refusals_carry_the_plugins_code_and_a_timed_out_delivery_is_unknown() {
    let mut answers = vec![
        Answer::Reply(
            200,
            failed(
                "REJECTED",
                Some(json!({"family": "ENDPOINT_STATE_CONFLICT", "code": "NOT_SUPPORTED_IN_CURRENT_MODE",
                            "message": "another move is still running", "details": {"providerCode": "remote_control_move_in_progress"}})),
            ),
        ),
        Answer::Reply(
            200,
            failed("NOT_ACCEPTED", Some(json!({"family": "BAD_REQUEST", "code": "MESSAGE_UNSUPPORTED", "message": "no move"}))),
        ),
        Answer::Reply(200, failed("UNREACHABLE", None)),
        Answer::Reply(403, json!({"family": "FORBIDDEN", "code": "FORBIDDEN", "message": "You cannot send messages to this endpoint."})),
        Answer::Reply(200, failed("TIMED_OUT", None)),
        Answer::Reply(200, failed("OUTCOME_UNKNOWN", None)),
        Answer::Reply(200, failed("REJECTED", Some(json!({"code":"OUTCOME_UNKNOWN","message":"lost"})))),
        Answer::Reply(
            200,
            failed("REJECTED", Some(json!({"code":"FAILED","message":"lost","details":{"providerCode":"outcome_unknown"}}))),
        ),
        Answer::Reply(200, json!({"id": "req-1", "status": "IN_PROGRESS", "results": [], "errors": []})),
        Answer::Reply(502, json!({})),
        Answer::Reply(200, json!("not a message request")),
    ];
    let api = Api::start(move |_| answers.remove(0));
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    let mut results = Vec::new();
    for _ in 0..11 {
        results.push(controller.send(ENDPOINT, "remote-control", "move", json!({"seqNum": 2}), SEC).await.unwrap_err());
    }
    let refused = |code: &str, message: &str| ControllerError::Refused { code: code.into(), message: message.into() };
    assert_eq!(
        results,
        vec![
            refused("remote_control_move_in_progress", "another move is still running"),
            refused("MESSAGE_UNSUPPORTED", "no move"),
            refused("UNREACHABLE", "the delivery ended UNREACHABLE"),
            refused("FORBIDDEN", "You cannot send messages to this endpoint."),
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
            ControllerError::OutcomeUnknown,
        ]
    );
    assert_eq!(api.to("/message-requests").len(), 11, "nothing is sent again");
    assert!(results[0].to_string().contains("remote_control_move_in_progress"), "{}", results[0]);
    results.iter().for_each(assert_no_secret);
}

/// A 401 is answered before anything happens: one refresh, then the same
/// request again under the same key.
#[tokio::test]
async fn a_401_refreshes_once_and_resends_the_same_request() {
    let api = Api::start(|r| match r.target.as_str() {
        "/auth/token" => token_reply(2),
        "/message-requests" if bearer(r) == format!("Bearer at-{SECRET}-2") => {
            Answer::Reply(200, succeeded(json!({"header": {"namespace": RC, "name": "move-response", "version": "1.0"}, "body": {}})))
        }
        _ => Answer::Reply(401, json!({"family": "UNAUTHORIZED", "code": "UNAUTHORIZED", "message": "sign in"})),
    });
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    controller.send(ENDPOINT, "remote-control", "move", json!({"seqNum": 1}), SEC).await.unwrap();

    let sent = api.to("/message-requests");
    assert_eq!(sent.iter().map(bearer).collect::<Vec<_>>(), [format!("Bearer at-{SECRET}-1"), format!("Bearer at-{SECRET}-2")]);
    assert_eq!(sent[0].header("idempotency-key"), sent[1].header("idempotency-key"), "the resend is the same request");
    assert_eq!(sent[0].body, sent[1].body);
    let refresh = &api.to("/auth/token")[0];
    assert_eq!(refresh.form("grant_type").as_deref(), Some("refresh_token"));
    assert_eq!(refresh.form("refresh_token"), Some(format!("rt-{SECRET}-1")));
    assert_eq!(refresh.form("resource"), Some(api.url.clone()), "the token stays for the REST API");
    assert!(refresh.header("dpop").is_some(), "the refresh is DPoP-bound");
    assert_eq!(FileGrantStore::new(&h.home).load().unwrap().unwrap().access_token, format!("at-{SECRET}-2"), "the rotation is stored");

    // Refused again after the refresh: sign in again. One refresh per call.
    let api = Api::start(|r| match r.target.as_str() {
        "/auth/token" => token_reply(2),
        _ => Answer::Reply(401, json!({"family": "UNAUTHORIZED", "code": "UNAUTHORIZED", "message": "sign in"})),
    });
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err();
    assert_eq!(e, ControllerError::Unauthorized);
    assert!(e.to_string().contains("portos cloud link"), "{e}");
    assert_eq!(api.to("/message-requests").len(), 2);
    assert_eq!(api.to("/auth/token").len(), 1);
    assert_eq!(controller.endpoint(ENDPOINT).await.unwrap_err(), ControllerError::Unauthorized);

    // A link the token service no longer accepts.
    let api = Api::start(|r| match r.target.as_str() {
        "/auth/token" => Answer::Reply(400, json!({"error": "invalid_grant"})),
        _ => Answer::Reply(401, json!({"family": "UNAUTHORIZED", "code": "UNAUTHORIZED", "message": "sign in"})),
    });
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err();
    assert_eq!(e, ControllerError::Unauthorized);
    assert_no_secret(&e);
}

/// A reply lost after the message went out is unknown and never resent; a
/// message that could not go out is a timeout or an HTTP error.
#[tokio::test]
async fn a_lost_reply_is_outcome_unknown_and_an_unsent_message_is_not() {
    let api = Api::start(|_| Answer::Stall);
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    let started = std::time::Instant::now();
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), Duration::from_millis(300)).await.unwrap_err();
    assert_eq!(e, ControllerError::OutcomeUnknown);
    assert!(started.elapsed() < Duration::from_secs(5), "{:?}", started.elapsed());
    assert_eq!(api.to("/message-requests").len(), 1, "never resent");

    // A read that is not answered in time.
    let mut controller = controller;
    controller.read_timeout = Duration::from_millis(300);
    assert_eq!(controller.endpoint(ENDPOINT).await.unwrap_err(), ControllerError::Timeout);

    // The connection drops after the request was read.
    let api = Api::start(|_| Answer::Drop);
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    assert_eq!(controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err(), ControllerError::OutcomeUnknown);

    // No time left: nothing is sent.
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), Duration::ZERO).await.unwrap_err();
    assert_eq!(e, ControllerError::Timeout);
    assert_eq!(api.to("/message-requests").len(), 1);

    // Nobody listening: nothing was sent.
    let closed = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", closed.local_addr().unwrap());
    drop(closed);
    let h = linked_home();
    let device_client = DeviceClientSection { auth_url: url.clone(), api_url: url, ..DeviceClientSection::default() };
    let controller = Controller::from_link(&h.home, &device_client).unwrap();
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err();
    assert!(matches!(&e, ControllerError::Http(_)), "{e:?}");
    assert_no_secret(&e);
}

#[test]
fn without_a_stored_link_there_is_no_controller() {
    let dir = tempfile::tempdir().unwrap();
    let home = Home::new(dir.path());
    let device_client = DeviceClientSection::default();
    assert_eq!(Controller::from_link(&home, &device_client).err(), Some(ControllerError::NotLinked));
    assert_eq!(BlockingController::from_link(&home, &device_client).err(), Some(ControllerError::NotLinked));
    assert!(ControllerError::NotLinked.to_string().contains("portos cloud link"));

    // Plain HTTP only on loopback.
    let h = linked_home();
    let insecure = DeviceClientSection { api_url: "http://api.example.com".into(), ..DeviceClientSection::default() };
    assert!(matches!(Controller::from_link(&h.home, &insecure), Err(ControllerError::Http(_))));
}

#[tokio::test]
async fn the_blocking_controller_refuses_to_block_an_async_runtime() {
    let api = Api::start(|_| Answer::Reply(500, json!({})));
    let h = linked_home();
    let controller = BlockingController::from_link(&h.home, &api.device_client()).unwrap();
    let e = controller.endpoint(ENDPOINT).unwrap_err();
    assert!(matches!(&e, ControllerError::Http(m) if m.contains("async runtime")), "{e:?}");
    assert!(api.requests().is_empty());
    // A runtime cannot be dropped inside another one.
    tokio::task::spawn_blocking(move || drop(controller)).await.unwrap();
}

/// Review focus 5: tokens never appear in an error, whatever the server
/// says.
#[tokio::test]
async fn no_error_carries_a_token() {
    let api = Api::start(|r| match r.target.as_str() {
        "/auth/token" => Answer::Reply(400, json!({"error": "invalid_request", "error_description": "bad request"})),
        "/message-requests" => Answer::Reply(401, json!({})),
        _ => Answer::Reply(500, json!({})),
    });
    let h = linked_home();
    let controller = Controller::from_link(&h.home, &api.device_client()).unwrap();
    let errors = [
        controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err(),
        controller.endpoint(ENDPOINT).await.unwrap_err(),
        ControllerError::NotLinked,
        ControllerError::Unauthorized,
        ControllerError::Timeout,
        ControllerError::OutcomeUnknown,
        ControllerError::Refused { code: "X".into(), message: "y".into() },
    ];
    assert!(matches!(&errors[0], ControllerError::Http(_)), "a refused refresh that is not a revocation: {:?}", errors[0]);
    errors.iter().for_each(assert_no_secret);
    assert!(api.to("/message-requests").iter().all(|r| r.header("authorization").is_some()));
}

fn jwt(claims: &Value) -> String {
    use base64::Engine as _;
    format!("e30.{}.c2ln", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
}

/// F1: an injected token goes out as a plain Bearer token and the token service is never called, not
/// even for a token that is about to expire.
#[tokio::test]
async fn a_token_only_source_sends_its_token_and_never_calls_the_refresh_endpoint() {
    let api = Api::start(|r| match r.target.as_str() {
        "/message-requests" => {
            Answer::Reply(200, succeeded(json!({"header": {"namespace": RC, "name": "move-response", "version": "1.0"}, "body": {}})))
        }
        _ => Answer::Reply(500, json!({})),
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    let token = jwt(&json!({"sub": "port1/principals/p1", "exp": unix_now() + 120, "pad": SECRET}));
    std::fs::write(&path, &token).unwrap();
    let source = TokenSource::file(&path);
    assert_eq!(source.principal().as_deref(), Some("port1/principals/p1"));
    let controller = Controller::from_token_source(source, &api.device_client()).unwrap();
    controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap();
    assert_eq!(bearer(&api.requests()[0]), format!("Bearer {token}"));
    assert!(api.requests()[0].header("dpop").is_none());
    assert!(api.to("/auth").is_empty(), "no refresh");
}

/// F1, review focus 5: an expired injected token is not signed in, without a request; a 401 is too,
/// and neither refreshes or loops.
#[tokio::test]
async fn an_expired_or_rejected_injected_token_is_not_signed_in_and_nothing_loops() {
    let api = Api::start(|r| {
        if r.target.starts_with("/message-requests") || r.target.starts_with("/endpoints") {
            Answer::Reply(401, json!({}))
        } else {
            Answer::Reply(500, json!({}))
        }
    });
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");

    std::fs::write(&path, jwt(&json!({"exp": unix_now() - 1, "pad": SECRET}))).unwrap();
    let controller = Controller::from_token_source(TokenSource::file(&path), &api.device_client()).unwrap();
    let e = controller.send(ENDPOINT, "remote-control", "move", json!({}), SEC).await.unwrap_err();
    assert_eq!(e, ControllerError::TokenExpired);
    assert!(e.to_string().contains("portos cloud token --export"));
    assert_no_secret(&e);
    assert!(api.requests().is_empty(), "an expired token is not sent");

    std::fs::write(&path, jwt(&json!({"exp": unix_now() + 600, "pad": SECRET}))).unwrap();
    let e = controller.endpoint(ENDPOINT).await.unwrap_err();
    assert_eq!(e, ControllerError::TokenExpired);
    assert_eq!(api.requests().len(), 1, "one try, no resend with the same token");
    assert!(api.to("/auth").is_empty(), "no refresh");

    std::fs::remove_file(&path).unwrap();
    assert_eq!(controller.endpoint(ENDPOINT).await.unwrap_err(), ControllerError::NotLinked);
}

/// F3: an injected token that is replaced mid-call by one that is refused too is still an expired
/// token, never a revoked link; one resend, no refresh.
#[tokio::test]
async fn a_replaced_injected_token_that_is_refused_too_is_expired_not_revoked() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, jwt(&json!({"exp": unix_now() + 600, "n": 1}))).unwrap();
    let replace = path.clone();
    let api = Api::start(move |_| {
        // Each request finds a newer token in the file afterwards, as a re-injection would leave it.
        std::fs::write(&replace, jwt(&json!({"exp": unix_now() + 600, "n": unix_now(), "pad": SECRET}))).unwrap();
        Answer::Reply(401, json!({}))
    });
    let controller = Controller::from_token_source(TokenSource::file(&path), &api.device_client()).unwrap();
    let e = controller.endpoint(ENDPOINT).await.unwrap_err();
    assert_eq!(e, ControllerError::TokenExpired);
    assert_eq!(api.requests().len(), 2, "the newer token is tried once");
    assert!(api.to("/auth").is_empty(), "no refresh");
}

#[test]
fn an_injected_tokens_expiry_is_read_from_its_exp() {
    let dir = tempfile::tempdir().unwrap();
    let path = dir.path().join("token");
    std::fs::write(&path, jwt(&json!({"exp": 1_900_000_000_u64}))).unwrap();
    assert_eq!(TokenSource::file(&path).expires_at(), Some(1_900_000_000));
    std::fs::write(&path, "opaque").unwrap();
    assert_eq!(TokenSource::file(&path).expires_at(), None);
}

/// A shared camera session lasts while its message request is held: the send gives the request's
/// ID, the hold waits for Port OS to end it, 404 is nothing left to hold, and cancelling closes it.
#[test]
fn a_message_request_is_held_until_port_os_ends_it_or_it_is_cancelled() {
    let holds = Arc::new(Mutex::new(0u32));
    let seen = holds.clone();
    let api = Api::start(move |r| match (r.method.as_str(), r.target.as_str()) {
        ("POST", "/message-requests") => Answer::Reply(200, succeeded(json!({"header": {"name": "answer-generated-for-session"}}))),
        ("GET", "/message-requests/req-1/hold") => {
            let mut n = seen.lock().unwrap();
            *n += 1;
            match *n {
                1 => Answer::Reply(200, json!({"reason": "SESSION_CLOSED"})),
                2 => Answer::Reply(404, json!({"family": "NOT_FOUND", "code": "NOT_FOUND", "message": "attach again"})),
                _ => Answer::Stall,
            }
        }
        _ => Answer::Reply(404, json!({"family": "NOT_FOUND", "code": "NOT_FOUND", "message": "no"})),
    });
    let h = linked_home();
    let controller = Arc::new(BlockingController::from_link(&h.home, &api.device_client()).unwrap());

    let sent = controller.send_request_via(ENDPOINT, None, "rtc-session", "initiate-session-with-offer", json!({}), SEC).unwrap();
    assert_eq!(sent.request_id, "req-1");
    assert_eq!(sent.reply["header"]["name"], "answer-generated-for-session");

    let cancel = HoldCancel::new();
    assert_eq!(controller.hold("req-1", &cancel).unwrap(), HoldEnd::Released("SESSION_CLOSED".into()));
    assert_eq!(controller.hold("req-1", &cancel).unwrap(), HoldEnd::Gone);
    let hold = api.to("/message-requests/req-1/hold");
    assert_eq!((hold[0].method.as_str(), bearer(&hold[0])), ("GET", format!("Bearer at-{SECRET}-1").as_str()));

    // The third hold stalls until it is cancelled from another thread.
    let (c, cancelled) = (controller.clone(), cancel.clone());
    let holder = std::thread::spawn(move || c.hold("req-1", &cancelled));
    let deadline = std::time::Instant::now() + SEC;
    while *holds.lock().unwrap() < 3 {
        assert!(std::time::Instant::now() < deadline, "the third hold never arrived");
        std::thread::yield_now();
    }
    cancel.cancel();
    assert_eq!(holder.join().unwrap().unwrap(), HoldEnd::Cancelled);
    assert_eq!(controller.hold("req-1", &cancel).unwrap(), HoldEnd::Cancelled, "a cancelled hold ends at once");
}
