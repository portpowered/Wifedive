use super::*;

/// The text `id` shows: each visible element's own text, in order, leaving
/// out what only a screen reader reads (`.sr-only`).
fn shown(page: &mut Cdp, id: &str) -> Value {
    text(
        page,
        &format!(
            "[...document.getElementById('{id}').querySelectorAll('*')]\
             .filter((e) => !e.closest('.sr-only') && e.getClientRects().length)\
             .map((e) => [...e.childNodes].filter((n) => n.nodeType === 3).map((n) => n.textContent.trim()).join(''))\
             .filter(Boolean)"
        ),
    )
}

#[test]
fn grok_setup_skips_codex_and_device_grants() {
    let Some(exe) = browser::find_or_skip("grok_setup_skips_codex_and_device_grants") else { return };
    let th = home_with_droid();
    let set = run(th.path(), &["instances", "update", "agent", "--set", r#"{"voice":"grok","delegate_provider":"off"}"#]);
    assert!(set.status.success(), "{}", String::from_utf8_lossy(&set.stderr));
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let agents = Agents::new(None);
    let mut chosen = agents.page_state(&th.home);
    chosen["chosen"] = json!("droid");
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({"boot": {"stage": "ready"}}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: None,
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    page.open_with(IPC, &format!("http://127.0.0.1:{}/setup.html", server.port)).unwrap();
    until(&mut page, "document.getElementById('view-grok').classList.contains('on')", Duration::from_secs(30));
    assert_eq!(text(&mut page, "document.getElementById('grok-background').checked"), false);
    text(
        &mut page,
        "document.getElementById('grok_auth').value = 'api_key'; document.getElementById('grok_auth').dispatchEvent(new Event('change'))",
    );
    browser::screenshot(&mut page, "grok-setup", Some((520, 720)));
    text(&mut page, "document.getElementById('grok-activate').click()");
    until(&mut page, "document.getElementById('grok-result').innerText.includes('missing')", Duration::from_secs(10));
    assert_eq!(text(&mut page, "document.getElementById('footer').hidden"), true);
    keeps_to_the_type_scale(&mut page, "the Grok key card");
    check_grok_setup_options(&mut page);
    text(&mut page, "window.portosSetup({grokAccountAvailable:true,grokAuth:'account'})");
    assert_eq!(text(&mut page, "document.getElementById('grok-key-block').hidden"), true);
    text(&mut page, "document.getElementById('grok-sign-in').click()");
    assert_eq!(text(&mut page, "window.grokMessages.at(-1)"), json!({"cmd":"grok-sign-in","backgroundTasks":false}));
    text(&mut page, "window.portosSetup({grokAccount:{phase:'device',url:'https://auth.x.ai/device',code:'DEMO-CODE'}})");
    keeps_to_the_type_scale(&mut page, "the Grok account card");
    browser::screenshot(&mut page, "grok-account-setup", Some((520, 720)));
    text(&mut page, "window.portosSetup({grokAccount:{phase:'approved',request:12}})");
    assert_eq!(text(&mut page, "window.grokMessages.at(-1)"), json!({"cmd":"grok-commit","request":12}));
    assert_eq!(text(&mut page, "document.getElementById('grok-background').disabled"), true);
    assert_eq!(text(&mut page, "document.getElementById('grok_auth').disabled"), true);
    assert_eq!(text(&mut page, "document.getElementById('grok-cancel').hidden"), true);
    text(&mut page, "window.portosSetup({grokActivated: true, standaloneVoice: true, skipCodex: true})");
    until(&mut page, "document.getElementById('view-agents').classList.contains('on')", Duration::from_secs(30));
    assert_eq!(text(&mut page, "document.querySelectorAll('#progress li').length"), 2);
    // An active installation still needs its statistics opt-out, without
    // asking for the Skydive screen grant or a practice call.
    text(&mut page, "window.portosSetup({wifedive: {displays: [], display: 'off', analytics: {analytics: true, enabled: true}}})");
    text(&mut page, &format!("window.portosSetup({})", json!({"agents": chosen})));
    assert_eq!(text(&mut page, "document.querySelectorAll('#progress li').length"), 3);
    assert_eq!(text(&mut page, "document.getElementById('view-stats').classList.contains('on')"), true);
    text(&mut page, "document.getElementById('stats-off').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    let save = loop {
        if let Some(id) = tray.commands.lock().unwrap().iter().find_map(|cmd| match cmd {
            PageCommand::Wifedive(portos_tray::wifedive::Change::Analytics(false), Some(id)) => Some(id.clone()),
            _ => None,
        }) {
            break id;
        }
        assert!(Instant::now() < deadline, "statistics opt-out not sent");
        std::thread::sleep(POLL);
    };
    let response = json!({"save": save, "wifedive": {"displays": [], "display": "off", "analytics": {"analytics": false}}});
    text(&mut page, &format!("window.portosSetup({response})"));
    assert_eq!(text(&mut page, "document.getElementById('view-done').classList.contains('on')"), true);
    assert_eq!(shown(&mut page, "view-done"), json!(["Done!", "Grok Voice is ready. Choose a voice in Droid settings."]));
    assert_eq!(buttons(&mut page, "footer"), json!(["Finish"]));
    assert!(!tray.commands.lock().unwrap().contains(&PageCommand::Cloud));
}

fn check_grok_setup_options(page: &mut Cdp) {
    // Only the missing-key check goes through the native handler. Simulate
    // subsequent replies so neither a key nor an account can reach xAI.
    text(
        page,
        r"window.grokMessages = [];
        window.byId = id => document.getElementById(id);
        window.forwardIpc = window.ipc.postMessage;
        window.ipc.postMessage = body => {
          const msg = JSON.parse(body);
          if (msg.cmd.startsWith('grok-')) window.grokMessages.push(msg);
          else window.forwardIpc(body);
        }; void 0;",
    );
    let last = "window.grokMessages.at(-1)";
    let locked = "['grok-background', 'grok_auth'].map(id => byId(id).disabled)";
    let tasks = "byId('grok-background').checked";
    assert_eq!(text(page, "byId('grok-background').labels[0].innerText.trim()"), "Use Grok for background tasks");
    // A fresh snapshot must not reset the user's choice to the saved Off.
    text(page, "byId('grok-background').click(); window.portosSetup({grokAccountAvailable:false,grokBackgroundTasks:false})");
    assert_eq!(text(page, tasks), true);
    for enabled in [true, false] {
        if !enabled {
            text(page, "byId('grok-background').click()");
        }
        text(page, "byId('grok-key').value = 'test-key'; byId('grok-activate').click()");
        assert_eq!(text(page, last), json!({"cmd":"grok-activate", "key":"test-key", "backgroundTasks":enabled}));
        assert_eq!(text(page, "byId('grok-key').value"), "");
        assert_eq!(text(page, locked), json!([true, true]));
        text(page, "byId('grok-background').click(); window.portosSetup({grokKey:{message:'Check failed'}})");
        assert_eq!(text(page, tasks), enabled);
        assert_eq!(text(page, locked), json!([false, false]));
    }
    text(page, "window.portosSetup({grokAccountAvailable:true,grokAccountSet:true,grokAuth:'account'})");
    for enabled in [false, true] {
        text(page, "byId('grok-account-check').click()");
        assert_eq!(text(page, last), json!({"cmd":"grok-verify-account", "backgroundTasks":enabled}));
        assert_eq!(text(page, locked), json!([true, true]));
        text(page, "window.portosSetup({grokAccount:{phase:'error',message:'Check failed'}})");
        assert_eq!(text(page, locked), json!([false, false]));
        text(page, "byId('grok-background').click()");
    }
    text(page, "byId('grok-background').click(); byId('grok-sign-in').click()");
    assert_eq!(text(page, last), json!({"cmd":"grok-sign-in","backgroundTasks":true}));
    assert_eq!(text(page, locked), json!([true, true]));
    text(page, "byId('grok-stop').click(); window.portosSetup({grokAccount:{phase:'approved',request:11}})");
    assert_eq!(text(page, last), json!({"cmd":"grok-cancel"}));
    assert_eq!(text(page, locked), json!([false, false]));
    text(page, "byId('grok-background').click()");
}

#[test]
fn the_setup_steps_after_the_agent_are_a_line_each() {
    let Some(exe) = browser::find_or_skip("the_setup_steps_after_the_agent_are_a_line_each") else { return };
    let th = TestHome::new();
    let agents = Agents::new(None);
    // Codex installed and signed in, as `portos agent doctor` and the droid
    // say it.
    let doctor = json!({"codex": {"path": "codex", "version": "0.171.0"}});
    let signed_in = first_run::codex_step(&doctor, Some(&json!({"state": "idle", "login": null})));
    assert_eq!(signed_in["state"], "signed-in");
    let state = json!({
        "boot": {"stage": "ready"}, "standaloneVoice": false, "cloud": {"state": "linked"}, "agents": agents.page_state(&th.home), "codex": signed_in, "camera": false,
        "droid": true,
    });
    let cli = Cli { exe: workspace_bin("portos"), home_arg: Some(th.path().to_owned()), home: th.path().to_owned() };
    let tray = Arc::new(Tray {
        cli,
        home: th.home.clone(),
        agents,
        boot: json!({}),
        commands: Mutex::new(vec![]),
        files: vec![],
        state: Some(state.clone()),
        opened: Mutex::new(vec![]),
    });
    let server = Server::start(tray.clone());
    let dir = th.path().join("browser");
    let browser = Browser::launch(&exe, &dir.join("profile"), &dir.join("browser.log"), &[]);
    let mut page = browser.page();
    // This fixture has a fixed first snapshot. Wait for the page to request it,
    // then deliver the tray's answer in the page, as the native window does.
    // Subsequent commands still go through the loopback server.
    let capture = "window.setupCommands = []; window.ipc = { postMessage: body => window.setupCommands.push(body) };";
    page.open_with(capture, &format!("http://127.0.0.1:{}/setup.html", server.port)).unwrap();
    until(&mut page, "window.setupCommands?.length > 0", Duration::from_secs(30));
    let commands = text(&mut page, "window.setupCommands");
    let [Value::String(body)] = commands.as_array().unwrap().as_slice() else { panic!("expected one initial command") };
    assert_eq!(PageCommand::parse(body), Some(PageCommand::Refresh));
    let snapshot = tray.command(body);
    text(&mut page, &format!("{IPC}\nwindow.portosSetup({snapshot});"));
    assert_eq!(text(&mut page, "document.querySelector('section.on')?.id"), "view-agents");

    // The agent, chosen: the tray says so, and the page goes on to Codex.
    has_one_header(&mut page, "Set up Port OS Wifedive", "the agent step");
    text(&mut page, "document.getElementById('grok-start').click()");
    assert_eq!(text(&mut page, "document.getElementById('view-grok').classList.contains('on')"), true);
    text(&mut page, "document.getElementById('grok-cancel').click()");
    assert_eq!(text(&mut page, "document.getElementById('view-agents').classList.contains('on')"), true);
    let mut chosen = state["agents"].clone();
    chosen["chosen"] = json!("droid");
    text(&mut page, &format!("window.portosSetup({})", json!({"agents": chosen})));
    until(&mut page, "document.getElementById('view-codex').classList.contains('on')", Duration::from_secs(5));

    assert_codex_step(&mut page, &tray, &doctor, &signed_in);

    assert_camera_and_finish(&mut page, &tray);

    drop(page);
    drop(browser);
    drop(server);
}

fn assert_codex_step(page: &mut Cdp, tray: &Tray, doctor: &Value, signed_in: &Value) {
    // Signed in: one line, with no status light, version or buttons, and the
    // step's own Back and Next.
    has_one_header(page, "Set up Port OS Wifedive", "the Codex step");
    assert_eq!(text(page, "document.querySelectorAll('#progress li.on').length"), 2, "the progress bar");
    assert_eq!(shown(page, "view-codex"), json!(["You've already logged in! Using Codex."]));
    assert_eq!(text(page, "document.getElementById('h-codex').tagName"), "H2", "the line is the step's heading");
    assert_eq!(buttons(page, "view-codex"), json!([]), "no Check again or Open the droid");
    assert_eq!(text(page, "document.getElementById('codex-dot').getClientRects().length"), 0, "no status light");
    assert_eq!(buttons(page, "footer"), json!(["Back", "Next"]));
    keeps_to_the_type_scale(page, "the Codex step, signed in");

    // Not signed in: the code, the sign-in page and Check again.
    let login = json!({"state": "setup", "login": {"url": "https://auth.openai.com/codex/device", "code": "ABCD-1234"}});
    let signing_in = first_run::codex_step(doctor, Some(&login));
    text(page, &format!("window.portosSetup({})", json!({"codex": signing_in})));
    assert_eq!(text(page, "document.getElementById('h-codex').textContent"), "Codex");
    let fix = shown(page, "view-codex");
    assert!(fix.as_array().unwrap().contains(&json!("ABCD-1234")), "{fix}");
    assert_eq!(buttons(page, "view-codex"), json!(["Open the sign-in page", "Check again", "Open the droid"]));
    assert_eq!(text(page, "document.getElementById('codex-dot').className"), "dot wait");
    keeps_to_the_type_scale(page, "the Codex step, signing in");
    // Codex missing: how to install it, and Check again.
    let missing = first_run::codex_step(&json!({"codex": {"path": null}, "advice": "Install Codex: npm install -g @openai/codex"}), None);
    text(page, &format!("window.portosSetup({})", json!({"codex": missing})));
    let fix = shown(page, "view-codex");
    assert!(fix.as_array().unwrap().contains(&json!("Install Codex: npm install -g @openai/codex")), "{fix}");
    assert!(buttons(page, "view-codex").as_array().unwrap().contains(&json!("Check again")));
    // The droid cannot run Codex: the error card, with Try again (Check
    // again) and Open the droid, and no status line or other buttons.
    let error = json!({"state": "error", "reason": "CODEX_EXITED", "caption": "Codex stopped"});
    let failed = first_run::codex_step(doctor, Some(&error));
    text(page, &format!("window.portosSetup({})", json!({"codex": failed})));
    let card = browser::error_card(page, "#codex-error");
    assert_eq!(card["title"], "Codex stopped", "{card}");
    assert_eq!(card["code"], "CODEX_EXITED", "{card}");
    assert_eq!(card["what"], "Codex, which the droid thinks with, stopped running.", "{card}");
    assert_eq!(card["detail"], "Codex stopped", "{card}");
    assert_eq!(card["actions"], json!(["Open the droid", "Try again"]), "{card}");
    assert_eq!(card["right_gap"], 0, "{card}");
    assert_eq!(card["dismiss"], Value::Null, "{card}");
    assert_eq!(buttons(page, "view-codex"), json!(["Details", "Open the droid", "Try again"]));
    keeps_to_the_type_scale(page, "the Codex step, failed");
    browser::screenshot(page, "error-card-codex-step", Some((520, 720)));
    let before = tray.commands.lock().unwrap().len();
    text(page, "document.getElementById('codex-retry').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while tray.commands.lock().unwrap().len() == before {
        assert!(Instant::now() < deadline, "Try again did not ask the tray");
        std::thread::sleep(POLL);
    }
    // Signed in again, it is one line again.
    text(page, &format!("window.portosSetup({})", json!({"codex": signed_in})));
    assert_eq!(shown(page, "view-codex"), json!(["You've already logged in! Using Codex."]));
    assert_eq!(browser::error_card(page, "#codex-error")["hidden"], true);
}

fn assert_camera_and_finish(page: &mut Cdp, tray: &Tray) {
    // The camera: one switch, "Grant permissions to camera", by that name.
    text(page, "document.getElementById('next').click()");
    until(page, "document.getElementById('view-devices').classList.contains('on')", Duration::from_secs(5));
    has_one_header(page, "Set up Port OS Wifedive", "the camera step");
    assert_eq!(shown(page, "view-devices"), json!(["Grant permissions to camera"]));
    assert_eq!(text(page, "document.getElementById('camera').labels[0].textContent.trim()"), "Grant permissions to camera");
    assert_eq!(text(page, "document.getElementById('camera').getAttribute('role')"), "switch");
    assert_eq!(text(page, "document.getElementById('h-devices').textContent"), "Camera", "a heading for screen readers");
    keeps_to_the_type_scale(page, "the camera step");
    text(page, "document.getElementById('camera').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Camera(true)) {
        assert!(Instant::now() < deadline, "the switch did not ask for the camera");
        std::thread::sleep(POLL);
    }

    // Done: "Done!", large, and Finish, which closes the window.
    text(page, "document.getElementById('next').click()");
    until(page, "document.getElementById('view-done').classList.contains('on')", Duration::from_secs(5));
    has_one_header(page, "Set up Port OS Wifedive", "the done step");
    assert_eq!(shown(page, "view-done"), json!(["Done!"]));
    let size = text(page, "parseFloat(getComputedStyle(document.getElementById('h-done')).fontSize)");
    assert!(size.as_f64().unwrap() >= 40.0, "Done! is {size}px");
    assert_eq!(buttons(page, "footer"), json!(["Finish"]));
    keeps_to_the_type_scale(page, "the done step");
    assert_eq!(text(page, "document.querySelectorAll('#progress li.on').length"), 4);
    text(page, "document.getElementById('next').click()");
    let deadline = Instant::now() + Duration::from_secs(10);
    while !tray.commands.lock().unwrap().contains(&PageCommand::Done) {
        assert!(Instant::now() < deadline, "Finish did not close the window");
        std::thread::sleep(POLL);
    }
}
