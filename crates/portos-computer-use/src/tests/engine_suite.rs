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

async fn observe(e: &Engine<TestBackend>, sid: &str) -> Value {
    let r = e.computer_use("observe", &json!({"sessionId": sid, "windowId": "win-1"})).await.unwrap();
    r["observation"].clone()
}

fn list(sid: &str, o: &Value, actions: Value) -> Value {
    json!({"sessionId": sid, "observationId": o["observationId"], "actions": actions})
}

/// Performs a list of actions and answers with the response, whatever its outcome.
async fn act(e: &Engine<TestBackend>, sid: &str, o: &Value, actions: Value) -> Value {
    e.computer_use("perform-actions", &list(sid, o, actions)).await.unwrap()
}

fn at(x: u32, y: u32) -> Value {
    json!({"x": x, "y": y})
}

/// A click on the fixture's counter button.
fn click() -> Value {
    json!({"type": "CLICK", "position": at(20, 20)})
}

fn done(r: &Value) -> (&str, u64, &str) {
    (r["outcome"].as_str().unwrap(), r["completedActions"].as_u64().unwrap(), r["stopReason"].as_str().unwrap_or(""))
}

/// Waits until the fake is in some state.
async fn until(what: &str, fake: &FakeBackend, mut check: impl FnMut(&mut crate::fake::FakeState) -> bool) {
    let deadline = Instant::now() + Duration::from_secs(10);
    while !fake.with_state(&mut check) {
        assert!(Instant::now() < deadline, "timed out waiting for {what}");
        tokio::time::sleep(Duration::from_millis(5)).await;
    }
}

#[tokio::test]
async fn star_allows_any_app() {
    for apps in [json!(["*"]), json!(["other", "*"])] {
        let (e, _) = engine(json!({"backend": "fake", "allowed_apps": apps})).await;
        let sid = session(&e).await;
        let listed = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
        assert_eq!(listed["windows"].as_array().unwrap().len(), 2);
        observe(&e, &sid).await;
        e.computer_use("start-session", &json!({"allowedApps": [OTHER_APP]})).await.unwrap();
    }
    let (e, _) = engine(json!({"backend": "fake", "allowed_apps": []})).await;
    let err = e.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(reason(&err), "CONSENT_REQUIRED");
}

#[tokio::test]
async fn observe_act_observe_loop() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    assert!(sid.len() <= 8, "short, for agents to write");
    let o1 = observe(&e, &sid).await;
    assert_eq!((&o1["pixelWidth"], &o1["pixelHeight"], &o1["image"]["mimeType"]), (&json!(160), &json!(100), &json!("image/png")));
    assert_eq!(o1["window"], json!({"windowId": "win-1", "appId": FIXTURE_APP, "title": "Counter"}));
    assert!(o1["observationId"].as_str().is_some_and(|o| o.len() <= 8), "{}", o1["observationId"]);

    // One list: count twice, focus the field, type and correct it.
    let r = act(
        &e,
        &sid,
        &o1,
        json!([
            {"type": "CLICK", "position": at(20, 20), "count": 2},
            {"type": "CLICK", "position": at(20, 60)},
            {"type": "TYPE_TEXT", "text": "héllo wörld!"},
            {"type": "KEY_PRESS", "key": "Backspace"},
        ]),
    )
    .await;
    assert_eq!(r, json!({"outcome": "COMPLETED", "completedActions": 4, "heldButtons": [], "heldKeys": []}));
    assert_eq!(fake.with_state(|s| (s.counter, s.text.clone())), (2, "héllo wörld".to_owned()));
    let o2 = observe(&e, &sid).await;
    assert_ne!(o1["image"]["data"], o2["image"]["data"]);
}

#[tokio::test]
async fn actions_can_return_the_settled_window() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o1 = observe(&e, &sid).await;
    let with = |o: &Value, after: Value| {
        let mut body = list(&sid, o, json!([click()]));
        body["observeAfter"] = after;
        body
    };
    let r = e.computer_use("perform-actions", &with(&o1, json!({}))).await.unwrap();
    let o2 = &r["observation"];
    assert_ne!(o2["observationId"], o1["observationId"]);
    assert_ne!(o2["image"]["data"], o1["image"]["data"], "the observation is taken after the click");
    // It is one the next actions can use.
    let r = e.computer_use("perform-actions", &with(o2, json!({"settleMs": 0}))).await.unwrap();
    assert!(r["observation"]["image"]["data"].is_string());
    assert_eq!(fake.with_state(|s| s.counter), 2);

    // A bad option is refused before any input.
    for bad in [json!("yes"), json!(true), json!({"settleMs": 60_000}), json!({"responseFormat": "BASE64"})] {
        let err = e.computer_use("perform-actions", &with(o2, bad.clone())).await.unwrap_err();
        assert_eq!((err.code, reason(&err)), (error_codes::INVALID_PARAMS, "OBSERVE_INVALID"), "{bad}");
        assert_eq!(err.kind(), Some("INVALID_PARAMS"));
    }
    let mut body = with(o2, json!({}));
    body["responseFormat"] = json!("GIF");
    assert_eq!(e.computer_use("perform-actions", &body).await.unwrap_err().code, error_codes::INVALID_PARAMS);
    assert_eq!(fake.with_state(|s| s.counter), 2);

    // A picture that cannot be had does not hide that the actions ran.
    body["responseFormat"] = json!("URL"); // no host to store it
    let r = e.computer_use("perform-actions", &body).await.unwrap();
    assert_eq!(done(&r), ("COMPLETED", 1, ""));
    assert!(r.get("observation").is_none());
}

#[tokio::test]
async fn the_window_in_front_can_be_listed_and_observed_without_naming_it() {
    let (e, _fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let r = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(r, json!({"windows": [{"windowId": "win-1", "appId": FIXTURE_APP, "appName": "Fixture App", "title": "Counter"}]}));
    let o = e.computer_use("observe", &json!({"sessionId": sid})).await.unwrap()["observation"].clone();
    assert_eq!(o["window"]["windowId"], "win-1");
    assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));

    // Windows of applications the session does not allow are neither listed nor observed.
    let (e, _fake) = engine(json!({"backend": "fake", "allowed_apps": ["other.exe"]})).await;
    let sid = session(&e).await;
    let r = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
    assert_eq!(r["windows"], json!([]));
    let err = e.computer_use("observe", &json!({"sessionId": sid})).await.unwrap_err();
    assert_eq!(reason(&err), "STALE_OBSERVATION", "{err:?}");
}

#[tokio::test]
async fn stale_observations_apply_nothing() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    // The request names something unknown: an error.
    let unknown = list(&sid, &json!({"observationId": "o99"}), json!([click()]));
    let err = e.computer_use("perform-actions", &unknown).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::CONFLICT, "STALE_OBSERVATION"));
    // The window moved since: the list starts and stops at once.
    fake.move_window();
    assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("STOPPED", 0, "STALE_OBSERVATION"));
    assert_eq!(fake.with_state(|s| s.counter), 0);
    // A fresh observation works again.
    let o = observe(&e, &sid).await;
    assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));
    assert_eq!(fake.with_state(|s| s.counter), 1);
}

/// The window moves halfway through a list: what was done stays done, and
/// nothing goes in after it.
#[tokio::test]
async fn a_window_that_moves_stops_the_rest_of_the_list() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let actions = json!([click(), {"type": "WAIT", "durationMs": 500}, click()]);
    let (r, ()) = tokio::join!(act(&e, &sid, &o, actions), async {
        until("the first click", &fake, |s| s.counter == 1).await;
        fake.move_window();
    });
    assert_eq!(done(&r), ("STOPPED", 2, "STALE_OBSERVATION"));
    assert_eq!(fake.with_state(|s| s.counter), 1);
}

#[tokio::test]
async fn a_covered_point_is_not_clicked_through() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    fake.with_state(|s| s.covered = Some(crate::backend::Rect { x: 0, y: 0, width: 80, height: 50 }));
    assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("STOPPED", 0, "STALE_OBSERVATION"));
    assert_eq!(fake.with_state(|s| s.counter), 0);
}

#[tokio::test]
async fn windows_outside_the_allowlist_are_denied() {
    let (e, _) = engine(allowed()).await;
    let sid = session(&e).await;
    let err = e.computer_use("observe", &json!({"sessionId": sid, "windowId": "win-2"})).await.unwrap_err();
    assert_eq!(reason(&err), "TARGET_NOT_ALLOWED");
    let err = e.computer_use("start-session", &json!({"allowedApps": [OTHER_APP]})).await.unwrap_err();
    assert_eq!(reason(&err), "TARGET_NOT_ALLOWED");
    let (none, _) = engine(json!({"backend": "fake"})).await;
    let err = none.computer_use("start-session", &json!({})).await.unwrap_err();
    assert_eq!(reason(&err), "CONSENT_REQUIRED");
}

#[tokio::test]
async fn one_bad_action_refuses_the_whole_list() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    for bad in [
        json!({"type": "CLICK", "position": at(500, 5)}),
        json!({"type": "CLICK", "count": 9}),
        json!({"type": "TYPE_TEXT", "text": ""}),
        json!({"type": "KEY_PRESS", "key": "rm -rf"}),
        json!({"type": "MOVE"}),
        json!({"type": "DRAG", "path": [at(5, 5)]}),
        json!({"type": "DRAG", "path": [at(5, 5), at(500, 5)]}),
        json!({"type": "SCROLL"}),
        json!({"type": "SCROLL", "deltaY": 1.5}),
        json!({"type": "WAIT", "durationMs": 60_000}),
        json!({"type": "JUMP"}),
    ] {
        let err = e.computer_use("perform-actions", &list(&sid, &o, json!([click(), bad]))).await.unwrap_err();
        assert_eq!((err.code, reason(&err)), (error_codes::INVALID_PARAMS, "ACTION_INVALID"), "{bad}");
        assert!(err.message.starts_with("actions[1]"), "{}", err.message);
    }
    let long = json!([{"type": "WAIT", "durationMs": 10_000}, {"type": "WAIT", "durationMs": 10_000}]);
    let err = e.computer_use("perform-actions", &list(&sid, &o, long)).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::INVALID_PARAMS, "BATCH_TOO_LONG"));
    let err = e.computer_use("perform-actions", &list(&sid, &o, json!([]))).await.unwrap_err();
    assert_eq!(err.code, error_codes::INVALID_PARAMS);
    assert!(fake.with_state(|s| s.effects.is_empty()));
}

#[tokio::test]
async fn sessions_end_expire_and_are_bounded() {
    let (e, fake) = engine(json!({"backend": "fake", "allowed_apps": [FIXTURE_APP], "session_ttl_seconds": 1})).await;
    let sid = session(&e).await;
    assert!(fake.with_state(|s| s.watched), "the person is watched while a session is open");
    e.computer_use("end-session", &json!({"sessionId": sid})).await.unwrap();
    let err = e.computer_use("observe", &json!({"sessionId": sid, "windowId": "win-1"})).await.unwrap_err();
    assert_eq!(reason(&err), "SESSION_EXPIRED");
    assert!(!fake.with_state(|s| s.watched), "and not after the last one");

    // One nobody ends expires on its own.
    let sid = session(&e).await;
    until("the session to expire", &fake, |s| !s.watched).await;
    let err = e.computer_use("observe", &json!({"sessionId": sid, "windowId": "win-1"})).await.unwrap_err();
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
async fn attributes_and_configuration_say_what_this_computer_does() {
    let (e, _) = engine(allowed()).await;
    let a = e.attributes();
    assert_eq!((&a["session-state"], &a["backend"], &a["readiness"]), (&json!("idle"), &json!("fake"), &json!({"value": "READY"})));
    assert_eq!(a["supported-operations"], json!(OPERATIONS));
    assert_eq!(e.messages(), None, "all of the interface's");
    let c = e.configuration();
    assert_eq!((&c["maxBatchActions"], &c["maxBatchDuration"]), (&json!(50), &json!(15_000)));
    assert_eq!(c["supportedActions"].as_array().unwrap().len(), 11);
}

/// C05: every kind of action reaches the backend as the right input.
#[tokio::test]
async fn c05_every_action_reaches_the_backend() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let r = act(
        &e,
        &sid,
        &o,
        json!([
            {"type": "MOVE", "position": at(100, 90)},
            {"type": "CLICK", "position": at(20, 20), "count": 2},
            {"type": "CLICK", "button": "RIGHT", "modifiers": ["CONTROL"]},
            {"type": "DRAG", "path": [at(5, 5), at(50, 20), at(150, 90)], "durationMs": 60},
            {"type": "SCROLL", "position": at(80, 50), "deltaX": -2, "deltaY": 3},
            {"type": "CLICK", "position": at(20, 60)},
            {"type": "KEY_PRESS", "key": "A", "count": 2},
            {"type": "KEY_DOWN", "key": "Shift"},
            {"type": "KEY_UP", "key": "Shift"},
            {"type": "BUTTON_DOWN"},
            {"type": "BUTTON_UP"},
            {"type": "TYPE_TEXT", "text": " ✓ hi"},
            {"type": "WAIT", "durationMs": 20},
        ]),
    )
    .await;
    assert_eq!(done(&r), ("COMPLETED", 13, ""));
    let (counter, scrolled, text, held) = fake.with_state(|s| (s.counter, s.scrolled, s.text.clone(), s.held.clone()));
    assert_eq!((counter, scrolled, text.as_str(), held.len()), (3, (-2, 3), " ✓ hi", 0));
    let effects = fake.with_state(|s| s.effects.clone());
    let has = |e: &str| effects.iter().any(|f| f == e);
    assert!(has("PressKeys([\"shift+a\", \"shift+a\"])"), "{effects:?}");
    let place = |e: &str| effects.iter().position(|f| f == e).unwrap_or_else(|| panic!("no {e} in {effects:?}"));
    // Modifiers go down before the click and up after it.
    let right = place("Click { at: None, button: Right, count: 1 }");
    assert!(place("KeyDown(\"control\")") < right && right < place("KeyUp(\"control\")"));
    // A drag goes there, presses, follows its path and lets go at its end.
    let start = place("MovePointer { to: Point { x: 5, y: 5 }, dragging: false }");
    let end = place("MovePointer { to: Point { x: 150, y: 90 }, dragging: true }");
    assert_eq!((effects[start + 1].as_str(), effects[end + 1].as_str()), ("ButtonDown(Left)", "ButtonUp(Left)"));
    assert!(effects[start..end].iter().any(|e| e == "MovePointer { to: Point { x: 50, y: 20 }, dragging: true }"), "{effects:?}");
}

/// A held click, a held key and a timed move take their time; what is held
/// goes up again by itself.
#[tokio::test]
async fn holds_and_timed_moves_take_their_time() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let started = Instant::now();
    let actions = json!([
        {"type": "MOVE", "position": at(0, 0)},
        {"type": "MOVE", "position": at(100, 0), "durationMs": 100},
        {"type": "CLICK", "holdMs": 100},
        {"type": "KEY_PRESS", "key": "ArrowRight", "holdMs": 100},
    ]);
    assert_eq!(done(&act(&e, &sid, &o, actions).await), ("COMPLETED", 4, ""));
    assert!(started.elapsed() >= Duration::from_millis(300), "{:?}", started.elapsed());
    let effects = fake.with_state(|s| s.effects.clone());
    let moves = effects.iter().filter(|e| e.starts_with("MovePointer")).count();
    assert!(moves > 2, "the pointer passes over what is between: {effects:?}");
    let n = effects.len();
    assert_eq!(effects[n - 4..], ["ButtonDown(Left)", "ButtonUp(Left)", "KeyDown(\"arrowright\")", "KeyUp(\"arrowright\")"]);
}

/// What a list leaves down goes up when it ends, unless it asks to keep it:
/// then the next list may go on with it, and a timer ends it.
#[tokio::test]
async fn held_input_is_let_go_unless_it_is_kept() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let down = json!([{"type": "KEY_DOWN", "key": "Shift"}, {"type": "MOVE", "position": at(5, 5)}, {"type": "BUTTON_DOWN"}]);
    let r = act(&e, &sid, &o, down.clone()).await;
    assert_eq!((&r["heldButtons"], &r["heldKeys"]), (&json!([]), &json!([])));
    assert!(fake.with_state(|s| s.held.is_empty()));

    let mut keep = list(&sid, &o, down);
    keep["keepHeldMs"] = json!(10_000);
    let r = e.computer_use("perform-actions", &keep).await.unwrap();
    assert_eq!((&r["heldButtons"], &r["heldKeys"]), (&json!(["LEFT"]), &json!(["Shift"])));
    assert_eq!(fake.with_state(|s| s.held.clone()), ["shift", "Left"]);
    // The next list goes on with it. The window may move with the pointer.
    fake.move_window();
    let rest = json!([{"type": "MOVE", "position": at(90, 90)}, {"type": "BUTTON_UP"}]);
    let r = act(&e, &sid, &o, rest).await;
    assert_eq!(done(&r), ("COMPLETED", 2, ""));
    assert!(fake.with_state(|s| s.held.is_empty()), "the key too, as this list did not ask to keep it");

    // Nobody comes back for it.
    let o = observe(&e, &sid).await;
    let mut keep = list(&sid, &o, json!([{"type": "KEY_DOWN", "key": "a"}]));
    keep["keepHeldMs"] = json!(100);
    let r = e.computer_use("perform-actions", &keep).await.unwrap();
    assert_eq!(r["heldKeys"], json!(["a"]));
    until("the key to go up", &fake, |s| s.held.is_empty()).await;

    // Another session does not inherit it, and the end of its own lets go.
    keep["keepHeldMs"] = json!(10_000);
    e.computer_use("perform-actions", &keep).await.unwrap();
    let other = session(&e).await;
    let o2 = observe(&e, &other).await;
    act(&e, &other, &o2, json!([{"type": "MOVE", "position": at(1, 1)}])).await;
    assert!(fake.with_state(|s| s.held.is_empty()));
    e.computer_use("perform-actions", &keep).await.unwrap();
    assert_eq!(fake.with_state(|s| s.held.len()), 1);
    e.computer_use("end-session", &json!({"sessionId": sid})).await.unwrap();
    assert!(fake.with_state(|s| s.held.is_empty()));
}

#[tokio::test]
async fn a_failed_release_revokes_the_session_and_can_be_cleaned_up_later() {
    let (e, fake) = engine(allowed()).await;
    let id = session(&e).await;
    let body = json!({"sessionId": id});
    let down = json!([{"type": "KEY_DOWN", "key": "Shift"}, {"type": "BUTTON_DOWN"}]);
    let mut keep = list(&id, &observe(&e, &id).await, down);
    keep["keepHeldMs"] = json!(10_000);
    assert_eq!(done(&e.computer_use("perform-actions", &keep).await.unwrap()), ("COMPLETED", 2, ""));
    fake.with_state(|s| s.release_error = Some(BackendErrorKind::Permission));
    for message in ["stop-actions", "end-session", "end-session"] {
        let error = e.computer_use(message, &body).await.unwrap_err();
        assert_eq!((error.code, error.kind(), reason(&error)), (error_codes::OUTCOME_UNKNOWN, Some("OUTCOME_UNKNOWN"), "OUTCOME_UNKNOWN"));
        assert_eq!(fake.with_state(|s| s.held.clone()), ["shift", "Left"]);
    }
    assert!(!fake.with_state(|s| s.watched));
    assert_eq!(reason(&e.computer_use("perform-actions", &keep).await.unwrap_err()), "SESSION_EXPIRED");
    fake.with_state(|s| s.release_error = None);
    e.computer_use("end-session", &body).await.unwrap();
    assert!(fake.with_state(|s| s.held.is_empty()));
    assert_eq!(fake.with_state(|s| s.effects.clone()), ["KeyDown(\"shift\")", "ButtonDown(Left)", "release"]);
}

#[tokio::test]
async fn unconfirmed_cleanup_preserves_the_prefix_and_blocks_further_input() {
    let (e, fake) = engine(allowed()).await;
    let id = session(&e).await;
    let o = observe(&e, &id).await;
    fake.with_state(|s| s.release_error = Some(BackendErrorKind::Failed));
    let result = act(&e, &id, &o, json!([click(), {"type": "KEY_DOWN", "key": "Shift"}])).await;
    assert_eq!(done(&result), ("UNKNOWN", 2, "FAILED"));
    assert_eq!(result["heldKeys"], json!(["Shift"]));
    let other = session(&e).await;
    for sid in [&id, &other] {
        for (message, body) in [
            ("perform-actions", list(sid, &observe(&e, sid).await, json!([click()]))),
            ("open", json!({"sessionId": sid, "app": FIXTURE_APP})),
            ("focus-window", json!({"sessionId": sid, "windowId": "win-1"})),
        ] {
            assert_eq!(e.computer_use(message, &body).await.unwrap_err().code, error_codes::OUTCOME_UNKNOWN);
        }
    }
    assert_eq!(fake.with_state(|s| (s.effects.len(), s.counter)), (2, 1));
    fake.with_state(|s| s.release_error = None);
    e.computer_use("stop-actions", &json!({"sessionId": id})).await.unwrap();
    assert!(fake.with_state(|s| s.held.is_empty()), "the failed handoff left the hold with its owner");
    assert_eq!(done(&act(&e, &id, &o, json!([click()])).await), ("COMPLETED", 1, ""));
    assert_eq!(fake.with_state(|s| s.counter), 2);
}

#[tokio::test]
async fn failed_cleanup_during_revocation_keeps_the_stop_reason() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    fake.with_state(|s| s.release_error = Some(BackendErrorKind::Permission));
    let long = json!([{"type": "KEY_DOWN", "key": "Shift"}, {"type": "WAIT", "durationMs": 10_000}, click()]);
    let (result, ()) = tokio::join!(act(&e, &sid, &o, long), async {
        until("the key to go down", &fake, |s| !s.held.is_empty()).await;
        let error = e.computer_use("end-session", &json!({"sessionId": sid})).await.unwrap_err();
        assert_eq!(error.code, error_codes::OUTCOME_UNKNOWN);
    });
    assert_eq!(done(&result), ("UNKNOWN", 1, "SESSION_ENDED"));
    assert_eq!(fake.with_state(|s| s.counter), 0);
    fake.with_state(|s| s.release_error = None);
    e.shutdown().await;
    assert!(fake.with_state(|s| s.held.is_empty()));
}

#[tokio::test]
async fn an_interrupted_click_can_leave_a_button_held_only_in_the_backend() {
    let (e, fake) = engine(allowed()).await;
    let id = session(&e).await;
    let o = observe(&e, &id).await;
    fake.with_state(|s| s.interrupt_click = true);
    let result = act(&e, &id, &o, json!([click(), click()])).await;
    assert_eq!(done(&result), ("UNKNOWN", 0, "FAILED"));
    assert!(fake.with_state(|s| s.held.is_empty()));
    assert_eq!(fake.with_state(|s| s.effects.len()), 2, "only the interrupted click and a release");
}

/// `stop-actions` and `end-session` reach a list that is running, and answer
/// once nothing of it is held.
#[tokio::test]
async fn a_running_list_can_be_stopped() {
    let long = json!([click(), {"type": "KEY_DOWN", "key": "Shift"}, {"type": "WAIT", "durationMs": 10_000}, click()]);
    for (message, why) in [("stop-actions", "STOP_REQUESTED"), ("end-session", "SESSION_ENDED")] {
        let (e, fake) = engine(allowed()).await;
        let sid = session(&e).await;
        let o = observe(&e, &sid).await;
        let started = Instant::now();
        let (r, ()) = tokio::join!(act(&e, &sid, &o, long.clone()), async {
            until("the key to go down", &fake, |s| !s.held.is_empty()).await;
            assert_eq!(e.computer_use(message, &json!({"sessionId": sid})).await.unwrap(), json!({}));
            assert!(fake.with_state(|s| s.held.is_empty()), "{message} answers after the release");
        });
        assert!(started.elapsed() < Duration::from_secs(5));
        assert_eq!(done(&r), ("STOPPED", 2, why));
        assert_eq!(fake.with_state(|s| s.counter), 1);
        if message == "stop-actions" {
            // It stops what runs, not what comes next.
            assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));
        }
    }
}

/// The SDK drops the handler future on request/cancel, including a host
/// timeout. This must not drop an input in flight or leave a modifier down.
#[tokio::test]
async fn a_cancelled_request_finishes_only_the_current_input_and_releases_it() {
    for in_flight in [false, true] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let o = observe(&e, &id).await;
        let mut body = list(&id, &o, json!([{"type":"KEY_DOWN","key":"Shift"}, {"type":"WAIT","durationMs":10_000}, click()]));
        body["keepHeldMs"] = json!(10_000);
        if in_flight {
            fake.with_state(|s| s.act_delay_ms = 100);
        }
        tokio::time::timeout(Duration::from_secs(4), async {
            tokio::select! {
                result = e.computer_use("perform-actions", &body) => assert!(result.is_err(), "list finished before cancellation"),
                () = until("a key press", &fake, |s| !s.held.is_empty() || (in_flight && s.injecting > 0)) => {}
            }
            if in_flight {
                // Even an immediate end must wait for the outstanding press and its release.
                e.computer_use("end-session", &json!({"sessionId":id})).await.unwrap();
            } else {
                until("automatic cleanup after cancellation", &fake, |s| s.held.is_empty()).await;
            }
        })
        .await
        .unwrap();
        fake.with_state(|s| {
            assert!(s.held.is_empty() && s.injecting == 0);
            assert_eq!(s.effects, ["KeyDown(\"shift\")", "release"]);
        });
        if !in_flight {
            assert_eq!(done(&act(&e, &id, &o, json!([click()])).await), ("COMPLETED", 1, ""));
            assert_eq!(fake.with_state(|s| s.counter), 1);
        }
    }
}

#[tokio::test]
async fn cancelling_before_the_task_runs_or_stopping_immediately_prevents_input() {
    let (e, fake) = engine(allowed()).await;
    let id = session(&e).await;
    let o = observe(&e, &id).await;
    let body = list(&id, &o, json!([click()]));
    // Poll once, then drop the caller before the spawned task gets a turn.
    tokio::select! {
        biased;
        result = e.computer_use("perform-actions", &body) => assert!(result.is_err(), "ran synchronously"),
        () = std::future::ready(()) => {}
    }
    let (_, entry) = e.entry(&body).unwrap();
    let prior = tokio::time::timeout(Duration::from_secs(3), entry.state.lock()).await.unwrap();
    drop(prior);
    assert!(fake.with_state(|s| s.effects.is_empty()));
    let stop = json!({"sessionId":id});
    let (result, stopped) = tokio::join!(biased; e.computer_use("perform-actions", &body), e.computer_use("stop-actions", &stop));
    stopped.unwrap();
    assert_eq!(done(&result.unwrap()), ("STOPPED", 0, "STOP_REQUESTED"));
    assert!(fake.with_state(|s| s.effects.is_empty()));
}

#[tokio::test]
async fn an_unread_reply_cannot_delay_a_stop_or_session_end() {
    for message in ["stop-actions", "end-session"] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let mut body = list(&id, &observe(&e, &id).await, json!([{"type":"KEY_DOWN","key":"Shift"}]));
        body["keepHeldMs"] = json!(10_000);
        let mut request = Box::pin(e.computer_use("perform-actions", &body));
        tokio::select! {
            biased;
            result = &mut request => assert!(result.is_err(), "ran synchronously"),
            () = std::future::ready(()) => {}
        }
        // Leave the caller parked after dispatch, even when the reply is ready.
        tokio::time::timeout(Duration::from_secs(4), async {
            until("a held key", &fake, |s| !s.held.is_empty()).await;
            drop(e.input.lock().await);
            e.computer_use(message, &json!({"sessionId":id})).await.unwrap();
        })
        .await
        .unwrap();
        assert!(fake.with_state(|s| s.held.is_empty()));
        drop(request);
    }
}

#[tokio::test]
async fn cancellation_during_cleanup_cannot_drop_an_in_flight_release() {
    for name in ["end-session", "stop-actions"] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let mut body = list(&id, &observe(&e, &id).await, json!([{"type":"KEY_DOWN","key":"Shift"}]));
        body["keepHeldMs"] = json!(10_000);
        e.computer_use("perform-actions", &body).await.unwrap();
        let resume = Arc::new(tokio::sync::Notify::new());
        fake.with_state(|s| s.pause_release = Some(resume.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = e.computer_use(name, &body) => panic!("release did not pause: {result:?}"),
                () = until("a pending release", &fake, |s| s.pause_release.is_none()) => {}
            }
            assert!(e.input.try_lock().is_err());
            resume.notify_one();
            drop(e.input.lock().await);
            assert!(fake.with_state(|s| s.held.is_empty()));
            e.computer_use("end-session", &body).await.unwrap();
            assert_eq!(fake.with_state(|s| s.effects.clone()), ["KeyDown(\"shift\")", "release"]);
        })
        .await
        .unwrap();
    }
}

#[tokio::test]
async fn cancellation_during_observe_after_releases_an_unclaimed_hold() {
    let (e, fake) = engine(allowed()).await;
    let id = session(&e).await;
    let mut body = list(&id, &observe(&e, &id).await, json!([{"type":"KEY_DOWN","key":"Shift"}]));
    body["keepHeldMs"] = json!(10_000);
    body["observeAfter"] = json!({"settleMs":0});
    let resume = Arc::new(tokio::sync::Notify::new());
    fake.with_state(|s| s.pause_capture = Some(resume.clone()));
    tokio::time::timeout(Duration::from_secs(4), async {
        tokio::select! {
            result = e.computer_use("perform-actions", &body) => assert!(result.is_err(), "capture did not pause"),
            () = until("a pending capture", &fake, |s| s.pause_capture.is_none()) => {}
        }
        until("release of the unclaimed hold", &fake, |s| s.held.is_empty()).await;
    })
    .await
    .unwrap();
    resume.notify_one();
    assert_eq!(fake.with_state(|s| s.effects.clone()), ["KeyDown(\"shift\")", "release"]);
}

/// A list stopped in the middle of an action that already sent something
/// says so.
#[tokio::test]
async fn an_action_cut_short_after_it_sent_input_is_unknown() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let (r, ()) = tokio::join!(act(&e, &sid, &o, json!([{"type": "CLICK", "position": at(20, 20), "holdMs": 10_000}])), async {
        until("the button to go down", &fake, |s| !s.held.is_empty()).await;
        e.computer_use("stop-actions", &json!({"sessionId": sid})).await.unwrap();
    });
    assert_eq!(done(&r), ("UNKNOWN", 0, "STOP_REQUESTED"));
    assert!(fake.with_state(|s| s.held.is_empty()));
}

/// The person's own mouse or keyboard stops a running list, and the next one
/// waits for them to be still, or gives up.
#[tokio::test]
async fn the_person_takes_over() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let o = observe(&e, &sid).await;
    let held = json!([{"type": "KEY_DOWN", "key": "Shift"}, {"type": "WAIT", "durationMs": 10_000}]);
    let (r, ()) = tokio::join!(act(&e, &sid, &o, held), async {
        until("the key to go down", &fake, |s| !s.held.is_empty()).await;
        fake.person_acts();
    });
    assert_eq!(done(&r), ("STOPPED", 1, "USER_ACTIVE"));
    assert!(fake.with_state(|s| s.held.is_empty()));

    // They stop: the next list starts once they have been still.
    let still = Instant::now();
    fake.person_acts();
    assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));
    assert!(still.elapsed() >= crate::takeover::DEFAULT_QUIET);

    // They go on: it gives up, with nothing sent.
    fake.person_acts();
    let busy = async {
        loop {
            fake.person_acts();
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    let r = tokio::select! {
        r = act(&e, &sid, &o, json!([click()])) => r,
        () = busy => unreachable!(),
    };
    assert_eq!(done(&r), ("STOPPED", 0, "USER_ACTIVE"));
    assert_eq!(fake.with_state(|s| s.counter), 1);
}

/// C05: an operation the backend does not support is a typed error, is not
/// advertised, and never reaches the backend. A message of earlier builds
/// says what replaced it.
#[tokio::test]
async fn c05_an_unsupported_operation_is_a_typed_error() {
    let fake = FakeBackend::default();
    fake.with_state(|s| s.unsupported = vec!["open".into()]);
    let e = Engine::new(backend(fake.clone()).await, Settings::from_config(&allowed()).unwrap());
    assert!(!e.messages().unwrap().contains(&"open".to_owned()));
    let sid = session(&e).await;
    let err = e.computer_use("open", &json!({"sessionId": sid, "app": "fixture-app"})).await.unwrap_err();
    assert_eq!((err.code, reason(&err)), (error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION"));
    for old in ["click", "drag", "type-text"] {
        let err = e.computer_use(old, &json!({"sessionId": sid})).await.unwrap_err();
        assert_eq!((err.code, reason(&err)), (error_codes::UNSUPPORTED, "UNSUPPORTED_OPERATION"));
        assert!(err.message.contains("perform-actions"), "{}", err.message);
    }
    assert!(fake.with_state(|s| s.effects.is_empty()));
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
                assert_eq!(done(&act(e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));
            }
        }
    };
    tokio::join!(clicks(a, oa), clicks(b, ob));
    assert_eq!(fake.with_state(|s| (s.counter, s.most_injecting)), (6, 1));
}

/// C06: only approved windows come to the front.
#[tokio::test]
async fn c06_focus_only_approved_windows() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let focus = |id: &'static str| {
        let (e, body) = (&e, json!({"sessionId": sid, "windowId": id}));
        async move { e.computer_use("focus-window", &body).await }
    };
    let r = focus("win-1").await.unwrap();
    assert_eq!(r, json!({"window": {"windowId": "win-1", "appId": FIXTURE_APP, "title": "Counter"}}));
    assert_eq!(reason(&focus("win-2").await.unwrap_err()), "TARGET_NOT_ALLOWED");
    assert_eq!(reason(&focus("win-9").await.unwrap_err()), "STALE_OBSERVATION");
    assert_eq!(fake.with_state(|s| s.effects.clone()), ["Focus(win-1)"], "nothing else reached the backend");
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
        assert_eq!(r, json!({"appId": BROWSER_APP, "appName": "Google Chrome"}), "{name}");
    }
    let page = "https://www.youtube.com/";
    let r = e.computer_use("open", &json!({"sessionId": sid, "app": "chrome", "url": page})).await.unwrap();
    assert_eq!(r["appId"], BROWSER_APP);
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
        let listed = e.computer_use("list-windows", &json!({"sessionId": sid})).await.unwrap();
        assert_eq!(listed["windows"].as_array().unwrap().len(), 1, "{grant}");
        let o = observe(&e, &sid).await;
        assert_eq!(done(&act(&e, &sid, &o, json!([click()])).await), ("COMPLETED", 1, ""));
        assert_eq!(fake.with_state(|s| s.counter), 1, "{grant}");
        let other = json!({"sessionId": sid, "windowId": "win-2"});
        assert_eq!(reason(&e.computer_use("observe", &other).await.unwrap_err()), "TARGET_NOT_ALLOWED", "{grant}");
    }
    let err = Settings::from_config(&json!({"backend": "fake", "display_grant": "DISPLAY2"})).unwrap_err();
    assert_eq!(reason(&err), "DISPLAY_INVALID");
}

#[tokio::test]
async fn ending_a_session_cancels_open_and_focus_waiting_for_the_desktop() {
    for (operation, mut body) in [
        ("open", json!({"app": FIXTURE_APP})),
        ("focus-window", json!({"windowId":"win-1"})),
    ] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        body["sessionId"] = json!(id);
        let (_, entry) = e.entry(&body).unwrap();
        let mut ended = entry.signal.subscribe();
        let writer = e.input.lock().await;
        let cancel = async {
            while entry.state.try_lock().is_ok() {
                tokio::task::yield_now().await;
            }
            let release = async {
                ended.changed().await.unwrap();
                drop(writer);
            };
            let (ended, ()) = tokio::join!(e.end(&id), release);
            ended.unwrap();
        };
        let run = async { tokio::join!(e.computer_use(operation, &body), cancel) };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(5), run).await.unwrap();
        assert_eq!(reason(&result.unwrap_err()), "SESSION_EXPIRED");
        assert!(fake.with_state(|s| s.effects.is_empty()));
    }
}

#[tokio::test]
async fn cancelling_an_activation_keeps_the_session_and_writer_until_the_os_finishes() {
    for (name, mut body) in [
        ("open", json!({"app": FIXTURE_APP})),
        ("focus-window", json!({"windowId":"win-1"})),
    ] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        body["sessionId"] = json!(id);
        let (_, entry) = e.entry(&body).unwrap();
        let mut ended = entry.signal.subscribe();
        let resume = Arc::new(tokio::sync::Notify::new());
        fake.with_state(|s| s.pause_activation = Some(resume.clone()));
        tokio::time::timeout(Duration::from_secs(5), async {
            tokio::select! {
                result = e.computer_use(name, &body) => panic!("activation did not pause: {result:?}"),
                () = until("a pending activation", &fake, |s| s.pause_activation.is_none()) => {}
            }
            // Drop the RPC above while its native operation is pending.
            let release = async {
                ended.changed().await.unwrap();
                assert!(entry.state.try_lock().is_err());
                assert!(e.input.try_lock().is_err());
                assert!(fake.with_state(|s| s.effects.is_empty()));
                resume.notify_one();
            };
            let (result, ()) = tokio::join!(e.computer_use("end-session", &body), release);
            result.unwrap();
            assert_eq!(fake.with_state(|s| s.effects.len()), 1);
        }).await.unwrap();
    }
}

#[tokio::test]
async fn replacing_a_computer_worker_releases_input_and_stops_all_sessions() {
    let (e, fake) = engine(allowed()).await;
    let sid = session(&e).await;
    let other = session(&e).await;
    let o = observe(&e, &sid).await;
    let long = json!([{"type":"KEY_DOWN","key":"Shift"},{"type":"WAIT","durationMs":10_000},click()]);
    let run = async {
        tokio::join!(act(&e, &sid, &o, long), async {
            until("a held key", &fake, |s| !s.held.is_empty()).await;
            e.shutdown().await;
            assert!(fake.with_state(|s| s.held.is_empty() && !s.watched));
        })
    };
    let (r, ()) = tokio::time::timeout(Duration::from_secs(6), run).await.unwrap();
    assert_eq!(done(&r), ("STOPPED", 1, "SESSION_ENDED"));
    assert_eq!(fake.with_state(|s| s.counter), 0);
    let stale = e.computer_use("list-windows", &json!({"sessionId":other})).await.unwrap_err();
    assert_eq!(reason(&stale), "SESSION_EXPIRED");
    assert_eq!(reason(&e.computer_use("start-session", &json!({})).await.unwrap_err()), "SESSION_UNAVAILABLE");
}

#[tokio::test]
async fn revoking_during_capture_withholds_pixels_but_keeps_the_action_result() {
    for after_action in [false,true] {
        let (e, fake) = engine(allowed()).await;
        let id = session(&e).await;
        let (name, body) = if after_action {
            let mut request = list(&id,&observe(&e,&id).await,json!([click()]));
            request["observeAfter"] = json!({"settleMs":0});
            ("perform-actions",request)
        } else {
            ("observe",json!({"sessionId":id,"windowId":"win-1"}))
        };
        let (_, entry) = e.entry(&body).unwrap();
        let mut ended = entry.signal.subscribe();
        let resume = Arc::new(tokio::sync::Notify::new());
        fake.with_state(|s| s.pause_capture = Some(resume.clone()));
        let cancel = async {
            until("a pending capture",&fake,|s| s.pause_capture.is_none()).await;
            let (ended, ()) = tokio::join!(e.end(&id), async {
                ended.changed().await.unwrap();
                resume.notify_one();
            });
            ended.unwrap();
        };
        let run = async { tokio::join!(e.computer_use(name,&body),cancel) };
        let (result, ()) = tokio::time::timeout(Duration::from_secs(6),run).await.unwrap();
        if after_action {
            let completed = result.unwrap();
            assert_eq!(done(&completed), ("COMPLETED", 1, ""));
            assert!(completed.get("observation").is_none());
        } else {
            assert_eq!(reason(&result.unwrap_err()), "SESSION_EXPIRED");
        }
    }
}
