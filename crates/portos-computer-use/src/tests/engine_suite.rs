// The engine policy suite (contract §5). `include!`d by `tests.rs` once per
// backend transport; the including module defines `TestBackend` and
// `backend()`.

async fn engine(cfg: Value) -> (Engine<TestBackend>, FakeBackend) {
    let fake = FakeBackend::default();
    (Engine::new(backend(fake.clone()).await, Settings::from_config(&cfg).unwrap()), fake)
}

fn allowed() -> Value {
    json!({"backend": "fake", "allowed_apps": [FIXTURE_APP]})
}

fn reason(e: &RpcError) -> &str {
    e.data.as_ref().and_then(|d| d["reason"].as_str()).unwrap_or("")
}

async fn session(e: &Engine<TestBackend>) -> String {
    e.computer_use("start-session", &json!({})).await.unwrap()["sessionId"].as_str().unwrap().to_owned()
}

fn target() -> Value {
    json!({"appId": FIXTURE_APP, "windowId": "win-1"})
}

async fn observe(e: &Engine<TestBackend>, sid: &str) -> Value {
    e.computer_use("observe", &json!({"sessionId": sid, "target": target()})).await.unwrap()
}

#[tokio::test]
async fn star_allows_any_app() {
    for apps in [json!(["*"]), json!(["other", "*"])] {
        let (e, _) = engine(json!({"backend": "fake", "allowed_apps": apps})).await;
        let sid = session(&e).await;
        let listed = e.computer_use("list-applications", &json!({"sessionId": sid})).await.unwrap();
        assert_ne!(listed["applications"].as_array().unwrap().len(), 0);
        observe(&e, &sid).await;
        e.computer_use("start-session", &json!({"allowedApps": [OTHER_APP]})).await.unwrap();
    }
    let (e, _) = engine(json!({"backend": "fake", "allowed_apps": []})).await;
    let err = e.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(reason(&err), "CONSENT_REQUIRED");
}

#[tokio::test]
async fn observe_click_observe_loop() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let apps = e.computer_use("list-applications", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(apps["applications"].as_array().unwrap().len(), 1, "only allowed apps are listed");

    let o1 = observe(&e, &sid).await;
    assert_eq!(o1["geometry"]["pixelWidth"], 160);
    assert_eq!(o1["image"]["mimeType"], "image/png");
    let button = o1["elements"].as_array().unwrap().iter().find(|el| el["name"] == "Increment").unwrap()["elementId"].clone();

    // Semantic press, then a coordinate click on the same button.
    let r = e
        .computer_use("click", &json!({"sessionId": sid, "observationId": o1["observationId"], "target": target(), "elementId": button}))
        .await
        .unwrap();
    assert_eq!(r["status"], "executed");
    let pos = json!({"x": 20, "y": 20});
    e.computer_use("click", &json!({"sessionId": sid, "observationId": o1["observationId"], "target": target(), "position": pos}))
        .await
        .unwrap();
    assert_eq!(fake.with_state(|s| s.counter), 2);

    // Type into the field.
    let field = json!({"x": 20, "y": 60});
    e.computer_use("click", &json!({"sessionId": sid, "observationId": o1["observationId"], "target": target(), "position": field}))
        .await
        .unwrap();
    e.computer_use("type-text", &json!({"sessionId": sid, "observationId": o1["observationId"], "target": target(), "text": "hi!"}))
        .await
        .unwrap();
    e.computer_use(
        "press-key",
        &json!({"sessionId": sid, "observationId": o1["observationId"], "target": target(), "keys": ["Backspace"]}),
    )
    .await
    .unwrap();
    assert_eq!(fake.with_state(|s| s.text.clone()), "hi");

    // The next observation shows the new state (different image).
    let o2 = observe(&e, &sid).await;
    assert_ne!(o1["image"]["data"], o2["image"]["data"]);
    assert!(o2["elements"][1]["name"].as_str().unwrap().contains("hi"));
}

#[tokio::test]
async fn input_can_return_the_settled_window() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o1 = observe(&e, &sid).await;
    let click = |obs: &Value, observe: Value| {
        json!({"sessionId": sid, "observationId": obs["observationId"], "target": target(), "position": {"x": 20, "y": 20}, "observe": observe})
    };

    // The click and the window after it, in one message; its observation is
    // a new one that the next input can use.
    let r = e.computer_use("click", &click(&o1, json!(true))).await.unwrap();
    assert_eq!(r["status"], "executed");
    let o2 = &r["observation"];
    assert_ne!(o2["observationId"], o1["observationId"]);
    assert_ne!(o2["image"]["data"], o1["image"]["data"], "the observation is taken after the click");
    assert_eq!(o2["geometry"]["pixelWidth"], 160);
    let r = e.computer_use("click", &click(o2, json!({"include": ["image"], "settleMs": 0}))).await.unwrap();
    assert!(r["observation"]["image"]["data"].is_string());
    assert!(r["observation"].get("elements").is_none(), "include is passed on");
    assert_eq!(fake.with_state(|s| s.counter), 2);

    // A bad option is refused before any input.
    for bad in [json!("yes"), json!({"settleMs": 60_000}), json!({"responseFormat": "GIF"}), json!({"zoom": 2}), json!({"include": "image"})] {
        let err = e.computer_use("click", &click(o2, bad.clone())).await.unwrap_err();
        assert_eq!(err.code, error_codes::INVALID_PARAMS, "{bad}");
        assert_eq!(err.kind(), Some("INVALID_PARAMS"));
        assert_eq!(reason(&err), "OBSERVE_INVALID");
    }
    assert_eq!(fake.with_state(|s| s.counter), 2);

    // An observation that fails after the input does not hide that it ran.
    let o3 = observe(&e, &sid).await;
    let typed = json!({"sessionId": sid, "observationId": o3["observationId"], "target": target(), "text": "x",
        "observe": {"responseFormat": "URL"}});
    let r = e.computer_use("type-text", &typed).await.unwrap();
    assert_eq!(r["status"], "executed");
    assert!(r.get("observation").is_none());
    assert_eq!(r["observationError"]["data"]["reason"], "UNSUPPORTED_OPERATION");
}

#[tokio::test]
async fn an_input_without_a_target_acts_on_its_observations_window() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    assert!(sid.len() <= 8, "short, for agents to write");
    let o1 = observe(&e, &sid).await;
    assert!(o1["observationId"].as_str().is_some_and(|o| o.len() <= 8), "{}", o1["observationId"]);
    let r = e
        .computer_use("click", &json!({"sessionId": sid, "observationId": o1["observationId"], "position": {"x": 20, "y": 20}, "observe": true}))
        .await
        .unwrap();
    assert_eq!(r["status"], "executed");
    assert_eq!(r["observation"]["target"], target());
    assert_eq!(fake.with_state(|s| s.counter), 1);
    // Without a target, an unknown observation is still stale, and nothing runs.
    let err = e.computer_use("click", &json!({"sessionId": sid, "observationId": "o99", "position": {"x": 1, "y": 1}})).await.unwrap_err();
    assert_eq!(err.data.as_ref().and_then(|d| d.get("reason")).and_then(Value::as_str), Some("STALE_OBSERVATION"), "{err:?}");
    assert_eq!(fake.with_state(|s| s.counter), 1);
}

#[tokio::test]
async fn focusing_an_application_can_return_its_window() {
    let (e, _fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let app = target()["appId"].clone();
    let r = e.computer_use("focus-window", &json!({"sessionId": sid, "target": {"appId": app}, "observe": true})).await.unwrap();
    assert_eq!(r["status"], "executed");
    assert_eq!(r["target"], target(), "the application's window");
    let o = &r["observation"];
    assert_eq!(o["target"], target());
    // Its observation is one an input can use.
    let click = json!({"sessionId": sid, "observationId": o["observationId"], "position": {"x": 5, "y": 5}});
    assert_eq!(e.computer_use("click", &click).await.unwrap()["status"], "executed");
    let r = e.computer_use("focus-window", &json!({"sessionId": sid, "target": target()})).await.unwrap();
    assert!(r.get("observation").is_none());
}

#[tokio::test]
async fn the_window_in_front_can_be_listed_and_observed_without_naming_it() {
    let (e, _fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let r = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(r["windows"][0]["windowId"], target()["windowId"], "{r}");
    let o = e.computer_use("observe", &json!({"sessionId": sid, "include": ["image"]})).await.unwrap();
    assert_eq!(o["target"], target());
    assert!(o["image"]["data"].is_string());
    let click = json!({"sessionId": sid, "observationId": o["observationId"], "position": {"x": 5, "y": 5}});
    assert_eq!(e.computer_use("click", &click).await.unwrap()["status"], "executed");

    // Windows of applications the session does not allow are neither listed nor observed.
    let (e, _fake) = engine(json!({"backend": "fake", "allowed_apps": ["other.exe"]})).await;
    let sid = session(&e).await;
    let r = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(r["windows"], json!([]));
    let err = e.computer_use("observe", &json!({"sessionId": sid})).await.unwrap_err();
    assert_eq!(reason(&err), "STALE_OBSERVATION", "{err:?}");
}

#[tokio::test]
async fn stale_observations_are_rejected_and_nothing_is_applied() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    fake.move_window();
    let err = e
        .computer_use(
            "click",
            &json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "position": {"x": 20, "y": 20}}),
        )
        .await
        .unwrap_err();
    assert_eq!(reason(&err), "STALE_OBSERVATION");
    assert_eq!(fake.with_state(|s| s.counter), 0);
    let err = e
        .computer_use("click", &json!({"sessionId": sid, "observationId": "obs-nope", "target": target(), "position": {"x": 1, "y": 1}}))
        .await
        .unwrap_err();
    assert_eq!(reason(&err), "STALE_OBSERVATION");
    // A fresh observation works again.
    let o = observe(&e, &sid).await;
    e.computer_use(
        "click",
        &json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "position": {"x": 20, "y": 20}}),
    )
    .await
    .unwrap();
    assert_eq!(fake.with_state(|s| s.counter), 1);
}

#[tokio::test]
async fn targets_outside_the_allowlist_are_denied() {
    let (e, _) = engine(allowed()).await;
    let sid = session(&e).await;
    let other = json!({"appId": OTHER_APP, "windowId": "win-2"});
    let err = e.computer_use("observe", &json!({"sessionId": sid, "target": other})).await.unwrap_err();
    assert_eq!(reason(&err), "TARGET_NOT_ALLOWED");
    let err = e.computer_use("start-session", &json!({"allowedApps": [OTHER_APP]})).await.unwrap_err();
    assert_eq!(reason(&err), "TARGET_NOT_ALLOWED");
    let (none, _) = engine(json!({"backend": "fake"})).await;
    let err = none.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(reason(&err), "CONSENT_REQUIRED");
}

#[tokio::test]
async fn bad_input_is_rejected_before_reaching_the_backend() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let base = |extra: Value| {
        let mut v = json!({"sessionId": sid, "observationId": o["observationId"], "target": target()});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        v
    };
    for (name, extra) in [
        ("click", json!({"position": {"x": 500, "y": 5}})),
        ("click", json!({"position": {"x": 5, "y": 5, "space": "screen"}})),
        ("click", json!({"position": {"x": 5, "y": 5}, "clickCount": 9})),
        ("click", json!({})),
        ("type-text", json!({"text": ""})),
        ("press-key", json!({"keys": []})),
        ("press-key", json!({"keys": ["rm -rf"]})),
        ("move-pointer", json!({"position": {"x": 5, "y": 500}})),
        ("move-pointer", json!({})),
        ("drag", json!({"path": [{"x": 5, "y": 5}]})),
        ("drag", json!({"path": [{"x": 5, "y": 5}, {"x": 500, "y": 5}]})),
        ("drag", json!({"path": [{"x": 5, "y": 5}, {"x": 6, "y": 5}], "button": "fourth"})),
        ("scroll", json!({"position": {"x": 5, "y": 5}})),
        ("scroll", json!({"position": {"x": 5, "y": 5}, "deltaY": 1000})),
        ("scroll", json!({"position": {"x": 5, "y": 5}, "deltaY": 1.5})),
        ("perform-element-action", json!({"elementId": "e0-increment", "action": "delete"})),
        ("perform-element-action", json!({"elementId": "e0-name", "action": "set-value"})),
        ("set-element-value", json!({"elementId": "e0-increment", "value": "x"})),
        ("set-element-value", json!({"elementId": "e0-name"})),
        ("launch-application", json!({})),
        ("wait", json!({"durationMs": 0})),
        ("wait", json!({"durationMs": 60_000})),
    ] {
        let err = e.computer_use(name, &base(extra.clone())).await.unwrap_err();
        assert_eq!(err.code, error_codes::INVALID_PARAMS, "{name} {extra}");
    }
    assert!(fake.with_state(|s| s.effects.is_empty()));
}

#[tokio::test]
async fn sessions_end_expire_and_are_bounded() {
    let (e, fake) = engine(json!({"backend": "fake", "allowed_apps": [FIXTURE_APP], "session_ttl_seconds": 1})).await;
    let sid = session(&e).await;
    e.computer_use("end-session", &json!({"sessionId": sid})).await.unwrap();
    assert!(fake.with_state(|s| s.effects.contains(&"release".to_owned())));
    let err = e.computer_use("observe", &json!({"sessionId": sid, "target": target()})).await.unwrap_err();
    assert_eq!(reason(&err), "SESSION_EXPIRED");

    let sid = session(&e).await;
    tokio::time::sleep(Duration::from_millis(1100)).await;
    let err = e.computer_use("observe", &json!({"sessionId": sid, "target": target()})).await.unwrap_err();
    assert_eq!(reason(&err), "SESSION_EXPIRED");

    for _ in 0..MAX_SESSIONS {
        session(&e).await;
    }
    let err = e.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(err.code, error_codes::OVERLOADED);
}

#[tokio::test]
async fn display_snapshot_is_off_by_default_and_base64_only() {
    let (e, _) = engine(allowed()).await;
    assert_eq!(reason(&e.get_snapshot(&json!({})).await.unwrap_err()), "PERMISSION_DENIED");
    let (e, _) = engine(json!({"backend": "fake", "allow_display_capture": true})).await;
    let r = e.get_snapshot(&json!({"responseFormat": "BASE64"})).await.unwrap();
    assert!(r["image"]["data"].as_str().unwrap().starts_with("iVBORw0KGgo"), "PNG in base64");
    assert!(r["timeOfSample"].as_str().unwrap().ends_with('Z'));
    let err = e.get_snapshot(&json!({"responseFormat": "URL"})).await.unwrap_err();
    assert_eq!(err.code, error_codes::UNSUPPORTED);
}

/// C03: inline media stays below the plugin protocol's frame, with a typed
/// error past the ceiling; inline data and a URL are never both set; an
/// unknown format is bad input.
#[tokio::test]
async fn c03_inline_media_is_bounded_and_the_format_is_checked() {
    let (e, _) = engine(allowed()).await;
    let fits = vec![0u8; MAX_INLINE_MEDIA / 4 * 3]; // exactly MAX_INLINE_MEDIA in base64
    let image = e.media(&fits, None).await.unwrap();
    assert_eq!((image["byteLength"].as_u64(), image["data"].as_str().map(str::len)), (Some(fits.len() as u64), Some(MAX_INLINE_MEDIA)));
    assert!(image.get("url").is_none(), "inline data and a URL are exclusive");

    let err = e.media(&vec![0u8; fits.len() + 3], Some("BASE64")).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::UNSUPPORTED, "MEDIA_TOO_LARGE"), "{err:?}");
    let err = e.media(&fits, Some("PNG")).await.unwrap_err();
    assert_eq!(err.code, error_codes::INVALID_PARAMS, "{err:?}");
}

#[tokio::test]
async fn attributes_reflect_backend_and_sessions() {
    let (e, _) = engine(allowed()).await;
    let a = e.attributes();
    assert_eq!(a["session-state"], "idle");
    assert_eq!(a["backend"], "fake");
    assert!(a["supported-operations"].as_array().unwrap().iter().any(|o| o == "observe"));
}

fn element_id(o: &Value, name_prefix: &str) -> Value {
    o["elements"].as_array().unwrap().iter().find(|el| el["name"].as_str().unwrap().starts_with(name_prefix)).unwrap()["elementId"].clone()
}

/// C05: every baseline operation reaches the backend as the right input.
#[tokio::test]
async fn c05_every_baseline_operation_reaches_the_backend() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let act = |name: &'static str, extra: Value| {
        let mut v = json!({"sessionId": sid, "observationId": o["observationId"], "target": target()});
        v.as_object_mut().unwrap().extend(extra.as_object().unwrap().clone());
        let e = &e;
        async move {
            let r = e.computer_use(name, &v).await.unwrap_or_else(|err| panic!("{name}: {err:?}"));
            assert_eq!(r["status"], "executed", "{name}");
        }
    };

    act("move-pointer", json!({"position": {"x": 100, "y": 90}})).await;
    assert_eq!(fake.with_state(|s| s.pointer), Some((100, 90)));
    act("click", json!({"position": {"x": 20, "y": 20}, "clickCount": 2})).await;
    act("click", json!({"position": {"x": 20, "y": 20}, "button": "right"})).await;
    assert_eq!(fake.with_state(|s| s.counter), 3, "a double click counts twice");
    act("drag", json!({"path": [{"x": 5, "y": 5}, {"x": 50, "y": 20}, {"x": 150, "y": 90}], "button": "left"})).await;
    assert_eq!(fake.with_state(|s| s.pointer), Some((150, 90)));
    act("scroll", json!({"position": {"x": 80, "y": 50}, "deltaY": 3})).await;
    act("scroll", json!({"position": {"x": 80, "y": 50}, "deltaX": -2, "deltaY": -1})).await;
    assert_eq!(fake.with_state(|s| s.scrolled), (-2, 2));
    act("perform-element-action", json!({"elementId": element_id(&o, "Increment"), "action": "press"})).await;
    assert_eq!(fake.with_state(|s| s.counter), 4);
    act("set-element-value", json!({"elementId": element_id(&o, "Name"), "value": "draft"})).await;
    act("perform-element-action", json!({"elementId": element_id(&o, "Name"), "action": "focus"})).await;
    act("press-key", json!({"keys": ["Backspace"]})).await;
    act("type-text", json!({"text": " ✓ héllo"})).await;
    assert_eq!(fake.with_state(|s| s.text.clone()), "draf ✓ héllo");

    let r = e.computer_use("wait", &json!({"sessionId": sid, "durationMs": 20})).await.unwrap();
    assert_eq!(r["waitedMs"], 20);
    let effects = fake.with_state(|s| s.effects.clone());
    for kind in ["MovePointer", "Click", "Drag", "Scroll", "ElementAction", "SetElementValue", "PressKeys", "TypeText"] {
        assert!(effects.iter().any(|f| f.starts_with(kind)), "{kind} never reached the backend: {effects:?}");
    }
    let ops = e.attributes()["supported-operations"].clone();
    assert_eq!(ops.as_array().unwrap().len(), OPERATIONS.len(), "{ops}");
}

/// C05: an operation the backend does not support is a typed error, is not
/// advertised, and never reaches the backend.
#[tokio::test]
async fn c05_an_unsupported_operation_is_a_typed_error() {
    let fake = FakeBackend::default();
    fake.with_state(|s| s.unsupported = vec!["drag".into()]);
    let e = Engine::new(backend(fake.clone()).await, Settings::from_config(&allowed()).unwrap());
    assert!(!e.attributes()["supported-operations"].as_array().unwrap().iter().any(|o| o == "drag"));
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let path = json!([{"x": 5, "y": 5}, {"x": 6, "y": 6}]);
    let body = json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "path": path});
    let err = e.computer_use("drag", &body).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION"));
    assert!(fake.with_state(|s| s.effects.is_empty()));
}

/// `wait` is bounded and does not hold the session: other operations run
/// meanwhile, and a session ended during the wait is reported.
#[tokio::test]
async fn wait_does_not_hold_the_session() {
    let (e, _) = engine(allowed()).await;
    let sid = session(&e).await;
    let (long, short) = (json!({"sessionId": sid, "durationMs": 10_000}), json!({"sessionId": sid, "durationMs": 50}));
    let (look, end) = (json!({"sessionId": sid, "target": target()}), json!({"sessionId": sid}));
    // The wait is polled first, so it holds the session if it ever would.
    tokio::select! {
        biased;
        _ = e.computer_use("wait", &long) => panic!("a 10 s wait finished first"),
        r = tokio::time::timeout(Duration::from_secs(5), e.computer_use("observe", &look)) => {
            r.expect("observe waited for the wait").unwrap();
        }
    }
    let (waited, ended) = tokio::join!(e.computer_use("wait", &short), async {
        tokio::task::yield_now().await;
        e.computer_use("end-session", &end).await
    });
    ended.unwrap();
    assert_eq!(reason(&waited.unwrap_err()), "SESSION_EXPIRED");
}

/// C08 (local half): one writer per desktop. Input from two sessions at
/// once is injected one at a time, and every input is applied.
#[tokio::test]
async fn c08_two_sessions_never_inject_at_once() {
    let (e, fake) = engine(allowed()).await;
    fake.with_state(|s| s.act_delay_ms = 30);
    let (a, b) = (session(&e).await, session(&e).await);
    let (oa, ob) = (observe(&e, &a).await, observe(&e, &b).await);
    let clicks = |sid: String, o: Value| {
        let e = &e;
        async move {
            for _ in 0..3 {
                let body = json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "position": {"x": 20, "y": 20}});
                e.computer_use("click", &body).await.unwrap();
            }
        }
    };
    tokio::join!(clicks(a, oa), clicks(b, ob));
    assert_eq!(fake.with_state(|s| (s.counter, s.most_injecting)), (6, 1));
}

/// C06: launch and focus only approved targets, by identity, never by path.
#[tokio::test]
async fn c06_launch_and_focus_only_approved_targets() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let r = e.computer_use("launch-application", &json!({"sessionId": sid, "appId": FIXTURE_APP})).await.unwrap();
    assert_eq!(r["status"], "executed");
    let r = e.computer_use("focus-window", &json!({"sessionId": sid, "target": target()})).await.unwrap();
    assert_eq!(r["status"], "executed");
    assert_eq!(fake.with_state(|s| s.effects.clone()), [format!("Launch({FIXTURE_APP})"), "Focus(win-1)".to_owned()]);

    for app in [OTHER_APP, "/bin/sh", r"C:\Windows\System32\cmd.exe"] {
        let err = e.computer_use("launch-application", &json!({"sessionId": sid, "appId": app})).await.unwrap_err();
        assert_eq!(reason(&err), "TARGET_NOT_ALLOWED", "{app}");
    }
    let other = json!({"sessionId": sid, "target": {"appId": OTHER_APP, "windowId": "win-2"}});
    assert_eq!(reason(&e.computer_use("focus-window", &other).await.unwrap_err()), "TARGET_NOT_ALLOWED");
    let gone = json!({"sessionId": sid, "target": {"appId": FIXTURE_APP, "windowId": "win-9"}});
    assert_eq!(reason(&e.computer_use("focus-window", &gone).await.unwrap_err()), "STALE_OBSERVATION");
    assert_eq!(fake.with_state(|s| s.effects.len()), 2, "nothing else reached the backend");
}

/// `open`: an installed application by the name a person would use, a page
/// in the default browser, or a page in a named browser. The backend says
/// which application that is; the session decides whether it may open.
#[tokio::test]
async fn open_starts_allowed_apps_by_name_and_pages_in_browsers() {
    let (e, fake) = engine(json!({"backend": "fake", "allowed_apps": [FIXTURE_APP, BROWSER_APP]})).await;
    let sid = session(&e).await;
    for name in ["chrome", "Chrome", "chrome.exe", "Google Chrome"] {
        let r = e.computer_use("open", &json!({"sessionId": sid, "app": name})).await.unwrap();
        assert_eq!((&r["appId"], &r["name"], &r["status"]), (&json!(BROWSER_APP), &json!("Google Chrome"), &json!("executed")), "{name}");
    }
    let page = "https://www.youtube.com/";
    let r = e.computer_use("open", &json!({"sessionId": sid, "app": "chrome", "url": page})).await.unwrap();
    assert_eq!((&r["appId"], &r["url"]), (&json!(BROWSER_APP), &json!(page)));
    // No app: the default browser, which must be allowed too.
    let r = e.computer_use("open", &json!({"sessionId": sid, "url": "http://example.test/a?b=c#d"})).await.unwrap();
    assert_eq!(r["appId"], BROWSER_APP);
    e.computer_use("open", &json!({"sessionId": sid, "app": "fixture-app"})).await.unwrap();
    let effects = fake.with_state(|s| s.effects.clone());
    assert_eq!(effects.len(), 7, "{effects:?}");
    assert_eq!(effects[4], format!("Open({BROWSER_APP}, Some({page:?}))"));
    assert_eq!(effects[5], format!("Open({BROWSER_APP}, Some(\"http://example.test/a?b=c#d\"))"));
    assert_eq!(effects[6], format!("Open({FIXTURE_APP}, None)"));
}

#[tokio::test]
async fn open_refuses_unknown_and_unallowed_apps_and_anything_but_a_name_or_web_page() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    // Chrome is installed but not allowed, with or without a page, and so is
    // the default browser (it is Chrome).
    for body in [json!({"app": "chrome"}), json!({"app": "Google Chrome", "url": "https://example.test/"}), json!({"url": "https://example.test/"})]
    {
        let mut body = body;
        body["sessionId"] = json!(sid);
        let err = e.computer_use("open", &body).await.unwrap_err();
        assert_eq!((err.code, reason(&err)), (error_codes::DENIED, "TARGET_NOT_ALLOWED"), "{body}");
        assert!(err.message.contains("chrome.exe") && err.message.contains("allowed_apps"), "{}", err.message);
    }
    // Allowed or not, an application that is not installed is named as such.
    let err = e.computer_use("open", &json!({"sessionId": sid, "app": "no-such-app"})).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::NOT_FOUND, "UNKNOWN_APPLICATION"));
    // Never a path, a command line or another kind of link.
    for extra in [
        json!({}),
        json!({"app": ""}),
        json!({"app": 7}),
        json!({"app": r"C:\Windows\System32\cmd.exe"}),
        json!({"app": "/bin/sh"}),
        json!({"app": "cmd.exe /c calc"}),
        json!({"app": "chrome & calc"}),
        json!({"app": "--remote-debugging-port=9222"}),
        json!({"app": "x".repeat(65)}),
        json!({"url": "file:///C:/Windows/System32/cmd.exe"}),
        json!({"url": "javascript:alert(1)"}),
        json!({"url": "ms-settings:privacy"}),
        json!({"url": "https://"}),
        json!({"url": "https://example.test/a b"}),
        json!({"url": "https://example.test/\" --incognito"}),
        json!({"url": "www.youtube.com"}),
        json!({"app": "chrome", "url": format!("https://example.test/{}", "a".repeat(2048))}),
    ] {
        let mut body = extra.clone();
        body["sessionId"] = json!(sid);
        let err = e.computer_use("open", &body).await.unwrap_err();
        assert_eq!(err.code, error_codes::INVALID_PARAMS, "{extra}");
    }
    let err = e.computer_use("open", &json!({"app": "fixture-app"})).await.unwrap_err();
    assert_eq!(err.code, error_codes::INVALID_PARAMS, "a session is required");
    assert!(fake.with_state(|s| s.effects.is_empty()), "nothing reached the backend");
}

/// Sessions nobody ended expire and stop counting against the limit, so a
/// client that forgets `end-session` is not locked out.
#[tokio::test]
async fn expired_sessions_do_not_block_new_ones() {
    let (e, _) = engine(json!({"backend": "fake", "allowed_apps": [FIXTURE_APP], "session_ttl_seconds": 1})).await;
    for _ in 0..MAX_SESSIONS {
        session(&e).await;
    }
    assert_eq!(e.computer_use("start-session", &json!({})).await.unwrap_err().code, error_codes::OVERLOADED);
    tokio::time::sleep(Duration::from_millis(1100)).await;
    session(&e).await;
}

/// `display_grant` is off by default, and turning it on changes nothing for
/// app-allowlist sessions: the same apps, the same refusals, the same input.
#[tokio::test]
async fn the_display_grant_leaves_app_allowlist_sessions_unchanged() {
    assert!(!Settings::from_config(&allowed()).unwrap().display_grant.is_on());
    let (plain, _) = engine(allowed()).await;
    for grant in ["off", "primary", "monitor:\\\\.\\DISPLAY2"] {
        let mut cfg = allowed();
        cfg["display_grant"] = json!(grant);
        let (e, fake) = engine(cfg).await;
        assert_eq!(e.attributes(), plain.attributes(), "{grant}");
        let sid = session(&e).await;
        let apps = e.computer_use("list-applications", &json!({"sessionId": sid})).await.unwrap();
        assert_eq!(apps["applications"].as_array().unwrap().len(), 1, "{grant}");
        let o = observe(&e, &sid).await;
        let click = json!({"sessionId": sid, "observationId": o["observationId"], "target": target(), "position": {"x": 20, "y": 20}});
        assert_eq!(e.computer_use("click", &click).await.unwrap()["status"], "executed");
        assert_eq!(fake.with_state(|s| s.counter), 1, "{grant}");
        let other = json!({"sessionId": sid, "target": {"appId": OTHER_APP, "windowId": "win-2"}});
        assert_eq!(reason(&e.computer_use("observe", &other).await.unwrap_err()), "TARGET_NOT_ALLOWED", "{grant}");
    }
    let err = Settings::from_config(&json!({"backend": "fake", "display_grant": "DISPLAY2"})).unwrap_err();
    assert_eq!(reason(&err), "DISPLAY_INVALID");
}
