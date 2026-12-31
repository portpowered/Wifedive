use super::*;

pub(super) fn call(page: &mut browser::Cdp, th: &TestHome, codex: &Path, call: &Call, body: &Value) -> Seen {
    let Call { voice, camera, text_reply, fake_files, .. } = *call;
    let gated = fake_files.iter().any(|(name, _)| *name == "fake-gated-barge-in");
    let scripted_gesture = fake_files.iter().any(|(name, _)| *name == "fake-gesture-in-call");
    let probe = wait_for_script(page, th.path(), codex, voice, gated, scripted_gesture);
    wait_for_listening(page, th.path());

    // Finish the scripted voice tool before starting a text turn. A camera
    // request received during a text turn is refused with NO_CAMERA.
    let camera_answers = || -> Vec<Value> {
        let text = std::fs::read_to_string(codex.join("camera.jsonl")).unwrap_or_default();
        text.lines().filter_map(|l| serde_json::from_str(l).ok()).collect()
    };
    let camera_replies = if camera {
        wait_for(Duration::from_secs(15), "the camera tool's answer", || Some(camera_answers()).filter(|a| !a.is_empty()))
    } else {
        camera_answers()
    };
    let probe = page.eval("window.__probe").unwrap_or(probe);
    let opening = body["initialText"].as_str();
    let text_reply = (text_reply || opening.is_some()).then(|| text_in_call(th.path(), codex, voice, opening));

    let gesture_answers = if scripted_gesture {
        wait_for(Duration::from_secs(15), "the gesture tool's answer", || Some(jsonl(codex, "gesture.jsonl")).filter(|a| !a.is_empty()))
    } else {
        jsonl(codex, "gesture.jsonl")
    };
    let gestures = page.eval("window.__gestures").unwrap();
    let threads = std::fs::read_to_string(codex.join("threads.log")).unwrap_or_default();
    let starts = std::fs::read_to_string(codex.join("realtime.jsonl")).unwrap_or_default();
    let starts = starts.lines().filter_map(|l| serde_json::from_str(l).ok()).collect();
    let received = if gated && camera {
        wait_for(Duration::from_secs(15), "the peer to receive the camera completion marker", || camera_record(codex))
    } else {
        received_messages(codex)
    };
    // A call on the Realtime API that Codex answered is what the doctor
    // tells of `voice = "realtime"`; GPT-Live's calls tell nothing.
    let evidence = th.home.instance_data_dir("agent").join(portos_agent::doctor::REALTIME_EVIDENCE);
    let evidence: Option<Value> = std::fs::read_to_string(&evidence).ok().and_then(|t| serde_json::from_str(&t).ok());
    match voice {
        Voice::Realtime => assert_eq!(evidence.as_ref().map(|e| &e["works"]), Some(&Value::Bool(true)), "{evidence:?}"),
        Voice::Live => assert_eq!(evidence, None),
    }
    Seen { probe, received, text_reply, camera: camera_replies, threads, gestures, gesture_answers, starts }
}

fn received_messages(codex: &Path) -> Vec<String> {
    std::fs::read_to_string(codex.join(realtime::RECEIVED_FILE)).unwrap_or_default().lines().map(str::to_owned).collect()
}

fn camera_record(codex: &Path) -> Option<Vec<String>> {
    let mut received = received_messages(codex);
    let marker = json!({"type": realtime_subtitles::CAMERA_FINISHED}).to_string();
    let index = received.iter().position(|line| *line == marker)?;
    received.remove(index);
    Some(received)
}

fn wait_for_script(page: &mut browser::Cdp, h: &Path, codex: &Path, voice: Voice, gated: bool, scripted_gesture: bool) -> Value {
    let deadline = Instant::now() + Duration::from_secs(60);
    loop {
        let p = page.eval("window.__probe || null").unwrap_or(Value::Null);
        let ended = p["events"].as_array().is_some_and(|e| e.iter().any(|e| e["type"] == voice.last_event()));
        if gated {
            realtime_subtitles::check_peer_gates(codex, &p, ended, scripted_gesture);
        }
        if ended {
            return p;
        }
        if Instant::now() > deadline {
            call_timed_out(&p, page.eval("window.__log || null").unwrap_or(Value::Null), h, codex);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

fn wait_for_listening(page: &mut browser::Cdp, h: &Path) {
    // Back to listening once the droid stops talking: once the worker has
    // every speaking flag the page sent (none `out`), it listens.
    let deadline = Instant::now() + Duration::from_secs(10);
    let mut seen = Vec::new();
    loop {
        let out = page.eval("window.__probe.out").unwrap_or(Value::Null);
        let now = state(h);
        if now == "listening" && out == 0 {
            break;
        }
        if seen.last() != Some(&now) {
            seen.push(now);
        }
        if Instant::now() > deadline {
            let p = page.eval("window.__probe || null").unwrap_or(Value::Null);
            let log = page.eval("window.__log || null").unwrap_or(Value::Null);
            panic!(
                "timed out waiting for the droid to listen again: its states {seen:?}; the page's speaking flags {} ({} unanswered); \
                 page log: {log}\ndaemon log:\n{}",
                p["speaking"],
                p["out"],
                std::fs::read_to_string(h.join("daemon.log")).unwrap_or_default()
            );
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}
