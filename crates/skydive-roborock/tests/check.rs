//! `check` (Skydive part 2, F3) against fakes on loopback: a token file, a Codex `auth.json`, a
//! fake endpoint read, a TCP listener for chatgpt.com, a fake STUN server and a fake TURN relay.
//! Nothing leaves this computer.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic, clippy::indexing_slicing)]

use std::cell::Cell;
use std::net::{SocketAddr, TcpListener, UdpSocket};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::thread::JoinHandle;
use std::time::Duration;

use base64::Engine as _;
use serde_json::{Value, json};
use skydive_roborock::check::{self, Outcome, Plan, PortOsSignIn, Rung};
use skydive_roborock::exit;
use skydive_roborock::portos::RemoteControl;
use skydive_roborock::{BatchLimits, Bounds};

/// The token file is checked against the real clock, so the tests are too.
fn now() -> u64 {
    portos_cloud::unix_now()
}

fn jwt(claims: &Value) -> String {
    format!("e30.{}.c2ln", base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(claims.to_string()))
}

/// A UDP server on loopback that answers each datagram with `answer(request)`, until dropped.
struct Udp {
    addr: SocketAddr,
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Udp {
    fn start(answer: impl Fn(&[u8]) -> Option<Vec<u8>> + Send + 'static) -> Udp {
        let socket = UdpSocket::bind("127.0.0.1:0").unwrap();
        socket.set_read_timeout(Some(Duration::from_millis(50))).unwrap();
        let addr = socket.local_addr().unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let stopped = Arc::clone(&stop);
        let thread = std::thread::spawn(move || {
            let mut buf = [0u8; 1500];
            while !stopped.load(Ordering::SeqCst) {
                if let Ok((n, from)) = socket.recv_from(&mut buf)
                    && let Some(reply) = answer(&buf[..n])
                {
                    let _ = socket.send_to(&reply, from);
                }
            }
        });
        Udp { addr, stop, thread: Some(thread) }
    }
}

impl Drop for Udp {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::SeqCst);
        if let Some(t) = self.thread.take() {
            let _ = t.join();
        }
    }
}

fn stun_server() -> Udp {
    Udp::start(|req| {
        let id = skydive_rtc::stun::request_id(req)?;
        Some(skydive_rtc::stun::binding_success(&id, "203.0.113.7:40000".parse().unwrap()))
    })
}

/// A relay that refuses an Allocate without credentials (401), as a real one does.
fn turn_relay() -> Udp {
    Udp::start(|req| {
        let mut reply = req.get(..20)?.to_vec();
        reply[0..2].copy_from_slice(&0x0113u16.to_be_bytes());
        reply[2..4].copy_from_slice(&8u16.to_be_bytes());
        reply.extend_from_slice(&[0, 9, 0, 4, 0, 0, 4, 1]); // ERROR-CODE 401
        Some(reply)
    })
}

struct Files {
    _dir: tempfile::TempDir,
    token: PathBuf,
    auth: PathBuf,
}

fn files(token_exp: u64, chatgpt_exp: u64) -> Files {
    let dir = tempfile::tempdir().unwrap();
    let token = dir.path().join("token");
    std::fs::write(&token, jwt(&json!({"sub": "port1/principals/p1", "exp": token_exp}))).unwrap();
    let auth = dir.path().join("auth.json");
    std::fs::write(&auth, json!({"access_token": jwt(&json!({"exp": chatgpt_exp})), "account_id": "acct-1"}).to_string()).unwrap();
    Files { _dir: dir, token, auth }
}

fn run(plan: Plan<'_>) -> (Vec<Rung>, Result<(), exit::Failure>) {
    let mut rungs = Vec::new();
    let result = check::run(plan, |r| rungs.push(r.clone()));
    (rungs, result)
}

#[test]
fn every_rung_passes_against_fakes() {
    let f = files(now() + 2 * 3600 + 150, now() + 3 * 3600 + 630);
    let (stun, turn) = (stun_server(), turn_relay());
    let chatgpt = TcpListener::bind("127.0.0.1:0").unwrap();
    let rc = RemoteControl { bounds: Bounds::default(), move_batch: Some(BatchLimits { max_moves: 20, max_ms: 30_000 }) };
    let plan = Plan {
        portos: PortOsSignIn::TokenFile(f.token.clone()),
        chatgpt_auth: Some(f.auth.clone()),
        endpoint: Some(Box::new(move || Ok(Some(rc)))),
        chatgpt: chatgpt.local_addr().unwrap().to_string(),
        stun: vec![stun.addr.to_string()],
        turn: Some(turn.addr.to_string()),
        now: now(),
    };
    let (rungs, result) = run(plan);
    let lines: Vec<String> = rungs.iter().map(Rung::line).collect();
    assert!(result.is_ok(), "{lines:#?}");
    let names: Vec<&str> = rungs.iter().map(|r| r.name).collect();
    assert_eq!(names, ["Port OS sign-in", "ChatGPT sign-in", "robot endpoint", "chatgpt.com", "STUN", "TURN relay"]);
    for r in &rungs {
        assert!(matches!(r.outcome, Outcome::Ok(_)), "{}", r.line());
    }
    assert!(lines[0].contains("token file, 2 h 2 min left"), "{}", lines[0]);
    assert!(lines[1].contains("access token, 3 h 10 min left"), "the ChatGPT token's time left: {}", lines[1]);
    assert!(lines[2].contains("move-batch up to 20 moves"), "{}", lines[2]);
    for (i, r) in rungs.iter().enumerate() {
        assert_eq!(r.ms.is_some(), i >= 2, "round trips for the network rungs: {}", r.line());
    }
    assert!(lines[2..].iter().all(|l| l.contains(" ms ")), "{lines:#?}");
    assert!(lines[5].contains("asks for credentials"), "{}", lines[5]);
    for r in &rungs {
        let j = r.json();
        assert_eq!(j["state"], "ok", "{j}");
    }
}

#[test]
fn an_expired_port_os_token_is_not_signed_in_and_nothing_else_runs() {
    let f = files(now() - 5, now() + 3600);
    let read = Cell::new(false);
    let plan = Plan {
        portos: PortOsSignIn::TokenFile(f.token.clone()),
        chatgpt_auth: Some(f.auth.clone()),
        endpoint: Some(Box::new(|| {
            read.set(true);
            Ok(None)
        })),
        chatgpt: "127.0.0.1:9".into(),
        stun: vec![],
        turn: None,
        now: now(),
    };
    let (rungs, result) = run(plan);
    let failure = result.unwrap_err();
    assert_eq!((failure.exit, failure.reason()), (exit::NOT_SIGNED_IN, Some("TOKEN_EXPIRED")));
    assert!(rungs[0].line().contains("expired"), "{}", rungs[0].line());
    assert!(rungs[1..].iter().all(|r| matches!(&r.outcome, Outcome::Skipped(d) if d.contains("not run"))), "{rungs:#?}");
    assert!(!read.get(), "the endpoint is not read");
}

#[test]
fn an_expired_chatgpt_token_is_not_signed_in() {
    let f = files(now() + 3600, now() - 1);
    let plan = Plan {
        portos: PortOsSignIn::TokenFile(f.token.clone()),
        chatgpt_auth: Some(f.auth.clone()),
        endpoint: None,
        chatgpt: "127.0.0.1:9".into(),
        stun: vec![],
        turn: None,
        now: now(),
    };
    let (rungs, result) = run(plan);
    let failure = result.unwrap_err();
    assert_eq!((failure.exit, failure.reason()), (exit::NOT_SIGNED_IN, Some("CHATGPT_TOKEN_EXPIRED")));
    assert!(matches!(rungs[0].outcome, Outcome::Ok(_)));
    assert!(matches!(rungs[1].outcome, Outcome::Failed(_)));
}

#[test]
fn no_link_is_not_signed_in_and_a_revoked_one_has_its_own_code() {
    let home = tempfile::tempdir().unwrap();
    let plan = Plan {
        portos: PortOsSignIn::Link(portos_config::Home::resolve(Some(home.path().to_path_buf())).unwrap()),
        chatgpt_auth: None,
        endpoint: None,
        chatgpt: "127.0.0.1:9".into(),
        stun: vec![],
        turn: None,
        now: now(),
    };
    let failure = run(plan).1.unwrap_err();
    assert_eq!((failure.exit, failure.reason()), (exit::NOT_SIGNED_IN, Some("NOT_LINKED")));

    let f = files(now() + 3600, now() + 3600);
    let plan = Plan {
        portos: PortOsSignIn::TokenFile(f.token.clone()),
        chatgpt_auth: Some(f.auth.clone()),
        endpoint: Some(Box::new(|| Err(portos_cloud::controller::ControllerError::Unauthorized.into()))),
        chatgpt: "127.0.0.1:9".into(),
        stun: vec![],
        turn: None,
        now: now(),
    };
    let failure = run(plan).1.unwrap_err();
    assert_eq!((failure.exit, failure.reason()), (exit::LINK_REVOKED, Some("LINK_REVOKED")));
}
