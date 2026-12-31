use std::sync::Arc;
use std::time::Duration;

use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::*;

/// Echoes `params`, sleeps for `params.sleepMs`, and for `ask-secret`
/// performs a reverse `secret/get` call before answering.
struct TestHandler;

impl Handler for TestHandler {
    fn request(&self, peer: Peer, method: String, params: Value) -> BoxFuture<Result<Value, RpcError>> {
        Box::pin(async move {
            match method.as_str() {
                "echo" => {
                    if let Some(ms) = params.get("sleepMs").and_then(Value::as_u64) {
                        tokio::time::sleep(Duration::from_millis(ms)).await;
                    }
                    Ok(params)
                }
                "ask-secret" => {
                    let secret = peer
                        .request("secret/get", json!({"name": "k"}), Some(Duration::from_secs(5)))
                        .await
                        .map_err(CallError::into_rpc_error)?;
                    Ok(json!({"gotSecret": secret}))
                }
                "secret/get" => Ok(json!("s3cret")),
                "fail" => Err(RpcError::new(error_codes::DENIED, "no")),
                _ => Err(RpcError::method_not_found(&method)),
            }
        })
    }
}

fn pair(limits: Limits) -> (Peer, Peer) {
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let host = Peer::spawn(ar, aw, "host", Arc::new(TestHandler), limits);
    let worker = Peer::spawn(br, bw, "worker", Arc::new(TestHandler), limits);
    (host, worker)
}

/// Requests that time out are cancelled, and a cancelled handler stops.
#[tokio::test]
async fn a_timed_out_request_is_cancelled_on_the_other_side() {
    struct Slow(Arc<std::sync::atomic::AtomicBool>);
    /// Sets the flag when the handler's future is dropped (it never
    /// finishes on its own within the test).
    struct Dropped(Arc<std::sync::atomic::AtomicBool>);
    impl Drop for Dropped {
        fn drop(&mut self) {
            self.0.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }
    impl Handler for Slow {
        fn request(&self, _peer: Peer, _method: String, _params: Value) -> BoxFuture<Result<Value, RpcError>> {
            let guard = Dropped(self.0.clone());
            Box::pin(async move {
                let _guard = guard;
                tokio::time::sleep(Duration::from_secs(30)).await;
                Ok(Value::Null)
            })
        }
    }
    let limits = Limits { cancel_method: Some("request/cancel"), ..Limits::default() };
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let host = Peer::spawn(ar, aw, "host", Arc::new(TestHandler), limits);
    let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let _worker = Peer::spawn(br, bw, "worker", Arc::new(Slow(dropped.clone())), limits);
    let err = host.request("slow", Value::Null, Some(Duration::from_millis(50))).await.unwrap_err();
    assert_eq!(err, CallError::Timeout);
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
        assert!(tokio::time::Instant::now() < deadline, "the worker's handler was not cancelled");
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The peers still work.
    assert!(host.request("slow", Value::Null, Some(Duration::from_millis(10))).await.is_err());
}

/// A handler can tell which request it is answering.
#[tokio::test]
async fn a_handler_knows_its_request_id() {
    struct Ids;
    impl Handler for Ids {
        fn request(&self, _peer: Peer, _method: String, _params: Value) -> BoxFuture<Result<Value, RpcError>> {
            Box::pin(async { Ok(json!(current_request_id())) })
        }
    }
    let (a, b) = tokio::io::duplex(64 * 1024);
    let (ar, aw) = tokio::io::split(a);
    let (br, bw) = tokio::io::split(b);
    let host = Peer::spawn(ar, aw, "host", Arc::new(TestHandler), Limits::default());
    let _worker = Peer::spawn(br, bw, "worker", Arc::new(Ids), Limits::default());
    assert_eq!(host.request("x", Value::Null, None).await.unwrap(), json!("host:1"));
    assert_eq!(host.request("x", Value::Null, None).await.unwrap(), json!("host:2"));
    assert!(current_request_id().is_none());
}

/// Without `cancel_method`, `request/cancel` is an ordinary notification.
#[tokio::test]
async fn cancelling_is_off_by_default() {
    let (host, _worker) = pair(Limits::default());
    let call = tokio::spawn({
        let host = host.clone();
        async move { host.request("echo", json!({"sleepMs": 100}), None).await }
    });
    // A cancel for whatever ID it got changes nothing.
    for n in 1..=3 {
        host.notify("request/cancel", json!({"id": format!("host:{n}")})).await.unwrap();
    }
    assert_eq!(call.await.unwrap().unwrap(), json!({"sleepMs": 100}));
}

#[tokio::test]
async fn round_trip_and_typed_error() {
    let (host, _worker) = pair(Limits::default());
    let v = host.request("echo", json!({"a": 1}), None).await.unwrap();
    assert_eq!(v, json!({"a": 1}));
    let err = host.request("fail", Value::Null, None).await.unwrap_err();
    let CallError::Rpc(e) = err else { panic!("{err:?}") };
    assert_eq!(e.kind(), Some("DENIED"));
    let err = host.request("nope", Value::Null, None).await.unwrap_err();
    assert!(matches!(err, CallError::Rpc(RpcError { code: error_codes::METHOD_NOT_FOUND, .. })));
}

#[tokio::test]
async fn reverse_request_does_not_deadlock() {
    let (host, _worker) = pair(Limits::default());
    let v =
        tokio::time::timeout(Duration::from_secs(5), host.request("ask-secret", Value::Null, None)).await.expect("no deadlock").unwrap();
    assert_eq!(v, json!({"gotSecret": "s3cret"}));
}

#[tokio::test]
async fn responses_correlate_out_of_order() {
    let (host, _worker) = pair(Limits::default());
    let slow = host.request("echo", json!({"sleepMs": 200, "n": 1}), None);
    let fast = host.request("echo", json!({"n": 2}), None);
    let fast_first = tokio::select! {
        biased;
        r = fast => r.unwrap(),
        () = tokio::time::sleep(Duration::from_millis(150)) => panic!("fast request blocked by slow one"),
    };
    assert_eq!(fast_first["n"], 2);
    assert_eq!(slow.await.unwrap()["n"], 1);
}

#[tokio::test]
async fn remote_close_fails_pending_calls() {
    let (host, worker) = pair(Limits::default());
    let call = tokio::spawn({
        let host = host.clone();
        async move { host.request("echo", json!({"sleepMs": 5000}), None).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    worker.close().await;
    let r = tokio::time::timeout(Duration::from_secs(5), call).await.unwrap().unwrap();
    assert!(matches!(r, Err(CallError::Closed | CallError::Rpc(_))), "{r:?}");
    tokio::time::timeout(Duration::from_secs(5), host.closed()).await.unwrap();
    // Never written, so retry-safe: UNAVAILABLE even for a side-effecting call.
    let err = host.request("echo", Value::Null, None).await.unwrap_err();
    assert_eq!(err, CallError::NotSent);
    assert_eq!(err.into_outcome_error().code, error_codes::UNAVAILABLE);
    assert_eq!(CallError::Closed.into_outcome_error().code, error_codes::OUTCOME_UNKNOWN);
}

#[tokio::test]
async fn timeout_is_reported_and_cleared() {
    let (host, _worker) = pair(Limits::default());
    let r = host.request("echo", json!({"sleepMs": 500}), Some(Duration::from_millis(20))).await;
    assert_eq!(r, Err(CallError::Timeout));
    assert_eq!(r.unwrap_err().into_outcome_error().kind(), Some("OUTCOME_UNKNOWN"));
    assert!(host.lock_pending().is_empty());
}

#[tokio::test]
async fn priority_admission_is_bounded_and_only_a_sent_timeout_has_an_unknown_outcome() {
    let limits = Limits { max_outgoing_inflight: 2, reserved_outgoing: 1, ..Limits::default() };
    // No replies: exercise admission independently of a remote handler.
    let (stream, _remote) = tokio::io::duplex(4096);
    let (r, w) = tokio::io::split(stream);
    let peer = Peer::spawn(r, w, "client", Arc::new(NoopHandler), limits);
    let call = |name| peer.request_priority(name, Value::Null, Duration::from_millis(50));
    let ordinary = peer.request("busy", Value::Null, None);
    let priority = peer.request_priority("stop", Value::Null, Duration::from_secs(5));
    tokio::select! {
        biased;
        result = ordinary => panic!("unexpected reply {result:?}"),
        result = priority => panic!("unexpected reply {result:?}"),
        () = async {
            assert_eq!(peer.request("full", Value::Null, None).await, Err(CallError::Overloaded));
            assert_eq!(peer.lock_pending().len(), 2);
            assert_eq!(call("not sent").await, Err(CallError::Overloaded));
            assert_eq!(peer.inner.next_id.load(Ordering::Relaxed), 2);
        } => {}
    }
    let error = call("sent").await.unwrap_err();
    assert_eq!(error.into_outcome_error().kind(), Some("OUTCOME_UNKNOWN"));
    assert_eq!(peer.inner.next_id.load(Ordering::Relaxed), 3);
    peer.close().await;
}

#[tokio::test]
async fn incoming_capacity_is_bounded() {
    let limits = Limits { max_incoming_inflight: 1, ..Limits::default() };
    let (host, _worker) = pair(limits);
    let first = tokio::spawn({
        let host = host.clone();
        async move { host.request("echo", json!({"sleepMs": 300}), None).await }
    });
    tokio::time::sleep(Duration::from_millis(50)).await;
    let second = host.request("echo", json!({}), None).await.unwrap_err();
    let CallError::Rpc(e) = second else { panic!() };
    assert_eq!(e.kind(), Some("OVERLOADED"));
    assert!(first.await.unwrap().is_ok());
}

#[tokio::test]
async fn raw_protocol_errors_get_replies_and_oversized_frame_closes() {
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let limits = Limits { max_frame_bytes: 256, ..Limits::default() };
    let peer = Peer::spawn(sr, sw, "host", Arc::new(TestHandler), limits);
    let (cr, mut cw) = tokio::io::split(client);
    let mut lines = BufReader::new(cr).lines();

    cw.write_all(b"[]\n").await.unwrap();
    let reply: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(reply["error"]["code"], error_codes::INVALID_REQUEST);
    assert_eq!(reply["id"], Value::Null);

    cw.write_all(b"{\"jsonrpc\":\"2.0\",\"id\":7,\"method\":\"echo\",\"params\":[1]}\n").await.unwrap();
    let reply: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
    assert_eq!(reply["id"], 7);
    assert_eq!(reply["result"], json!([1]));

    let big = format!("{}\n", "x".repeat(1000));
    cw.write_all(big.as_bytes()).await.unwrap();
    tokio::time::timeout(Duration::from_secs(5), peer.closed()).await.unwrap();
}

/// F22: a peer that floods requests past capacity gets a prompt OVERLOADED
/// for each one it cannot run, exactly one reply per request, and cannot
/// hold up the replies to calls made the other way.
#[tokio::test]
async fn a_request_flood_gets_one_reply_each_and_does_not_block_replies() {
    const FLOOD: u64 = 200;
    let (client, server) = tokio::io::duplex(64 * 1024);
    let (sr, sw) = tokio::io::split(server);
    let limits = Limits { max_incoming_inflight: 2, ..Limits::default() };
    let host = Peer::spawn(sr, sw, "host", Arc::new(TestHandler), limits);
    let (cr, mut cw) = tokio::io::split(client);

    let mut flood = String::new();
    for id in 1..=FLOOD {
        flood += &json!({"jsonrpc": "2.0", "id": id, "method": "echo", "params": {"sleepMs": 1000}}).to_string();
        flood.push('\n');
    }
    cw.write_all(flood.as_bytes()).await.unwrap();

    // The flooding side reads replies and answers the host's own call.
    let (call_tx, mut call_rx) = tokio::sync::mpsc::unbounded_channel::<Value>();
    let reader = tokio::spawn(async move {
        let mut lines = BufReader::new(cr).lines();
        let mut replies: Vec<Value> = Vec::new();
        while replies.len() < usize::try_from(FLOOD).unwrap() {
            let line: Value = serde_json::from_str(&lines.next_line().await.unwrap().unwrap()).unwrap();
            if line.get("method").is_some() {
                call_tx.send(line).unwrap();
            } else {
                replies.push(line);
            }
        }
        replies
    });
    let answer = tokio::spawn(async move {
        let call = call_rx.recv().await.unwrap();
        let reply = format!("{{\"jsonrpc\":\"2.0\",\"id\":{},\"result\":\"pong\"}}\n", call["id"]);
        cw.write_all(reply.as_bytes()).await.unwrap();
        cw
    });

    // Well inside the 1 s the two admitted requests hold their slots.
    let pong = tokio::time::timeout(Duration::from_millis(900), host.request("ping", Value::Null, None)).await;
    assert_eq!(pong.expect("the host's own call was held up by the flood").unwrap(), json!("pong"));

    let replies = tokio::time::timeout(Duration::from_secs(10), reader).await.unwrap().unwrap();
    let mut ids: Vec<u64> = replies.iter().map(|r| r["id"].as_u64().unwrap()).collect();
    ids.sort_unstable();
    assert_eq!(ids, (1..=FLOOD).collect::<Vec<_>>(), "exactly one reply per request");
    let overloaded = replies.iter().filter(|r| r["error"]["code"] == error_codes::OVERLOADED).count();
    let done = replies.iter().filter(|r| r["result"]["sleepMs"] == 1000).count();
    assert_eq!((done, overloaded), (2, 198));
    drop(answer.await.unwrap());
}

/// A reader that never yields data and records when it is dropped.
struct DropFlag(Arc<std::sync::atomic::AtomicBool>);

impl tokio::io::AsyncRead for DropFlag {
    fn poll_read(
        self: std::pin::Pin<&mut Self>,
        _cx: &mut std::task::Context<'_>,
        _buf: &mut tokio::io::ReadBuf<'_>,
    ) -> std::task::Poll<std::io::Result<()>> {
        std::task::Poll::Pending
    }
}

impl Drop for DropFlag {
    fn drop(&mut self) {
        self.0.store(true, Ordering::SeqCst);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn close_returns_only_after_the_reader_is_dropped() {
    // A Windows named pipe stays open until both halves are dropped, so a
    // listener can create its next first instance only after `close`.
    for round in 0..200 {
        let dropped = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let peer = Peer::spawn(DropFlag(dropped.clone()), tokio::io::sink(), "t", Arc::new(TestHandler), Limits::default());
        peer.close().await;
        assert!(dropped.load(Ordering::SeqCst), "round {round}: the read half outlived close()");
    }
}

#[tokio::test]
async fn a_stdio_server_answers_what_it_read_before_the_input_closed() {
    for (limits, answered) in [(Limits::stdio_server(), true), (Limits::default(), false)] {
        let (client, server) = tokio::io::duplex(64 * 1024);
        let (sr, sw) = tokio::io::split(server);
        let peer = Peer::spawn(sr, sw, "server", Arc::new(TestHandler), limits);
        let (cr, mut cw) = tokio::io::split(client);
        // A client that writes its requests and closes its end at once.
        let requests =
            [r#"{"jsonrpc":"2.0","id":1,"method":"echo","params":{"sleepMs":50}}"#, r#"{"jsonrpc":"2.0","id":2,"method":"fail"}"#];
        for line in requests {
            cw.write_all(
                format!(
                    "{line}
"
                )
                .as_bytes(),
            )
            .await
            .unwrap();
        }
        cw.shutdown().await.unwrap();
        drop(cw);
        let mut lines = BufReader::new(cr).lines();
        let mut ids = vec![];
        while let Some(line) = tokio::time::timeout(Duration::from_secs(10), lines.next_line()).await.unwrap().unwrap() {
            ids.push(serde_json::from_str::<Value>(&line).unwrap()["id"].clone());
        }
        ids.sort_by_key(Value::as_u64);
        if answered {
            assert_eq!(ids, [json!(1), json!(2)], "both requests are answered, then the output closes");
        } else {
            assert!(!ids.contains(&json!(1)), "by default the slow request is abandoned at end of input");
        }
        tokio::time::timeout(Duration::from_secs(10), peer.closed()).await.unwrap();
    }
}
