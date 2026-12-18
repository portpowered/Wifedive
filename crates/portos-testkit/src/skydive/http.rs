//! A tiny HTTP/1.1 responder on loopback for `POST /realtime/sd`.

#![allow(clippy::unwrap_used, clippy::expect_used, clippy::panic)]

use std::net::Ipv4Addr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncReadExt, AsyncWriteExt};

use super::FAKE_SESSION_ID;
use super::peer::{Peer, PeerScript};

/// One canned HTTP answer for a [`FakeServer`].
pub enum Reply {
    Status(u16, String),
    /// Answer the offer with a [`Peer`] running `PeerScript`, as a 201.
    Answer(PeerScript),
    /// Read the request, then never answer.
    Hang,
    /// A 201 whose answer is real SDP from a peer that is already gone:
    /// ICE never connects.
    DeadAnswer,
}

/// What a [`FakeServer`] recorded of one request.
#[derive(Debug, Clone)]
pub struct Request {
    pub head: String,
    pub body: Vec<u8>,
}

/// An HTTP/1.1 server on loopback that answers requests in order.
pub struct FakeServer {
    pub url: String,
    pub requests: Arc<Mutex<Vec<Request>>>,
    pub peers: Arc<Mutex<Vec<Peer>>>,
    task: tokio::task::JoinHandle<()>,
}

impl FakeServer {
    pub async fn start(replies: Vec<Reply>) -> FakeServer {
        let listener = tokio::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).await.unwrap();
        let url = format!("http://{}/realtime/sd", listener.local_addr().unwrap());
        let requests = Arc::new(Mutex::new(Vec::new()));
        let peers = Arc::new(Mutex::new(Vec::new()));
        let (requests2, peers2) = (Arc::clone(&requests), Arc::clone(&peers));
        let task = tokio::spawn(async move {
            for reply in replies {
                let Ok((mut stream, _)) = listener.accept().await else { return };
                let Some(request) = read_request(&mut stream).await else { continue };
                requests2.lock().unwrap().push(request.clone());
                let (status, body) = match reply {
                    Reply::Status(status, body) => (status, body),
                    Reply::Hang => {
                        tokio::time::sleep(Duration::from_secs(600)).await;
                        return;
                    }
                    Reply::DeadAnswer => {
                        let (answer, peer) = answer_offer(&request, PeerScript::default()).await;
                        // Dropping a peer joins its thread; do it off the runtime.
                        let _ = tokio::task::spawn_blocking(move || drop(peer)).await;
                        (201, answer)
                    }
                    Reply::Answer(script) => {
                        let (answer, peer) = answer_offer(&request, script).await;
                        peers2.lock().unwrap().push(peer);
                        (201, answer)
                    }
                };
                respond(&mut stream, status, &body).await;
            }
        });
        FakeServer { url, requests, peers, task }
    }

    #[must_use]
    pub fn requests(&self) -> Vec<Request> {
        self.requests.lock().unwrap().clone()
    }
}

impl Drop for FakeServer {
    fn drop(&mut self) {
        self.task.abort();
    }
}

/// The offered SDP, session and optional reservation flag.
pub(super) fn parse_offer(request: &Request) -> (String, Value, Option<bool>) {
    let mut doc: Value = serde_json::from_slice(&request.body).unwrap();
    (doc["transport"]["sdp"].as_str().unwrap().to_owned(), doc["session"].take(), doc["transport"]["instant_connect"].as_bool())
}

/// Starts a peer answering the offer in `request`; the 201 body and the peer.
pub(super) async fn answer_offer(request: &Request, script: PeerScript) -> (String, Peer) {
    let (offer, _, _) = parse_offer(request);
    let peer = tokio::task::spawn_blocking(move || Peer::answer(&offer, script)).await.unwrap();
    let body = json!({"session": {"id": FAKE_SESSION_ID}, "transport": {"sdp": peer.answer}}).to_string();
    (body, peer)
}

pub(super) async fn respond(stream: &mut tokio::net::TcpStream, status: u16, body: &str) {
    let head =
        format!("HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n", body.len());
    let _ = stream.write_all(head.as_bytes()).await;
    let _ = stream.write_all(body.as_bytes()).await;
    let _ = stream.shutdown().await;
}

/// How long a client may take to send its request.
pub(super) const READ_LIMIT: Duration = Duration::from_secs(10);

/// Reads one request; `None` if the connection ends or fails before a whole
/// request arrived, or if it takes longer than [`READ_LIMIT`].
pub(super) async fn read_request(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    tokio::time::timeout(READ_LIMIT, read_whole(stream)).await.ok().flatten()
}

async fn read_whole(stream: &mut tokio::net::TcpStream) -> Option<Request> {
    let mut data = Vec::new();
    let mut chunk = [0u8; 8192];
    loop {
        let n = stream.read(&mut chunk).await.ok()?;
        if n == 0 {
            return None;
        }
        data.extend_from_slice(&chunk[..n]);
        if let Some(end) = data.windows(4).position(|w| w == b"\r\n\r\n") {
            let head = String::from_utf8_lossy(&data[..end]).into_owned();
            let length = head
                .lines()
                .find_map(|l| l.to_ascii_lowercase().strip_prefix("content-length:").and_then(|v| v.trim().parse::<usize>().ok()))
                .unwrap_or(0);
            if data.len() >= end + 4 + length {
                return Some(Request { head, body: data[end + 4..end + 4 + length].to_vec() });
            }
        }
    }
}
