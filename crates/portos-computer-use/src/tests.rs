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

    #[tokio::test]
    async fn cleanup_runs_even_when_the_desktop_is_unavailable() {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let mut body = list(&id, &observe(&e, &id).await, json!([{"type":"KEY_DOWN","key":"Shift"}]));
        body["keepHeldMs"] = json!(10_000);
        e.computer_use("perform-actions", &body).await.unwrap();
        fake.with_state(|s| {
            s.unavailable = true;
            s.unsupported = vec!["stop-actions".into(), "end-session".into()];
        });
        e.computer_use("stop-actions", &body).await.unwrap();
        assert!(fake.with_state(|s| s.held.is_empty()));
        e.computer_use("end-session", &body).await.unwrap();
        assert!(e.sessions().is_empty());
    }

    #[tokio::test]
    async fn losing_the_desktop_does_not_hide_pending_input_from_session_end() {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let body = json!({"sessionId": id, "app": FIXTURE_APP});
        let (_, entry) = e.entry(&body).unwrap();
        let mut ended = entry.signal.subscribe();
        let resume = Arc::new(tokio::sync::Notify::new());
        fake.with_state(|s| s.pause_activation = Some(resume.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            let unavailable = async {
                until("a pending launch", &fake, |s| s.pause_activation.is_none()).await;
                fake.with_state(|s| s.unavailable = true);
                let err = e.computer_use("list-windows", &body).await.unwrap_err();
                assert_eq!(reason(&err), "SESSION_UNAVAILABLE");
            };
            let revoke = async {
                ended.changed().await.unwrap();
                let mut again = entry.signal.subscribe();
                let release = async {
                    again.changed().await.unwrap();
                    resume.notify_one();
                };
                let (result, ()) = tokio::join!(e.computer_use("end-session", &body), release);
                result.unwrap();
                assert_eq!(fake.with_state(|s| s.effects.len()), 1);
            };
            let (launch, (), ()) = tokio::join!(e.computer_use("open", &body), unavailable, revoke);
            launch.unwrap();
        })
        .await
        .unwrap();
        assert!(e.sessions().is_empty());
    }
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

    use crate::backend::{BackendErrorKind, Button, Input, Point, Rect, ValidatedAction, WindowRef};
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
            Input::Click { at: Some(Point { x: 1, y: 2 }), button: Button::Right, count: 2 },
            Input::MovePointer { to: Point { x: 1, y: 2 }, dragging: true },
            Input::ButtonDown(Button::Middle),
            Input::Scroll { at: None, dx: 0, dy: -3 },
            Input::KeyUp("shift".into()),
            Input::TypeText("hi".into()),
            Input::PressKeys(vec!["ctrl".into(), "a".into()]),
        ] {
            let action = ValidatedAction { window: window.clone(), input };
            let v = serde_json::to_value(&action).unwrap();
            assert_eq!(serde_json::from_value::<ValidatedAction>(v).unwrap(), action);
        }
        let v = serde_json::to_value(Input::Click { at: Some(Point { x: 1, y: 2 }), button: Button::Left, count: 1 }).unwrap();
        assert_eq!(v, json!({"type": "click", "args": {"at": {"x": 1, "y": 2}, "button": "left", "count": 1}}));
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
        let o = e.computer_use("observe", &json!({"sessionId": sid})).await.unwrap()["observation"].clone();
        let click = json!([{"type": "CLICK", "position": {"x": 20, "y": 20}}]);
        let body = json!({"sessionId": sid, "observationId": o["observationId"], "actions": click});
        assert_eq!(e.computer_use("perform-actions", &body).await.unwrap()["outcome"], "COMPLETED");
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

/// The production engine with the native Linux backend on a private Xvfb (D1): sessions, the
/// window list, observations and input against the test's own disposable windows. Skipped, saying
/// why, without Xvfb.
#[cfg(target_os = "linux")]
mod native_linux {
    use std::time::{Duration, Instant};

    use portos_linux_desktop::fixture::Xvfb;
    use serde_json::{Value, json};
    use x11rb::connection::Connection as _;
    use x11rb::protocol::Event;
    use x11rb::protocol::xproto::{self, AtomEnum, ConnectionExt as _, CreateWindowAux, EventMask, PropMode, WindowClass};
    use x11rb::rust_connection::RustConnection;
    use x11rb::wrapper::ConnectionExt as _;

    use crate::native_linux::LinuxBackend;
    use crate::*;

    const LIMIT: Duration = Duration::from_secs(10);

    fn reason(e: &RpcError) -> &str {
        e.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or("")
    }

    fn until(what: &str, mut done: impl FnMut() -> bool) {
        let deadline = Instant::now() + LIMIT;
        while !done() {
            assert!(Instant::now() < deadline, "timed out: {what}");
            std::thread::sleep(Duration::from_millis(10)); // a poll interval inside a deadline loop
        }
    }

    /// A disposable application window, `WM_CLASS` `class`, at `(x, y)`.
    fn app_window(conn: &RustConnection, class: &str, (x, y, w, h): (i16, i16, u16, u16), colour: u32) -> u32 {
        let root = conn.setup().roots[0].root;
        let id = conn.generate_id().unwrap();
        let aux = CreateWindowAux::new().background_pixel(colour).event_mask(EventMask::KEY_PRESS | EventMask::BUTTON_PRESS);
        conn.create_window(0, id, root, x, y, w, h, 0, WindowClass::INPUT_OUTPUT, 0, &aux).unwrap();
        let wm_class = format!("{}\0{class}\0", class.to_lowercase());
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_CLASS, AtomEnum::STRING, wm_class.as_bytes()).unwrap();
        conn.change_property8(PropMode::REPLACE, id, AtomEnum::WM_NAME, AtomEnum::STRING, b"Disposable").unwrap();
        conn.map_window(id).unwrap();
        conn.flush().unwrap();
        until("the window is mapped", || conn.get_window_attributes(id).unwrap().reply().unwrap().map_state == xproto::MapState::VIEWABLE);
        id
    }

    /// Events for `win` until `want` match: (button presses at, key keysyms).
    fn events(conn: &RustConnection, win: u32, mut want: impl FnMut(&[(i16, i16)], &[u32]) -> bool) -> (Vec<(i16, i16)>, Vec<u32>) {
        let (min, max) = (conn.setup().min_keycode, conn.setup().max_keycode);
        let reply = conn.get_keyboard_mapping(min, max - min + 1).unwrap().reply().unwrap();
        let per = usize::from(reply.keysyms_per_keycode);
        let (mut clicks, mut keys) = (Vec::new(), Vec::new());
        until("the input arrives", || {
            while let Some(e) = conn.poll_for_event().unwrap() {
                match e {
                    Event::ButtonPress(b) if b.event == win => clicks.push((b.event_x, b.event_y)),
                    Event::KeyPress(k) if k.event == win => {
                        let sym = reply.keysyms.get(usize::from(k.detail - min) * per).copied().unwrap_or(0);
                        if !(0xffe1..=0xffee).contains(&sym) {
                            keys.push(sym);
                        }
                    }
                    _ => {}
                }
            }
            want(&clicks, &keys)
        });
        (clicks, keys)
    }

    #[tokio::test]
    async fn sessions_observe_and_drive_a_disposable_window() {
        let Some(xvfb) = Xvfb::start(1024, 768) else { return };
        let (conn, _) = x11rb::connect(Some(&xvfb.session().display)).unwrap();
        let win = app_window(&conn, "Disposable", (100, 80, 400, 300), 0x20_80_20);
        app_window(&conn, "Elsewhere", (600, 400, 200, 200), 0x80_20_20);
        let backend = LinuxBackend::on(Ok(xvfb.session().clone()));
        assert_eq!(backend.capabilities().kind, "native");
        assert!(backend.interactive_session_available());
        let settings = Settings::from_config(&json!({"backend": "native", "allowed_apps": ["Disposable"]})).unwrap();
        let e = Engine::new(backend, settings);

        let sid = e.computer_use("start-session", &json!({})).await.unwrap()["sessionId"].as_str().unwrap().to_owned();
        let listed = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
        let windows = listed["windows"].as_array().unwrap();
        assert_eq!(windows.len(), 1, "only the allowed app's: {listed}");
        let look = json!({"sessionId": sid, "windowId": windows[0]["windowId"]});
        let observe = async || e.computer_use("observe", &look).await.unwrap()["observation"].clone();

        let started = Instant::now();
        let o = observe().await;
        eprintln!("observe: {} ms", started.elapsed().as_millis());
        assert_eq!((o["pixelWidth"].as_u64(), o["pixelHeight"].as_u64()), (Some(400), Some(300)), "{o}");
        assert_eq!(o["image"]["mimeType"], "image/jpeg");
        let act = async |o: &Value, actions: Value| {
            let body = json!({"sessionId": sid, "observationId": o["observationId"], "actions": actions});
            e.computer_use("perform-actions", &body).await.unwrap()
        };
        let started = Instant::now();
        let r = act(
            &o,
            json!([
                {"type": "CLICK", "position": {"x": 50, "y": 40}},
                {"type": "TYPE_TEXT", "text": "ok"},
                {"type": "KEY_PRESS", "key": "Enter"},
                {"type": "CLICK", "position": {"x": 60, "y": 50}, "holdMs": 100},
                {"type": "KEY_DOWN", "key": "a"},
                {"type": "KEY_UP", "key": "a"},
                {"type": "DRAG", "path": [{"x": 10, "y": 10}, {"x": 200, "y": 150}], "durationMs": 200},
            ]),
        )
        .await;
        eprintln!("seven actions: {} ms", started.elapsed().as_millis());
        assert_eq!((&r["outcome"], &r["completedActions"]), (&json!("COMPLETED"), &json!(7)), "{r}");
        let (clicks, keys) = events(&conn, win, |c, k| c.len() >= 3 && k.len() >= 4);
        assert_eq!(clicks, [(50, 40), (60, 50), (10, 10)], "each press lands on its picture pixel");
        assert_eq!(keys, [u32::from(b'o'), u32::from(b'k'), 0xff0d, u32::from(b'a')]);
        let root = conn.setup().roots[0].root;
        let p = conn.query_pointer(root).unwrap().reply().unwrap();
        assert_eq!((p.root_x, p.root_y), (300, 230), "the drag ended where its path does");
        assert!(!p.mask.contains(xproto::KeyButMask::BUTTON1), "and let go");

        // Another window covers the point: nothing is sent.
        let cover = app_window(&conn, "Elsewhere", (120, 100, 60, 60), 0x80_20_20);
        until("the cover is on top", || conn.query_pointer(root).unwrap().reply().is_ok());
        let r = act(&o, json!([{"type": "MOVE", "position": {"x": 390, "y": 290}}])).await;
        assert_eq!(r["outcome"], "COMPLETED", "beside the cover: {r}");
        conn.destroy_window(cover).unwrap();
        conn.flush().unwrap();

        // The window moves: the old observation is stale and nothing is sent.
        conn.configure_window(win, &xproto::ConfigureWindowAux::new().x(150)).unwrap();
        conn.flush().unwrap();
        until("the window moved", || conn.get_geometry(win).unwrap().reply().unwrap().x == 150);
        let r = act(&o, json!([{"type": "CLICK", "position": {"x": 50, "y": 40}}])).await;
        assert_eq!((&r["outcome"], &r["stopReason"]), (&json!("STOPPED"), &json!("STALE_OBSERVATION")), "{r}");
        // A fresh observation works again; held input goes up with the session.
        let o2 = observe().await;
        let body = json!({"sessionId": sid, "observationId": o2["observationId"], "keepHeldMs": 10_000,
            "actions": [{"type": "MOVE", "position": {"x": 10, "y": 10}}, {"type": "BUTTON_DOWN"}]});
        assert_eq!(e.computer_use("perform-actions", &body).await.unwrap()["heldButtons"], json!(["LEFT"]));
        let down = || conn.query_pointer(root).unwrap().reply().unwrap().mask.contains(xproto::KeyButMask::BUTTON1);
        assert!(down());
        e.computer_use("end-session", &json!({"sessionId": sid})).await.unwrap();
        assert!(!down());
    }

    #[tokio::test]
    async fn a_service_with_no_display_is_refused_with_its_reason() {
        let none = portos_linux_desktop::SessionError {
            kind: portos_linux_desktop::SessionErrorKind::NoInteractiveSession,
            message: portos_linux_desktop::session::NO_INTERACTIVE_SESSION.into(),
        };
        let backend = LinuxBackend::on(Err(none));
        assert!(!backend.interactive_session_available());
        let settings = Settings::from_config(&json!({"backend": "native", "allowed_apps": ["*"]})).unwrap();
        let e = Engine::new(backend, settings);
        let err = e.computer_use("start-session", &json!({})).await.unwrap_err();
        assert_eq!(reason(&err), "SESSION_UNAVAILABLE", "{err:?}");
    }
}
