//! Policy tests (contract §5): the production engine with the fake backend,
//! run in-process and again across the helper protocol (`remote.rs`), so a
//! backend behind the user-session helper behaves exactly like a local one.

mod in_process {
    use serde_json::{Value, json};

    use crate::fake::{BROWSER_APP, FIXTURE_APP, OTHER_APP};
    use crate::*;

    type TestBackend = FakeBackend;

    async fn backend(fake: FakeBackend) -> TestBackend {
        fake
    }

    include!("tests/engine_suite.rs");
}

mod over_helper_protocol {
    use serde_json::{Value, json};

    use crate::fake::{BROWSER_APP, FIXTURE_APP, OTHER_APP};
    use crate::*;

    type TestBackend = RemoteBackend;

    async fn backend(fake: FakeBackend) -> TestBackend {
        let (worker_end, helper_end) = tokio::io::duplex(1024 * 1024);
        let (hr, hw) = tokio::io::split(helper_end);
        serve_backend(fake, hr, hw);
        let (wr, ww) = tokio::io::split(worker_end);
        RemoteBackend::connect_streams(wr, ww).await.unwrap()
    }

    include!("tests/engine_suite.rs");
}

mod helper_protocol {
    use std::sync::Arc;

    use portos_jsonrpc::{BoxFuture, Handler, Peer, RpcError};
    use serde_json::{Value, json};

    use crate::backend::{BackendErrorKind, Button, Input, Rect, ValidatedAction, WindowRef};
    use crate::remote::{HELPER_PROTOCOL_VERSION, helper_limits};
    use crate::*;

    fn pipe() -> ((impl tokio::io::AsyncRead, impl tokio::io::AsyncWrite), (impl tokio::io::AsyncRead, impl tokio::io::AsyncWrite)) {
        let (a, b) = tokio::io::duplex(1024 * 1024);
        (tokio::io::split(a), tokio::io::split(b))
    }

    #[tokio::test]
    async fn types_round_trip_through_json() {
        let window = WindowRef { window_id: "w".into(), app_id: "a".into(), title: "t".into(), epoch: 7 };
        for input in [
            Input::Click { x: 1, y: 2, button: Button::Right, count: 2 },
            Input::ElementAction { element_id: "e".into(), action: "press".into() },
            Input::TypeText("hi".into()),
            Input::PressKeys(vec!["ctrl".into(), "a".into()]),
        ] {
            let action = ValidatedAction { window: window.clone(), input };
            let v = serde_json::to_value(&action).unwrap();
            assert_eq!(serde_json::from_value::<ValidatedAction>(v).unwrap(), action);
        }
        let v = serde_json::to_value(Input::Click { x: 1, y: 2, button: Button::Left, count: 1 }).unwrap();
        assert_eq!(v, json!({"type": "click", "args": {"x": 1, "y": 2, "button": "left", "count": 1}}));
        let v = serde_json::to_value(Input::TypeText("hi".into())).unwrap();
        assert_eq!(v, json!({"type": "type-text", "args": "hi"}));
        assert!(Rect { x: 0, y: 0, width: 2, height: 2 }.contains(1, 1));
    }

    #[tokio::test]
    async fn backend_errors_keep_their_kind() {
        let ((hr, hw), (wr, ww)) = pipe();
        serve_backend(FakeBackend::default(), hr, hw);
        let remote = RemoteBackend::connect_streams(wr, ww).await.unwrap();
        assert_eq!(remote.capabilities().kind, "fake");
        let err = remote.windows("no-such-app").await.unwrap_err();
        assert_eq!(err.kind, BackendErrorKind::NotFound, "{err:?}");
        let png = remote.observe("win-1").await.unwrap().image;
        assert!(png.starts_with(&[0x89, b'P', b'N', b'G']), "image bytes survive base64");
    }

    /// A helper that hangs up on every request after the handshake.
    struct HangUp;
    impl Handler for HangUp {
        fn request(&self, peer: Peer, method: String, _params: Value) -> BoxFuture<Result<Value, RpcError>> {
            Box::pin(async move {
                if method == "backend/hello" {
                    return Ok(json!({"protocolVersion": HELPER_PROTOCOL_VERSION, "capabilities": FakeBackend::default().capabilities()}));
                }
                peer.close().await;
                std::future::pending().await
            })
        }
    }

    #[tokio::test]
    async fn a_lost_helper_is_outcome_unknown_for_input() {
        let ((hr, hw), (wr, ww)) = pipe();
        Peer::spawn(hr, hw, "helper", Arc::new(HangUp), helper_limits());
        let remote = RemoteBackend::connect_streams(wr, ww).await.unwrap();
        let window = WindowRef { window_id: "w".into(), app_id: "a".into(), title: "t".into(), epoch: 1 };
        let err = remote.act(ValidatedAction { window, input: Input::TypeText("x".into()) }).await.unwrap_err();
        // Failed maps to OUTCOME_UNKNOWN in the engine: the input may have been applied.
        assert_eq!(err.kind, BackendErrorKind::Failed, "{err:?}");
    }

    /// A helper from a different protocol generation.
    struct NextGeneration;
    impl Handler for NextGeneration {
        fn request(&self, _peer: Peer, _method: String, _params: Value) -> BoxFuture<Result<Value, RpcError>> {
            Box::pin(async { Ok(json!({"protocolVersion": HELPER_PROTOCOL_VERSION + 1, "capabilities": {}})) })
        }
    }

    #[tokio::test]
    async fn a_helper_protocol_mismatch_is_refused() {
        let ((hr, hw), (wr, ww)) = pipe();
        Peer::spawn(hr, hw, "helper", Arc::new(NextGeneration), helper_limits());
        let err = RemoteBackend::connect_streams(wr, ww).await.err().unwrap();
        assert_eq!(err.kind, BackendErrorKind::Unsupported);
        assert!(err.message.contains("protocol"), "{}", err.message);
    }
}

mod broker {
    use std::time::Duration;

    use portos_jsonrpc::{RpcError, error_codes};
    use serde_json::json;
    use tokio::io::{AsyncReadExt, DuplexStream};

    use crate::broker::{Broker, PeerIdentity, Role, SessionStatus, attach_worker, register_helper};
    use crate::fake::FIXTURE_APP;
    use crate::*;

    fn who(role: Role, user: &str, session: &str) -> PeerIdentity {
        PeerIdentity { role, user: user.into(), session: session.into() }
    }

    /// One connection to the broker, served as the transport would.
    fn dial(broker: &Broker, identity: PeerIdentity) -> (DuplexStream, tokio::task::JoinHandle<Result<(), RpcError>>) {
        let (client, server) = tokio::io::duplex(1024 * 1024);
        let broker = broker.clone();
        (client, tokio::spawn(async move { broker.serve_connection(server, identity).await }))
    }

    async fn helper(broker: &Broker, fake: FakeBackend) -> u64 {
        let (stream, _) = dial(broker, who(Role::Helper, "alice", "s1"));
        let (generation, link) = register_helper(stream, "s1").await.unwrap();
        let (r, w) = tokio::io::split(link);
        serve_backend(fake, r, w);
        generation
    }

    async fn worker(broker: &Broker, user: &str) -> Result<RemoteBackend, RpcError> {
        let (stream, _) = dial(broker, who(Role::Worker, user, "service"));
        let (_, link) = attach_worker(stream, "s1").await?;
        let (r, w) = tokio::io::split(link);
        Ok(RemoteBackend::connect_streams(r, w).await.unwrap())
    }

    fn status(generation: u64, attached: bool) -> Vec<SessionStatus> {
        vec![SessionStatus { session: "s1".into(), generation, attached }]
    }

    async fn until(what: &str, mut check: impl FnMut() -> bool) {
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while !check() {
            assert!(tokio::time::Instant::now() < deadline, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    #[tokio::test]
    async fn the_engine_reaches_the_helper_through_the_broker() {
        let broker = Broker::new();
        let fake = FakeBackend::default();
        let generation = helper(&broker, fake.clone()).await;
        assert_eq!(broker.sessions(), status(generation, false));

        let remote = worker(&broker, "alice").await.unwrap();
        assert_eq!(broker.sessions(), status(generation, true));
        let e = Engine::new(remote, Settings::from_config(&json!({"backend": "fake", "allowed_apps": [FIXTURE_APP]})).unwrap());
        let sid = e.computer_use("start-session", &json!({})).await.unwrap()["sessionId"].clone();
        let target = json!({"appId": FIXTURE_APP, "windowId": "win-1"});
        let o = e.computer_use("observe", &json!({"sessionId": sid, "target": target})).await.unwrap();
        let pos = json!({"x": 20, "y": 20});
        e.computer_use("click", &json!({"sessionId": sid, "observationId": o["observationId"], "target": target, "position": pos}))
            .await
            .unwrap();
        assert_eq!(fake.with_state(|s| s.counter), 1, "the click crossed the broker to the helper's backend");
    }

    #[tokio::test]
    async fn attaching_without_a_helper_is_unavailable() {
        let err = worker(&Broker::new(), "alice").await.err().unwrap();
        assert_eq!(err.code, error_codes::UNAVAILABLE, "{err:?}");
    }

    #[tokio::test]
    async fn one_worker_per_helper_and_no_takeover_while_attached() {
        let broker = Broker::new();
        let generation = helper(&broker, FakeBackend::default()).await;
        let _first = worker(&broker, "alice").await.unwrap();
        assert_eq!(worker(&broker, "alice").await.err().unwrap().code, error_codes::CONFLICT);

        let (stream, _) = dial(&broker, who(Role::Helper, "alice", "s1"));
        assert_eq!(register_helper(stream, "s1").await.err().unwrap().code, error_codes::CONFLICT);
        assert_eq!(broker.sessions(), status(generation, true), "the attached helper is untouched");
    }

    #[tokio::test]
    async fn identity_comes_from_the_transport() {
        let broker = Broker::new();
        // A helper cannot register someone else's login session.
        let (stream, served) = dial(&broker, who(Role::Helper, "alice", "s2"));
        assert_eq!(register_helper(stream, "s1").await.err().unwrap().code, error_codes::DENIED);
        assert_eq!(served.await.unwrap().unwrap_err().code, error_codes::DENIED);
        // A worker connection cannot register as a helper, nor a helper attach.
        let (stream, _) = dial(&broker, who(Role::Worker, "alice", "s1"));
        assert_eq!(register_helper(stream, "s1").await.err().unwrap().code, error_codes::DENIED);
        helper(&broker, FakeBackend::default()).await;
        let (stream, _) = dial(&broker, who(Role::Helper, "alice", "s1"));
        assert_eq!(attach_worker(stream, "s1").await.err().unwrap().code, error_codes::DENIED);
        // A worker for another user cannot reach alice's desktop.
        assert_eq!(worker(&broker, "mallory").await.err().unwrap().code, error_codes::DENIED);
        assert!(worker(&broker, "alice").await.is_ok(), "the refusals left the helper available");
    }

    #[tokio::test]
    async fn a_restarted_helper_replaces_an_idle_one() {
        let broker = Broker::new();
        let (stream, _) = dial(&broker, who(Role::Helper, "alice", "s1"));
        let (first, mut old) = register_helper(stream, "s1").await.unwrap();
        let second = helper(&broker, FakeBackend::default()).await;
        assert!(second > first);
        assert_eq!(broker.sessions(), status(second, false));
        let mut buf = [0u8; 1];
        assert_eq!(old.read(&mut buf).await.unwrap(), 0, "the replaced helper's link is closed");
    }

    #[tokio::test]
    async fn an_attachment_is_single_use() {
        let broker = Broker::new();
        helper(&broker, FakeBackend::default()).await;
        let remote = worker(&broker, "alice").await.unwrap();
        remote.close().await;
        until("the broker to release the session", || broker.sessions().is_empty()).await;
        assert_eq!(worker(&broker, "alice").await.err().unwrap().code, error_codes::UNAVAILABLE, "the helper must register again");
        helper(&broker, FakeBackend::default()).await;
        assert!(worker(&broker, "alice").await.is_ok());
    }

    #[tokio::test]
    async fn a_helper_that_hangs_up_makes_the_worker_side_unavailable() {
        let broker = Broker::new();
        let (stream, _) = dial(&broker, who(Role::Helper, "alice", "s1"));
        let (_, link) = register_helper(stream, "s1").await.unwrap();
        let (r, w) = tokio::io::split(link);
        let helper_peer = serve_backend(FakeBackend::default(), r, w);
        let remote = worker(&broker, "alice").await.unwrap();
        assert!(remote.interactive_session_available());

        helper_peer.close().await;
        until("the worker to see the helper go", || !remote.interactive_session_available()).await;
        until("the broker to release the session", || broker.sessions().is_empty()).await;
    }

    #[tokio::test]
    async fn the_handshake_is_versioned_and_bounded() {
        use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};
        let broker = Broker::new();
        let (mut stream, served) = dial(&broker, who(Role::Helper, "alice", "s1"));
        stream
            .write_all(
                b"{\"jsonrpc\":\"2.0\",\"id\":1,\"method\":\"broker/register\",\"params\":{\"brokerProtocol\":9,\"session\":\"s1\"}}\n",
            )
            .await
            .unwrap();
        let mut line = String::new();
        BufReader::new(&mut stream).read_line(&mut line).await.unwrap();
        let reply: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(reply["error"]["data"]["type"], "INCOMPATIBLE_PROTOCOL", "{reply}");
        assert_eq!(served.await.unwrap().unwrap_err().code, error_codes::INCOMPATIBLE_PROTOCOL);

        let (mut stream, served) = dial(&broker, who(Role::Helper, "alice", "s1"));
        stream.write_all(&vec![b'x'; 70 * 1024]).await.unwrap();
        assert_eq!(served.await.unwrap().unwrap_err().code, error_codes::INVALID_REQUEST, "an endless handshake line is refused");
        assert_eq!(broker.sessions(), []);
    }
}
